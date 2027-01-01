//! Pure host environment provenance policy; no ambient reads or schema I/O.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use effigy_kernel::custody::{EnvValue, SecretValue};
use std::os::unix::ffi::OsStrExt as _;

/// The rule that made a value secret. An argv refusal names it, so an operator
/// can see why a key was withheld and which declaration would change that.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Provenance {
    /// Not secret: declared non-sensitive, a transport fact, a literal, or a
    /// value outside the ambient credential domain.
    Plain,
    /// The env schema declares the key `@sensitive`.
    DeclaredSecret,
    /// The value contains the bytes of a declared or injected secret.
    SecretAlias,
    /// An Effigy-injected secret value, not chosen by this classifier.
    Injected,
    /// An undeclared ambient value of eight bytes or more (contract 032, 052 K12).
    AmbientCandidate,
}

/// The classified environment and the rule behind each of its keys.
pub(super) type Classified = (BTreeMap<OsString, EnvValue>, BTreeMap<OsString, Provenance>);

/// Classifies every value and records the rule behind each key's provenance.
pub(super) fn classify_with_provenance(
    environment: BTreeMap<OsString, EnvValue>,
    literals: &BTreeMap<String, String>,
    schema: &BTreeMap<String, bool>,
    roots: &[PathBuf],
) -> std::io::Result<Classified> {
    let known = environment
        .iter()
        .filter_map(|(key, value)| match value {
            EnvValue::Secret(value) => Some(Ok(value.clone())),
            EnvValue::Plain(value)
                if schema.get(key.to_str()?) == Some(&true) && !value.is_empty() =>
            {
                Some(SecretValue::new(value.as_bytes().to_vec()))
            }
            EnvValue::Plain(_) => None,
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut values = BTreeMap::new();
    let mut provenance = BTreeMap::new();
    for (key, value) in environment {
        let EnvValue::Plain(value) = value else {
            provenance.insert(key.clone(), Provenance::Injected);
            values.insert(key, value);
            continue;
        };
        let name = key.to_str().unwrap_or("");
        let contains_secret = known
            .iter()
            .any(|secret| secret.occurs_in(value.as_bytes()));
        let schema_entry = schema.get(name);
        let plain = schema_entry.map(|secret| !secret).unwrap_or_else(|| {
            literals.contains_key(name)
                || nonsecret_transport(name)
                || ambient_root_path(&value, roots)
                || !ambient_credential_candidate(value.as_bytes())
        });
        let rule = if value.is_empty() {
            Provenance::Plain
        } else if schema_entry == Some(&true) {
            Provenance::DeclaredSecret
        } else if contains_secret {
            Provenance::SecretAlias
        } else if plain {
            Provenance::Plain
        } else {
            Provenance::AmbientCandidate
        };
        let value = if rule == Provenance::Plain {
            EnvValue::Plain(value)
        } else {
            EnvValue::Secret(SecretValue::new(value.as_bytes().to_vec())?)
        };
        provenance.insert(key.clone(), rule);
        values.insert(key, value);
    }
    Ok((values, provenance))
}

/// Names the first secret that any argument of the spawn argv carries, and the
/// rule that classified it. Matches the kernel guard's own argument scan, so a
/// secret that appears only in a shell argument is still named. The kernel guard
/// still refuses; this only adds the reason before spawn, and never the value.
pub(super) fn argv_refusal(
    values: &BTreeMap<OsString, EnvValue>,
    provenance: &BTreeMap<OsString, Provenance>,
    argv: &[OsString],
) -> Option<String> {
    values.iter().find_map(|(name, value)| {
        let EnvValue::Secret(secret) = value else {
            return None;
        };
        if !argv.iter().any(|arg| secret.occurs_in(arg.as_bytes())) {
            return None;
        }
        let key = effigy_kernel::custody::diagnostic_key(name);
        let rule = match provenance.get(name).copied().unwrap_or(Provenance::Injected) {
            Provenance::DeclaredSecret => "declared secret: @sensitive in the env schema".to_owned(),
            Provenance::SecretAlias => "its value contains a declared secret".to_owned(),
            Provenance::Injected => "an Effigy-injected secret".to_owned(),
            Provenance::Plain => "a classified secret".to_owned(),
            Provenance::AmbientCandidate => "undeclared ambient value of eight bytes or more; declare it non-sensitive in the env schema if it is not a credential".to_owned(),
        };
        Some(format!(
            "secret in argv from classified environment key `{key}` ({rule}); pass the value through environment access"
        ))
    })
}

/// Ambient settings are evidence of a credential only beyond the short-value
/// and decimal-integer domains. Explicit sensitivity and known aliases always
/// override this heuristic; the custody guard never relaxes classified secrets.
fn ambient_credential_candidate(value: &[u8]) -> bool {
    let digits = value
        .strip_prefix(b"+")
        .or_else(|| value.strip_prefix(b"-"))
        .unwrap_or(value);
    value.len() >= 8 && !(!digits.is_empty() && digits.iter().all(u8::is_ascii_digit))
}

/// Only whole absolute paths at or above a supplied root are metadata. Reject
/// parent traversal rather than interpreting it without filesystem context.
fn ambient_root_path(value: &std::ffi::OsStr, roots: &[PathBuf]) -> bool {
    let path = Path::new(value);
    path.is_absolute()
        && !path.components().any(|part| part == Component::ParentDir)
        && roots.iter().any(|root| {
            root.is_absolute()
                && !root.components().any(|part| part == Component::ParentDir)
                && root.starts_with(path)
        })
}

/// Transport/session facts with established non-secret meaning. Other inherited
/// values use the ambient credential rule unless declared by schema or literal.
fn nonsecret_transport(name: &str) -> bool {
    matches!(
        name,
        "T3CODE_PROJECT_ROOT"
            | "OXIDE_PLATFORM"
            // Oxide scratch_io.rs consumes this key as a host path like TMPDIR.
            | "OXIDE_SCRATCH_ROOT"
            | "EFFIGY_MANAGED_HOST_LISTENER_BIND"
            | "NEXTEST_RUN_ID"
            | "NEXTEST_TEST_GROUP"
            | "NEXTEST_PROFILE"
            | "NEXTEST_TEST_NAME"
            | "NEXTEST_BINARY_ID"
            | "NEXTEST_EXECUTION_MODE"
            | "CARGO_MANIFEST_DIR"
            | "CARGO_MANIFEST_PATH"
            | "CARGO_PKG_NAME"
            | "CARGO_PKG_VERSION"
            | "CARGO_PKG_VERSION_PRE"
            | "CARGO_PKG_AUTHORS"
            | "CARGO_PKG_DESCRIPTION"
            | "CARGO_PKG_HOMEPAGE"
            | "CARGO_PKG_REPOSITORY"
            | "CARGO_PKG_LICENSE"
            | "CARGO_PKG_LICENSE_FILE"
            | "CARGO_PKG_RUST_VERSION"
            | "XPC_SERVICE_NAME"
            | "LESS"
            | "PASEO_AGENT_CWD"
            | "PASEO_AGENT_ID"
            | "PASEO_CLI"
            | "PASEO_HOME"
            | "LC_ALL"
            | "LC_CTYPE"
            | "LC_MESSAGES"
            | "LC_COLLATE"
            | "LC_NUMERIC"
            | "LC_TIME"
            | "LC_MONETARY"
            | "PATH"
            | "HOME"
            | "USER"
            | "LOGNAME"
            | "SHELL"
            | "PWD"
            | "OLDPWD"
            | "_"
            | "LANG"
            | "TMPDIR"
            | "TMP"
            | "TEMP"
            | "TERM"
            | "COLORTERM"
            | "TERM_PROGRAM"
            | "TERM_PROGRAM_VERSION"
            // A host process's own output is followed as plain lines from its
            // log, so a nested Effigy there is in a pane too (effigy#729).
            | "HOST"
            | "PORT"
            | "EFFIGY_HOST_PROCESS_CONTAINER"
            | "EFFIGY_HOST_PROCESS_NAME"
            | "EFFIGY_HOST_PROCESS_LISTENER_BIND"
            | "EFFIGY_HOST_PROCESS_LISTENER_REPORT"
            | "EFFIGY_HOST_PROCESS_LISTENER_GENERATION"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStringExt;

    #[test]
    fn host_environment_provenance_preserves_secrets_and_plain_values() {
        let rows = [
            ("PATH", "/bin", false),
            ("NEXTEST_ATTEMPT", "1", false),
            ("NEXTEST_TOTAL_ATTEMPTS", "1", false),
            ("RUST_RECURSION_COUNT", "1", false),
            ("XPC_SERVICE_NAME", "0", false),
            ("XPC_FLAGS", "0x0", false),
            ("EFFIGY_ADMITTED", "1", false),
            ("CARGO_INCREMENTAL", "1", false),
            ("CARGO_PKG_VERSION_PATCH", "1", false),
            ("TOKEN", "hidden-value", true),
            ("ALIAS", "prefix-hidden-value-suffix", true),
            ("UNKNOWN", "opaque-value", true),
            ("MODE", "dev", false),
            ("INFERRED_ALIAS", "prefix-opaque-value-suffix", false),
            ("PUBLIC", "hello", false),
            ("LC_TOKEN", "opaque-too", true),
            ("LITERAL_SECRET", "987", true),
            ("PATH_ALIAS", "prefix-hidden-value", true),
            ("EMPTY_SECRET", "", false),
            ("ACCEPT_EULA", "Y", true),
            ("DOTNET_MULTILEVEL_LOOKUP", "0", false),
            ("FOO", "1", false),
            ("AGENT", "pi", false),
            ("BOOLEAN", "false", false),
            ("SEVEN", "abcdefg", false),
            ("EIGHT", "abcdefgh", true),
            ("DECIMAL", "+12345678901234567890", false),
            ("NEGATIVE", "-123456789", false),
            ("MIXED", "1234567x", true),
            ("SHORT_SECRET", "Y", true),
            ("SHORT_ALIAS", "prefix-Y-suffix", true),
            ("OWN_ALIAS", "prefix-Z-suffix", true),
        ];
        let mut rows = rows
            .into_iter()
            .map(|(key, value, secret)| (OsString::from(key), OsString::from(value), secret))
            .collect::<Vec<_>>();
        for (key, value, secret) in [
            (&b"short"[..], &b"\xff"[..], false),
            (&b"long"[..], &b"\xff\xff\xff\xff\xff\xff\xff\xff"[..], true),
            (&b"declared"[..], &b"\xfe"[..], true),
            (&b"\xff"[..], &b"\xfe"[..], true),
        ] {
            rows.push((
                OsString::from_vec(key.to_vec()),
                OsString::from_vec(value.to_vec()),
                secret,
            ));
        }
        let schema = [
            ("declared", true),
            ("TOKEN", true),
            ("PUBLIC", false),
            ("PATH_ALIAS", false),
            ("LITERAL_SECRET", true),
            ("EMPTY_SECRET", true),
            ("SHORT_SECRET", true),
            ("OWN", false),
        ]
        .map(|(key, secret)| (key.into(), secret))
        .into_iter()
        .collect();
        let literals = ["ALIAS", "MODE", "LITERAL_SECRET", "INFERRED_ALIAS"]
            .map(|key| (key.into(), String::new()))
            .into_iter()
            .collect();
        let mut values: BTreeMap<_, _> = rows
            .iter()
            .map(|(key, value, _)| (key.clone(), EnvValue::Plain(value.clone())))
            .collect();
        values.insert(
            "OWN".into(),
            EnvValue::Secret(SecretValue::new(b"Z".to_vec()).unwrap()),
        );
        let classified = classify(values, &literals, &schema).unwrap();
        for (key, original, secret) in rows {
            match &classified[&key] {
                EnvValue::Plain(value) => {
                    assert!(!secret, "{key:?}");
                    assert_eq!(value, &original);
                }
                EnvValue::Secret(value) => {
                    assert!(secret, "{key:?}");
                    assert!(value.occurs_in(original.as_bytes()));
                }
            }
        }
        assert!(matches!(classified[OsStr::new("OWN")], EnvValue::Secret(_)));
    }

    #[test]
    fn oxide_scratch_root_provenance_preserves_sensitivity_aliases_and_unknowns() {
        let scratch_root = "/Volumes/Stash/synthetic-oxide-scratch";
        let secret = "known-secret-value";
        let aliased_scratch = format!("/Volumes/Stash/{secret}/oxide-scratch");
        let unknown_credential = "opaque-unknown-credential";
        let other_path = "/Volumes/Stash/synthetic-other-path";

        // Default provenance treats OXIDE_SCRATCH_ROOT as plain path transport,
        // while unknown credentials and arbitrary path-valued keys remain Secret.
        let values = BTreeMap::from([
            (
                OsString::from("OXIDE_SCRATCH_ROOT"),
                EnvValue::Plain(OsString::from(scratch_root)),
            ),
            (
                OsString::from("UNRELATED_CREDENTIAL"),
                EnvValue::Plain(OsString::from(unknown_credential)),
            ),
            (
                OsString::from("GENERIC_SCRATCH_PATH"),
                EnvValue::Plain(OsString::from(other_path)),
            ),
        ]);
        let classified = classify(values, &BTreeMap::new(), &BTreeMap::new()).unwrap();
        assert!(matches!(
            &classified[OsStr::new("OXIDE_SCRATCH_ROOT")],
            EnvValue::Plain(value) if value == scratch_root
        ));
        assert!(matches!(
            classified[OsStr::new("UNRELATED_CREDENTIAL")],
            EnvValue::Secret(_)
        ));
        assert!(matches!(
            classified[OsStr::new("GENERIC_SCRATCH_PATH")],
            EnvValue::Secret(_)
        ));

        // Explicit schema sensitivity overrides nonsecret transport classification.
        let schema = BTreeMap::from([("OXIDE_SCRATCH_ROOT".to_owned(), true)]);
        let values = BTreeMap::from([(
            OsString::from("OXIDE_SCRATCH_ROOT"),
            EnvValue::Plain(OsString::from(scratch_root)),
        )]);
        let classified = classify(values, &BTreeMap::new(), &schema).unwrap();
        assert!(matches!(
            classified[OsStr::new("OXIDE_SCRATCH_ROOT")],
            EnvValue::Secret(_)
        ));

        // Injected EnvValue::Secret values stay Secret.
        let values = BTreeMap::from([(
            OsString::from("OXIDE_SCRATCH_ROOT"),
            EnvValue::Secret(SecretValue::new(scratch_root.as_bytes().to_vec()).unwrap()),
        )]);
        let classified = classify(values, &BTreeMap::new(), &BTreeMap::new()).unwrap();
        assert!(matches!(
            classified[OsStr::new("OXIDE_SCRATCH_ROOT")],
            EnvValue::Secret(_)
        ));

        // An OXIDE_SCRATCH_ROOT containing a known secret stays protected as an alias.
        let schema = BTreeMap::from([("KNOWN_SECRET".to_owned(), true)]);
        let values = BTreeMap::from([
            (
                OsString::from("KNOWN_SECRET"),
                EnvValue::Plain(OsString::from(secret)),
            ),
            (
                OsString::from("OXIDE_SCRATCH_ROOT"),
                EnvValue::Plain(OsString::from(&aliased_scratch)),
            ),
        ]);
        let classified = classify(values, &BTreeMap::new(), &schema).unwrap();
        assert!(matches!(
            classified[OsStr::new("KNOWN_SECRET")],
            EnvValue::Secret(_)
        ));
        assert!(matches!(
            classified[OsStr::new("OXIDE_SCRATCH_ROOT")],
            EnvValue::Secret(_)
        ));
    }

    fn plain(value: &str) -> EnvValue {
        EnvValue::Plain(OsString::from(value))
    }

    /// The values alone, for the rows that check classification and not provenance.
    fn classify(
        environment: BTreeMap<OsString, EnvValue>,
        literals: &BTreeMap<String, String>,
        schema: &BTreeMap<String, bool>,
    ) -> std::io::Result<BTreeMap<OsString, EnvValue>> {
        classify_with_provenance(environment, literals, schema, &[]).map(|(values, _)| values)
    }

    /// The spawn argv shape: `/bin/sh -c <run>`.
    fn shell_argv(run: &str) -> Vec<OsString> {
        vec![
            OsString::from("/bin/sh"),
            OsString::from("-c"),
            OsString::from(run),
        ]
    }

    #[test]
    fn argv_refusal_names_a_secret_that_only_a_shell_argument_carries() {
        // The kernel guard scans every argument, so a secret equal to the shell
        // path or to `-c` is refused too, and the refusal must name its rule.
        for (key, secret) in [("SHELL_PATH", "/bin/sh"), ("FLAG", "-c")] {
            let values = BTreeMap::from([(OsString::from(key), plain(secret))]);
            let schema = BTreeMap::from([(key.to_owned(), true)]);
            let (classified, provenance) =
                classify_with_provenance(values, &BTreeMap::new(), &schema, &[]).unwrap();
            let refusal = argv_refusal(&classified, &provenance, &shell_argv("exec sleep 1"))
                .unwrap_or_else(|| panic!("a shell-argument-only {key} must be named"));
            assert!(
                refusal.contains(&format!("classified environment key `{key}`"))
                    && refusal.contains("declared secret: @sensitive in the env schema"),
                "{refusal}"
            );
            assert!(!refusal.contains(secret), "{refusal}");
        }
    }

    #[test]
    fn argv_refusal_names_a_declared_secret_without_its_value() {
        let canary = "declared-canary-value";
        let values = BTreeMap::from([(OsString::from("DB_PASSWORD"), plain(canary))]);
        let schema = BTreeMap::from([("DB_PASSWORD".to_owned(), true)]);
        let (classified, provenance) =
            classify_with_provenance(values, &BTreeMap::new(), &schema, &[]).unwrap();
        let run = format!("exec tool # {canary}");
        let refusal =
            argv_refusal(&classified, &provenance, &shell_argv(&run)).expect("a declared secret");
        assert!(
            refusal.contains("classified environment key `DB_PASSWORD`")
                && refusal.contains("declared secret: @sensitive in the env schema"),
            "{refusal}"
        );
        assert!(!refusal.contains(canary), "{refusal}");
    }

    #[test]
    fn argv_refusal_names_an_undeclared_ambient_path_and_a_declared_one_passes() {
        let path = "/Volumes/Stash/synthetic-scratch-path";
        let run = format!("exec tool # {path}");

        // Undeclared, an ambient path of eight bytes or more is still withheld,
        // and the refusal says which rule classified it.
        let values = BTreeMap::from([(OsString::from("S"), plain(path))]);
        let (classified, provenance) =
            classify_with_provenance(values, &BTreeMap::new(), &BTreeMap::new(), &[]).unwrap();
        assert_eq!(provenance[OsStr::new("S")], Provenance::AmbientCandidate);
        let refusal = argv_refusal(&classified, &provenance, &shell_argv(&run))
            .expect("an ambient candidate");
        assert!(
            refusal.contains("classified environment key `S`")
                && refusal.contains("undeclared ambient value")
                && refusal.contains("declare it non-sensitive in the env schema"),
            "{refusal}"
        );
        assert!(!refusal.contains(path), "{refusal}");

        // Declared non-sensitive in the env schema, the same value is plain
        // and no longer named as a secret in argv.
        let values = BTreeMap::from([(OsString::from("S"), plain(path))]);
        let schema = BTreeMap::from([("S".to_owned(), false)]);
        let (classified, provenance) =
            classify_with_provenance(values, &BTreeMap::new(), &schema, &[]).unwrap();
        assert_eq!(provenance[OsStr::new("S")], Provenance::Plain);
        assert!(argv_refusal(&classified, &provenance, &shell_argv(&run)).is_none());
    }

    #[test]
    fn a_value_containing_a_declared_secret_is_named_as_an_alias() {
        let secret = "known-secret-value";
        let values = BTreeMap::from([
            (OsString::from("KNOWN_SECRET"), plain(secret)),
            (
                OsString::from("ALIAS_ROOT"),
                plain(&format!("/Volumes/Stash/{secret}/scratch")),
            ),
        ]);
        let schema = BTreeMap::from([("KNOWN_SECRET".to_owned(), true)]);
        let (_, provenance) =
            classify_with_provenance(values, &BTreeMap::new(), &schema, &[]).unwrap();
        assert_eq!(
            provenance[OsStr::new("ALIAS_ROOT")],
            Provenance::SecretAlias
        );
        assert_eq!(
            provenance[OsStr::new("KNOWN_SECRET")],
            Provenance::DeclaredSecret
        );
    }
    #[test]
    fn ambient_checkout_paths_and_secret_precedence() {
        let roots = [
            PathBuf::from("/work/app"),
            PathBuf::from("/work/app/service"),
            PathBuf::from("/alias/app"),
        ];
        for (value, allowed) in [
            ("/work/app", true),
            ("/work/app/", true),
            ("/work", true),
            ("/work/", true),
            ("/work/app/service", true),
            ("/work/app/service/", true),
            ("/alias/app", true),
            ("/work/app-secret", false),
            ("/work/app/private", false),
            ("key=/work/app", false),
            ("https://host/work/app", false),
            ("/work/app:/other", false),
            ("/work/app/../secret", false),
        ] {
            let values = BTreeMap::from([(OsString::from("UNKNOWN"), plain(value))]);
            let (values, provenance) =
                classify_with_provenance(values, &BTreeMap::new(), &BTreeMap::new(), &roots)
                    .unwrap();
            assert_eq!(
                argv_refusal(
                    &values,
                    &provenance,
                    &shell_argv(&format!("exec tool # {value}"))
                )
                .is_none(),
                allowed,
                "{value}"
            );
        }
        for (name, value, schema, expected) in [
            (
                "UNKNOWN",
                "/work/app",
                BTreeMap::from([("UNKNOWN".to_owned(), true)]),
                Provenance::DeclaredSecret,
            ),
            (
                "T3CODE_PROJECT_ROOT",
                "/other/checkout",
                BTreeMap::new(),
                Provenance::Plain,
            ),
            (
                "T3_ACP_MCP_AUTHORIZATION",
                "opaque-credential",
                BTreeMap::new(),
                Provenance::AmbientCandidate,
            ),
        ] {
            let values = BTreeMap::from([(OsString::from(name), plain(value))]);
            let (values, provenance) =
                classify_with_provenance(values, &BTreeMap::new(), &schema, &roots).unwrap();
            assert_eq!(provenance[OsStr::new(name)], expected);
            assert_eq!(
                argv_refusal(&values, &provenance, &shell_argv(value)).is_none(),
                expected == Provenance::Plain
            );
        }
        let values = BTreeMap::from([
            (OsString::from("UNKNOWN"), plain("/work/app")),
            (OsString::from("SECRET"), plain("app")),
        ]);
        let schema = BTreeMap::from([("SECRET".to_owned(), true)]);
        let (values, provenance) =
            classify_with_provenance(values, &BTreeMap::new(), &schema, &roots).unwrap();
        assert_eq!(provenance[OsStr::new("UNKNOWN")], Provenance::SecretAlias);
        assert!(argv_refusal(&values, &provenance, &shell_argv("/work/app")).is_some());
    }
}
