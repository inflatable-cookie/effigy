//! Lexical spawn inputs for nested steps. No process-global environment writes.
use super::process::EnvOverride;
use effigy_env::secret::SecretString;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

#[derive(Clone)]
pub(in crate::runner) struct LaunchInputs {
    env: Vec<(String, EnvOverride)>,
    /// The raw `{repo}`/`{project}` values behind `env`, for a remote
    /// placement that expands them on the machine it runs on.
    remote_env: Vec<(String, String)>,
    platform: Option<Option<String>>,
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
                remote_env: Vec::new(),
                platform: None,
                capture: false,
                deadline: effigy_core::run_deadline::workload_ceiling(),
            })
    }

    pub(in crate::runner) fn platform(value: Option<String>) -> Self {
        let mut inputs = Self::capture();
        inputs.env.retain(|(key, _)| key != "OXIDE_PLATFORM");
        inputs.platform = Some(value);
        SCOPES.with(|scopes| scopes.borrow_mut().push(inputs));
        Self
    }

    pub(in crate::runner) fn inherit(inputs: &LaunchInputs) -> Self {
        SCOPES.with(|scopes| scopes.borrow_mut().push(inputs.clone()));
        Self
    }

    /// Enter a step's scope: `env` is what the child spawns with here, and
    /// `remote_env` is the raw `{repo}`/`{project}` values behind it, which a
    /// remote placement expands on the machine a placement picks.
    pub(in crate::runner) fn enter(
        env: &BTreeMap<String, String>,
        secrets: Option<&[(&str, &SecretString)]>,
        remote_env: &[(String, String)],
        capture: bool,
        timeout_ms: Option<u64>,
    ) -> Self {
        let secrets = secrets.unwrap_or_default();
        let entries = env
            .iter()
            .map(|(key, value)| (key.clone(), EnvOverride::Plain(value.clone())))
            .chain(secrets.iter().map(|(key, value)| {
                (
                    (*key).to_owned(),
                    EnvOverride::Secret(value.expose().to_owned()),
                )
            }))
            .collect::<Vec<_>>();
        let mut inputs = Self::capture();
        // This scope's values replace a parent's under the same key, so a
        // parent's raw placeholder is dropped unless this scope restates it.
        // An inherited placeholder must never outlive the value it explained.
        inputs.remote_env.retain(|(key, _)| {
            !env.contains_key(key) && !secrets.iter().any(|(secret, _)| *secret == key)
        });
        inputs.remote_env.extend(remote_env.iter().cloned());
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

/// The raw `{repo}`/`{project}` values this scope inherits, beside the expanded
/// ones in `entries`. A remote placement expands them to its own checkout.
pub(in crate::runner) fn remote_entries() -> Vec<(String, String)> {
    SCOPES.with(|scopes| {
        scopes
            .borrow()
            .last()
            .map(|inputs| inputs.remote_env.clone())
            .unwrap_or_default()
    })
}
pub(in crate::runner) fn nested_capture() -> bool {
    SCOPES.with(|scopes| scopes.borrow().last().is_some_and(|inputs| inputs.capture))
}

pub(in crate::runner) fn spawn_plain_env() -> BTreeMap<String, String> {
    entries()
        .into_iter()
        .filter_map(|(key, value)| match value {
            EnvOverride::Plain(value) => Some((key, value)),
            _ => None,
        })
        .collect()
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

pub(in crate::runner) fn apply_platform(command: &mut std::process::Command) {
    if platform_override().is_some() {
        command.env_remove("OXIDE_PLATFORM");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_scope_keeps_need_suffixes_and_clears_oxide_platform_for_local_exec() {
        let remote = SpawnScope::platform(Some("linux-any+gpu+cores=8".to_owned()));
        assert_eq!(
            platform_override(),
            Some(Some("linux-any+gpu+cores=8".to_owned()))
        );
        assert!(spawn_plain_env().is_empty());
        drop(remote);

        let local = SpawnScope::platform(None);
        assert_eq!(platform_override(), Some(None));
        assert!(spawn_plain_env().is_empty());
        drop(local);
        assert_eq!(platform_override(), None);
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
            remote_env: vec![],
            platform: None,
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
}
