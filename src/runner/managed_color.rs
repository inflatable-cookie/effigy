//! Colour preference for a child whose output is rendered by an ANSI pane.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::IsTerminal;

use effigy_kernel::custody::EnvValue;
use effigy_ui::theme::{resolve_color_enabled, OutputMode};

const FORCED_COLOR: [(&str, &str); 3] = [
    ("CARGO_TERM_COLOR", "always"),
    ("CLICOLOR_FORCE", "1"),
    ("FORCE_COLOR", "1"),
];
const PREFERENCES: [&str; 8] = [
    "NO_COLOR",
    "CARGO_TERM_COLOR",
    "CLICOLOR",
    "CLICOLOR_FORCE",
    "FORCE_COLOR",
    "EFFIGY_COLOR",
    "ANSI_COLORS_DISABLED",
    "NODE_DISABLE_COLORS",
];

pub(super) fn ambient_preferences() -> BTreeMap<OsString, EnvValue> {
    PREFERENCES
        .into_iter()
        .chain(["CI", "TERM"])
        .filter_map(|key| std::env::var_os(key).map(|value| (key.into(), EnvValue::Plain(value))))
        .collect()
}

pub(super) fn apply(env: &mut BTreeMap<OsString, EnvValue>, ansi: bool) {
    if !should_apply(env, ansi) {
        return;
    }
    for (key, value) in FORCED_COLOR {
        env.insert(key.into(), EnvValue::Plain(value.into()));
    }
}

/// What a relayed helper step (a Rhai script or an Effigy builtin whose output
/// Effigy echoes live) asks its child for. Its stdio is a pipe, so the child
/// cannot see the terminal for itself: `EFFIGY_COLOR` restores Effigy's own
/// `[ok]`/`[note]` styling and the other three colour the tools it runs.
const RELAYED_COLOR: [(&str, &str); 4] = [
    ("EFFIGY_COLOR", "always"),
    ("CARGO_TERM_COLOR", "always"),
    ("CLICOLOR_FORCE", "1"),
    ("FORCE_COLOR", "1"),
];

/// The colour overrides for a helper step whose output is relayed to this
/// process's own colour-capable terminal. Empty when the terminal has no
/// colour, or when the operator set any colour preference.
pub(super) fn relayed_helper_color() -> Vec<(&'static str, &'static str)> {
    let ansi = resolve_color_enabled(OutputMode::from_env(), std::io::stderr().is_terminal());
    relayed_color(&ambient_preferences(), ansi)
}

fn relayed_color(
    env: &BTreeMap<OsString, EnvValue>,
    ansi: bool,
) -> Vec<(&'static str, &'static str)> {
    if should_apply(env, ansi) {
        RELAYED_COLOR.to_vec()
    } else {
        Vec::new()
    }
}

pub(super) fn container_env(env: &BTreeMap<OsString, EnvValue>, ansi: bool) -> Vec<String> {
    if should_apply(env, ansi) {
        FORCED_COLOR
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect()
    } else {
        Vec::new()
    }
}

/// `CLICOLOR=1` is how macOS and BSD say colour is welcome on a terminal, and
/// Ghostty and cmux set it ambiently, so only an off value opts out here. A
/// secret value cannot be read, so it keeps suppressing colour.
fn clicolor_opts_out(env: &BTreeMap<OsString, EnvValue>) -> bool {
    match env.get(OsStr::new("CLICOLOR")) {
        None => false,
        Some(EnvValue::Plain(value)) => ["0", "false", "no", "never"]
            .into_iter()
            .any(|off| value.eq_ignore_ascii_case(off)),
        Some(EnvValue::Secret(_)) => true,
    }
}

/// Any preference other than `CLICOLOR`, which is handled by `clicolor_opts_out`.
fn explicit_preference(env: &BTreeMap<OsString, EnvValue>) -> bool {
    PREFERENCES
        .iter()
        .any(|key| *key != "CLICOLOR" && env.contains_key(OsStr::new(key)))
}

fn should_apply(env: &BTreeMap<OsString, EnvValue>, ansi: bool) -> bool {
    ansi && !env.contains_key(OsStr::new("CI"))
        && !explicit_preference(env)
        && !clicolor_opts_out(env)
        && !matches!(env.get(OsStr::new("TERM")), Some(EnvValue::Plain(term)) if term == "dumb")
        && !matches!(env.get(OsStr::new("TERM")), Some(EnvValue::Secret(_)))
}

/// Non-secret presentation capability, fixed before a detached host handoff.
pub(super) const CAPABILITY: &str = "EFFIGY_MANAGED_PANE_ANSI";
thread_local! { static PANE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) }; }
pub(super) struct FrontGuard(Option<bool>);
impl Drop for FrontGuard {
    fn drop(&mut self) {
        PANE.set(self.0);
    }
}
pub(super) fn enter(ansi: bool) -> FrontGuard {
    FrontGuard(PANE.replace(Some(ansi)))
}
pub(super) fn initiating_ansi() -> bool {
    PANE.get()
        .unwrap_or_else(|| std::env::var_os(CAPABILITY).is_some_and(|value| value == "1"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use effigy_kernel::custody::{Lifetime, ProcessSpec, Terminal};
    use effigy_ui::theme::resolve_color_enabled_with;
    use std::time::Duration;

    fn fake_spec(ansi: bool, preference: Option<(&str, &str)>) -> ProcessSpec {
        let mut env = BTreeMap::new();
        if let Some((key, value)) = preference {
            env.insert(key.into(), EnvValue::Plain(value.into()));
        }
        apply(&mut env, ansi);
        ProcessSpec {
            argv: vec!["fake".into()],
            cwd: ".".into(),
            env,
            grace: Duration::ZERO,
            lifetime: Lifetime::Finite(Duration::from_secs(1)),
            terminal: Terminal::None,
            label: "fake".into(),
        }
    }

    #[test]
    fn a_current_text_front_overrides_an_inherited_ansi_capability() {
        let _environment =
            crate::contract_test_support::EnvGuard::set_many(&[(CAPABILITY, Some("1".into()))]);
        assert!(initiating_ansi());
        let outer = enter(true);
        assert!(initiating_ansi());
        let inner = enter(false);
        assert!(!initiating_ansi());
        drop(inner);
        assert!(initiating_ansi());
        drop(outer);
        assert!(initiating_ansi());
    }

    #[test]
    fn fake_specs_keep_explicit_preferences_and_scope() {
        let enabled = fake_spec(true, None);
        assert_eq!(enabled.argv, vec![OsString::from("fake")]);
        assert!(
            matches!(enabled.env.get(OsStr::new("CARGO_TERM_COLOR")), Some(EnvValue::Plain(v)) if v == "always")
        );
        assert!(
            matches!(enabled.env.get(OsStr::new("CLICOLOR_FORCE")), Some(EnvValue::Plain(v)) if v == "1")
        );
        assert!(
            matches!(enabled.env.get(OsStr::new("FORCE_COLOR")), Some(EnvValue::Plain(v)) if v == "1")
        );
        assert_eq!(enabled.env.len(), 3);
        assert!(fake_spec(false, None).env.is_empty());
        for (key, value) in [
            ("NO_COLOR", ""),
            ("CARGO_TERM_COLOR", "never"),
            ("CARGO_TERM_COLOR", "auto"),
            ("CLICOLOR", "0"),
            ("CLICOLOR_FORCE", "0"),
            ("FORCE_COLOR", "0"),
            ("EFFIGY_COLOR", "never"),
            ("ANSI_COLORS_DISABLED", "1"),
            ("NODE_DISABLE_COLORS", "1"),
            ("TERM", "dumb"),
            ("CI", "1"),
        ] {
            let spec = fake_spec(true, Some((key, value)));
            assert_eq!(spec.env.len(), 1, "{key}");
            assert!(
                matches!(spec.env.get(OsStr::new(key)), Some(EnvValue::Plain(v)) if v == value)
            );
        }
    }

    #[test]
    fn container_color_env_assignments_require_an_ansi_front_without_opt_out() {
        let expected = [
            "CARGO_TERM_COLOR=always".to_owned(),
            "CLICOLOR_FORCE=1".to_owned(),
            "FORCE_COLOR=1".to_owned(),
        ];
        assert_eq!(container_env(&BTreeMap::new(), true), expected);
        assert!(container_env(&BTreeMap::new(), false).is_empty());
        for key in [
            "NO_COLOR",
            "CARGO_TERM_COLOR",
            "CLICOLOR_FORCE",
            "FORCE_COLOR",
            "EFFIGY_COLOR",
            "ANSI_COLORS_DISABLED",
            "NODE_DISABLE_COLORS",
            "CI",
        ] {
            let env = BTreeMap::from([(key.into(), EnvValue::Plain("1".into()))]);
            assert!(container_env(&env, true).is_empty(), "{key}");
        }
        let term = BTreeMap::from([("TERM".into(), EnvValue::Plain("dumb".into()))]);
        assert!(container_env(&term, true).is_empty());
    }

    #[test]
    fn relayed_helpers_ask_for_colour_only_on_a_colour_terminal_without_preferences() {
        let forced: Vec<(&str, &str)> = RELAYED_COLOR.to_vec();
        assert_eq!(relayed_color(&BTreeMap::new(), true), forced);
        assert!(forced.contains(&("EFFIGY_COLOR", "always")));
        // A piped or non-terminal output never asks for colour.
        assert!(relayed_color(&BTreeMap::new(), false).is_empty());
        // NO_COLOR and EFFIGY_COLOR=never both resolve to no colour upstream.
        let no_color = resolve_color_enabled_with(OutputMode::Auto, true, true);
        assert!(relayed_color(&BTreeMap::new(), no_color).is_empty());
        let never = resolve_color_enabled_with(OutputMode::Never, true, false);
        assert!(relayed_color(&BTreeMap::new(), never).is_empty());
        for key in [
            "NO_COLOR",
            "EFFIGY_COLOR",
            "CARGO_TERM_COLOR",
            "CLICOLOR_FORCE",
            "FORCE_COLOR",
            "ANSI_COLORS_DISABLED",
            "NODE_DISABLE_COLORS",
            "CI",
        ] {
            let env = BTreeMap::from([(key.into(), EnvValue::Plain("1".into()))]);
            assert!(relayed_color(&env, true).is_empty(), "{key}");
        }
        let term = BTreeMap::from([("TERM".into(), EnvValue::Plain("dumb".into()))]);
        assert!(relayed_color(&term, true).is_empty());
    }

    #[test]
    fn ambient_clicolor_one_still_applies_forced_colour() {
        for value in ["1", "true", "yes"] {
            let mut env = BTreeMap::new();
            env.insert("CLICOLOR".into(), EnvValue::Plain(value.into()));
            apply(&mut env, true);
            for (key, expected) in FORCED_COLOR {
                assert!(
                    matches!(env.get(OsStr::new(key)), Some(EnvValue::Plain(v)) if v == expected),
                    "{value} {key}"
                );
            }
            assert_eq!(env.len(), 4, "{value}");

            let mut ambient = BTreeMap::new();
            ambient.insert("CLICOLOR".into(), EnvValue::Plain(value.into()));
            let expected = [
                "CARGO_TERM_COLOR=always".to_owned(),
                "CLICOLOR_FORCE=1".to_owned(),
                "FORCE_COLOR=1".to_owned(),
            ];
            assert_eq!(container_env(&ambient, true), expected, "{value}");
            assert_eq!(
                relayed_color(&ambient, true),
                RELAYED_COLOR.to_vec(),
                "{value}"
            );
        }
    }

    #[test]
    fn ambient_clicolor_off_still_suppresses_forced_colour() {
        for value in ["0", "false", "no", "never", "NEVER"] {
            let mut env = BTreeMap::new();
            env.insert("CLICOLOR".into(), EnvValue::Plain(value.into()));
            apply(&mut env, true);
            assert_eq!(env.len(), 1, "{value}");
            assert!(container_env(&env, true).is_empty(), "{value}");
            assert!(relayed_color(&env, true).is_empty(), "{value}");
        }
    }
}
