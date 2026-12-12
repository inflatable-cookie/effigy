//! Lexical spawn inputs for nested steps. No process-global environment writes.
use super::process::EnvOverride;
use effigy_env::secret::SecretString;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

#[derive(Clone)]
pub(in crate::runner) struct LaunchInputs {
    env: Vec<(String, EnvOverride)>,
    platform: Option<Option<String>>,
    /// The platform came from an explicit CLI `--platform` (or an inherited
    /// explicit scope), so it outranks a nested task's own manifest
    /// `platform` instead of being replaced by it.
    platform_explicit: bool,
    capture: bool,
    deadline: Option<Instant>,
}
thread_local! {
    static SCOPES: RefCell<Vec<LaunchInputs>> = const { RefCell::new(Vec::new()) };
}

pub(in crate::runner) struct SpawnScope;
impl SpawnScope {
    /// Carry exact environment provenance and the absolute parent deadline
    /// across an embedded execution boundary. Never restart a timeout here.
    /// At the root the absolute run deadline's workload boundary is the
    /// ceiling, so an in-process nested run cannot outlive it either.
    pub(in crate::runner) fn capture() -> LaunchInputs {
        SCOPES
            .with(|scopes| scopes.borrow().last().cloned())
            .unwrap_or_else(|| LaunchInputs {
                env: Vec::new(),
                platform: None,
                platform_explicit: false,
                capture: false,
                deadline: effigy_core::run_deadline::workload_ceiling(),
            })
    }

    /// A platform scope with its provenance: `explicit` marks a CLI
    /// `--platform` override, which a nested task must not replace with its
    /// own manifest platform.
    pub(in crate::runner) fn platform_with_explicit(value: Option<String>, explicit: bool) -> Self {
        let mut inputs = Self::capture();
        inputs.env.retain(|(key, _)| key != "OXIDE_PLATFORM");
        inputs.platform = Some(value);
        inputs.platform_explicit = explicit;
        SCOPES.with(|scopes| scopes.borrow_mut().push(inputs));
        Self
    }

    pub(in crate::runner) fn inherit(inputs: &LaunchInputs) -> Self {
        SCOPES.with(|scopes| scopes.borrow_mut().push(inputs.clone()));
        Self
    }

    /// Enter a step's scope: `env` is what the child spawns with here, and
    /// `templates` are the raw `{repo}`/`{project}` values behind some of its
    /// keys. A template rides on the matching `env` entry, so a remote placement
    /// expands it on the machine it picks while a local spawn keeps the value.
    /// This scope's entries replace a parent's under the same key, so a parent's
    /// template never outlives a value a child restates.
    pub(in crate::runner) fn enter(
        env: &BTreeMap<String, String>,
        secrets: Option<&[(&str, &SecretString)]>,
        templates: &[(String, String)],
        capture: bool,
        timeout_ms: Option<u64>,
    ) -> Self {
        let mut entries = env
            .iter()
            .map(|(key, value)| (key.clone(), EnvOverride::Plain(value.clone())))
            .collect::<BTreeMap<_, _>>();
        for (key, raw) in templates {
            if let Some(local) = env.get(key) {
                entries.insert(
                    key.clone(),
                    EnvOverride::Template {
                        local: local.clone(),
                        raw: raw.clone(),
                    },
                );
            }
        }
        // A secret of the same name wins over the step's own value.
        for (key, value) in secrets.unwrap_or_default() {
            entries.insert(
                (*key).to_owned(),
                EnvOverride::Secret(value.expose().to_owned()),
            );
        }
        let mut inputs = Self::capture();
        inputs.env = inputs
            .env
            .into_iter()
            .chain(entries)
            .collect::<BTreeMap<_, _>>()
            .into_iter()
            .collect();
        inputs.capture = capture;
        inputs.deadline = inputs
            .deadline
            .into_iter()
            .chain(
                timeout_ms.map(|ms| effigy_core::run_deadline::now() + Duration::from_millis(ms)),
            )
            .chain(effigy_core::run_deadline::workload_ceiling())
            .min();
        SCOPES.with(|scopes| scopes.borrow_mut().push(inputs));
        Self
    }
}
impl Drop for SpawnScope {
    fn drop(&mut self) {
        SCOPES.with(|scopes| {
            scopes.borrow_mut().pop();
        });
    }
}
pub(super) fn entries() -> Vec<(String, EnvOverride)> {
    SCOPES.with(|scopes| {
        scopes
            .borrow()
            .last()
            .map(|inputs| inputs.env.clone())
            .unwrap_or_default()
    })
}

pub(in crate::runner) fn nested_capture() -> bool {
    SCOPES.with(|scopes| scopes.borrow().last().is_some_and(|inputs| inputs.capture))
}

pub(in crate::runner) fn spawn_plain_env() -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    if let Some(platform) = explicit_platform_arg() {
        env.insert(effigy_cli::PLATFORM_ENV.to_owned(), platform);
    }
    env.extend(
        entries()
            .into_iter()
            .filter_map(|(key, value)| match value {
                EnvOverride::Plain(value) | EnvOverride::Template { local: value, .. } => {
                    Some((key, value))
                }
                _ => None,
            }),
    );
    env
}

pub(in crate::runner) fn remaining() -> Option<Duration> {
    // A scoped deadline (a sequence step or a nested run) and the invocation's
    // workload ceiling both bound the wait; the earlier one wins, and with no
    // scope the ceiling is the bound. Neither present keeps it open.
    let at = SpawnScope::capture()
        .deadline
        .into_iter()
        .chain(effigy_core::run_deadline::workload_ceiling())
        .min()?;
    Some(at.saturating_duration_since(effigy_core::run_deadline::now()))
}

/// The selected platform, if an execution scope has one.
pub(in crate::runner) fn platform_override() -> Option<Option<String>> {
    SCOPES.with(|scopes| {
        scopes
            .borrow()
            .last()
            .and_then(|inputs| inputs.platform.clone())
    })
}

/// The selected platform when it came from an explicit CLI `--platform`:
/// the outer `Some` means an explicit scope is live, the inner value is
/// `Some(platform)` for a non-local platform and `None` for `local`.
/// A nested task keeps this platform instead of its manifest's.
pub(in crate::runner) fn explicit_platform() -> Option<Option<String>> {
    SCOPES.with(|scopes| {
        scopes.borrow().last().and_then(|inputs| {
            inputs
                .platform_explicit
                .then(|| inputs.platform.clone())
                .flatten()
        })
    })
}

/// The `--platform` value an Effigy child process should receive for the
/// live explicit scope, or `None` when no explicit scope is live.
pub(in crate::runner) fn explicit_platform_arg() -> Option<String> {
    match explicit_platform()? {
        Some(platform) => Some(platform),
        None => Some("local".to_owned()),
    }
}

pub(in crate::runner) fn apply_platform(command: &mut std::process::Command) {
    if platform_override().is_some() {
        command.env_remove("OXIDE_PLATFORM");
    }
    if let Some(platform) = explicit_platform_arg() {
        command.env(effigy_cli::PLATFORM_ENV, platform);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_scope_keeps_need_suffixes_and_clears_oxide_platform_for_local_exec() {
        let remote =
            SpawnScope::platform_with_explicit(Some("linux-any+gpu+cores=8".to_owned()), false);
        assert_eq!(
            platform_override(),
            Some(Some("linux-any+gpu+cores=8".to_owned()))
        );
        assert!(spawn_plain_env().is_empty());
        drop(remote);

        let local = SpawnScope::platform_with_explicit(None, false);
        assert_eq!(platform_override(), Some(None));
        assert!(spawn_plain_env().is_empty());
        drop(local);
        assert_eq!(platform_override(), None);
    }

    #[test]
    fn an_explicit_cli_platform_scope_survives_a_nested_step_scope() {
        // `effigy --platform local outer` where `outer` runs a nested task:
        // the explicit local scope must still be the explicit platform after
        // the nested step's own environment scope is entered.
        let local = SpawnScope::platform_with_explicit(None, true);
        assert_eq!(explicit_platform(), Some(None));
        assert_eq!(explicit_platform_arg().as_deref(), Some("local"));
        assert_eq!(
            spawn_plain_env()
                .get(effigy_cli::PLATFORM_ENV)
                .map(String::as_str),
            Some("local")
        );
        let step = SpawnScope::enter(&BTreeMap::new(), None, &[], false, None);
        assert_eq!(
            explicit_platform(),
            Some(None),
            "a nested step must not drop the CLI override"
        );
        drop(step);
        drop(local);
        assert_eq!(explicit_platform(), None);
        assert_eq!(explicit_platform_arg(), None);

        // A platform from a task's own manifest is not explicit: a nested
        // task may replace it with its own declaration.
        let manifest = SpawnScope::platform_with_explicit(Some("any".to_owned()), false);
        assert_eq!(platform_override(), Some(Some("any".to_owned())));
        assert_eq!(explicit_platform(), None);
        assert_eq!(explicit_platform_arg(), None);
        drop(manifest);
    }

    #[test]
    fn the_run_deadline_caps_a_longer_step_and_a_nested_scope() {
        let origin = Instant::now();
        let deadline =
            effigy_core::run_deadline::RunDeadline::from_origin(origin, 30_000).expect("deadline");
        effigy_core::run_deadline::clear_clock_for_tests();
        effigy_core::run_deadline::inject_for_tests(Some(deadline));
        let root = SpawnScope::enter(&BTreeMap::new(), None, &[], false, None);
        assert_eq!(
            SpawnScope::capture().deadline,
            Some(deadline.workload_ceiling())
        );
        let step = SpawnScope::enter(&BTreeMap::new(), None, &[], false, Some(600_000));
        assert_eq!(
            SpawnScope::capture().deadline,
            Some(deadline.workload_ceiling()),
            "a longer step timeout may not extend the run ceiling"
        );
        drop(step);
        drop(root);
        effigy_core::run_deadline::clear_clock_for_tests();
        effigy_core::run_deadline::clear_injected_for_tests();
        assert_eq!(
            SpawnScope::capture().deadline,
            None,
            "without the opt-in the scope stays open"
        );
    }

    #[test]
    fn a_nested_effigy_child_receives_the_remaining_workload_budget() {
        let origin = Instant::now();
        let deadline =
            effigy_core::run_deadline::RunDeadline::from_origin(origin, 30_000).expect("deadline");
        effigy_core::run_deadline::clear_clock_for_tests();
        effigy_core::run_deadline::inject_for_tests(Some(deadline));
        let child_ms = effigy_core::run_deadline::child_env_ms().expect("configured");
        assert!(child_ms <= 20_000, "{child_ms}");
        assert!(child_ms >= 19_900, "{child_ms}");
        // An injected clock advance shortens the child's inherited budget.
        effigy_core::run_deadline::advance_clock_for_tests(Duration::from_secs(25));
        assert_eq!(effigy_core::run_deadline::child_env_ms(), Some(0));
        effigy_core::run_deadline::clear_clock_for_tests();
        effigy_core::run_deadline::clear_injected_for_tests();
        assert_eq!(effigy_core::run_deadline::child_env_ms(), None);
    }

    #[test]
    fn inherited_launch_keeps_absolute_deadline_and_environment_precedence() {
        let parent_at = Instant::now() + Duration::from_secs(10);
        let parent = LaunchInputs {
            env: vec![("KEY".into(), EnvOverride::Secret("parent".into()))],
            platform: None,
            platform_explicit: false,
            capture: true,
            deadline: Some(parent_at),
        };
        let parent_scope = SpawnScope::inherit(&parent);
        let inherited = SpawnScope::capture();
        drop(parent_scope);
        let _boundary = SpawnScope::inherit(&inherited);
        assert_eq!(SpawnScope::capture().deadline, Some(parent_at));
        for timeout in [1000, 20000] {
            let _child = SpawnScope::enter(
                &BTreeMap::from([("KEY".into(), "child".into())]),
                None,
                &[],
                true,
                Some(timeout),
            );
            let snapshot = SpawnScope::capture();
            let at = snapshot.deadline.unwrap();
            if timeout == 1000 {
                assert!(at < parent_at);
            } else {
                assert_eq!(at, parent_at);
            }
            assert_eq!(snapshot.env.len(), 1);
            assert!(
                matches!(&snapshot.env[0], (key, EnvOverride::Plain(value)) if key == "KEY" && value == "child")
            );
            assert!(snapshot.capture);
        }
        assert!(
            matches!(&SpawnScope::capture().env[0].1, EnvOverride::Secret(value) if value == "parent")
        );
        assert_eq!(SpawnScope::capture().deadline, Some(parent_at));
    }

    #[test]
    fn a_child_literal_shadows_a_parent_template_without_retention() {
        let host = "/work/checkout";
        let parent = SpawnScope::enter(
            &BTreeMap::from([("DATA_DIR".into(), format!("{host}/data"))]),
            None,
            &[("DATA_DIR".into(), "{repo}/data".into())],
            false,
            None,
        );
        assert!(matches!(
            &SpawnScope::capture().env[0].1,
            EnvOverride::Template { local, raw }
                if local == &format!("{host}/data") && raw == "{repo}/data"
        ));
        // A child that sets the key to a plain value replaces the parent's
        // template in the same map, so the placeholder cannot outlive it.
        let child = SpawnScope::enter(
            &BTreeMap::from([("DATA_DIR".into(), format!("{host}/shadow"))]),
            None,
            &[],
            false,
            None,
        );
        let shadowed = SpawnScope::capture().env;
        assert_eq!(shadowed.len(), 1);
        assert!(
            matches!(&shadowed[0].1, EnvOverride::Plain(value) if value == &format!("{host}/shadow")),
            "a literal must replace the inherited template"
        );
        drop(child);
        assert!(matches!(
            &SpawnScope::capture().env[0].1,
            EnvOverride::Template { .. }
        ));
        drop(parent);
    }
}
