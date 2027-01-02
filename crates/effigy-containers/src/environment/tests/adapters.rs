//! Backend selection and inventory proofs (§12.2): fake `colima` and
//! `docker` executables record every invocation. The selected backend issues
//! exactly its own inventory calls, and the unselected backend sees none. The
//! apply and the stop are not adapter work: the caller passes them to the
//! kernel as one effect.

use super::*;
use std::os::unix::fs::PermissionsExt;

const ID: &str = "87c434af41df6f447bfb13218637f97b211098ffe97573a00c766c56f5008cdd";

struct FakeTools {
    _dir: effigy_test_support::Fixture,
    bin: PathBuf,
    logs: PathBuf,
    previous_path: Option<std::ffi::OsString>,
    // Held until `Drop` restores PATH: shared-process test runs share it.
    _env: std::sync::MutexGuard<'static, ()>,
}

impl FakeTools {
    fn install() -> Self {
        let env = crate::test_env_lock();
        let dir = home();
        let bin = dir.path().join("bin");
        let logs = dir.path().join("logs");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&logs).unwrap();
        let inspect = dir.path().join("inspect.json");
        std::fs::copy(
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/environment/underlay-workspace.inspect.json"
            ),
            &inspect,
        )
        .unwrap();
        for tool in ["colima", "docker"] {
            let script = bin.join(tool);
            std::fs::write(
                &script,
                format!(
                    "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}/{tool}'\ncase \" $* \" in\n  *' ps '*) echo {ID} ;;\n  *' inspect '*) cat '{}' ;;\nesac\nexit 0\n",
                    logs.display(),
                    inspect.display(),
                ),
            )
            .unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let previous_path = std::env::var_os("PATH");
        let mut path = std::ffi::OsString::from(&bin);
        if let Some(previous) = &previous_path {
            path.push(":");
            path.push(previous);
        }
        std::env::set_var("PATH", path);
        Self {
            _dir: dir,
            bin,
            logs,
            previous_path,
            _env: env,
        }
    }

    fn calls(&self, tool: &str) -> Vec<String> {
        std::fs::read_to_string(self.logs.join(tool))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

impl Drop for FakeTools {
    fn drop(&mut self) {
        let _ = &self.bin;
        match self.previous_path.take() {
            Some(path) => std::env::set_var("PATH", path),
            None => std::env::remove_var("PATH"),
        }
    }
}

fn exercise(selection: BackendSelection, tools: &FakeTools) -> Vec<Workload> {
    let workdir = tools.logs.parent().unwrap().to_path_buf();
    match super::super::backend::inventory(&selection, &workdir, PROJECT) {
        Observed::Verified(rows, _) => rows,
        other => panic!("inventory: {other:?}"),
    }
}

#[test]
fn each_adapter_targets_only_its_own_cli() {
    let tools = FakeTools::install();
    let colima_rows = exercise(selection(), &tools);
    let expected_colima = [
        format!(
            "nerdctl --profile fixture -- ps --all --no-trunc --filter label=com.docker.compose.project={PROJECT} --format {{{{.ID}}}}"
        ),
        format!("nerdctl --profile fixture -- inspect {ID}"),
        format!("nerdctl --profile fixture -- ps --all --no-trunc --filter label=com.docker.compose.project={PROJECT} --format {{{{.ID}}}}"),
    ];
    assert_eq!(tools.calls("colima"), expected_colima);
    assert!(
        tools.calls("docker").is_empty(),
        "unselected backend was called"
    );
    assert_eq!(colima_rows.len(), 1);
    assert_eq!(colima_rows[0].id, ID);
    assert!(colima_rows[0].running);
    assert_eq!(
        colima_rows[0]
            .labels
            .get("com.effigy.scope")
            .map(String::as_str),
        Some("4677bfcb81da18054ef32e71aa3f3c29")
    );

    let docker_selection = BackendSelection {
        kind: if cfg!(target_os = "macos") {
            BackendKind::DockerDesktop
        } else {
            BackendKind::DockerEngine
        },
        engine: crate::BackendId::docker_compose(),
        context: "default".into(),
        reason: BackendReason::UserPreference,
        unknown: None,
    };
    let docker_rows = exercise(docker_selection, &tools);
    assert_eq!(
        tools.calls("docker"),
        [
            format!(
                "--context default ps --all --no-trunc --filter label=com.docker.compose.project={PROJECT} --format {{{{.ID}}}}"
            ),
            format!("--context default inspect {ID}"),
            format!("--context default ps --all --no-trunc --filter label=com.docker.compose.project={PROJECT} --format {{{{.ID}}}}"),
        ]
    );
    assert_eq!(
        tools.calls("colima"),
        expected_colima,
        "the docker phase must not issue colima calls"
    );
    assert_eq!(docker_rows.len(), 1);
}

#[test]
fn selection_reasons_follow_policy_precedence() {
    let _env = crate::test_env_lock();
    let home = home();
    let previous = (
        std::env::var_os("HOME"),
        std::env::var_os("EFFIGY_COMPOSE_BACKEND"),
    );
    std::env::set_var("HOME", home.path());
    std::env::remove_var("EFFIGY_COMPOSE_BACKEND");
    let policy = super::policy(home.path());
    // The engine and precedence are `crate::backend::exact_backend`'s; this
    // seam adds the context and the reason it shows.
    let selected = select_backend(home.path(), &policy);
    assert_eq!(selected.kind, BackendKind::Colima);
    assert_eq!(selected.context, policy.profile);
    assert_eq!(
        selected.reason,
        BackendReason::ManifestDriver("colima".into())
    );
    // A record the store does not hold grants nothing: it is used only when
    // the exact backend names the record as its source.
    let mut recorded = selected.clone();
    recorded.context = "recorded".into();
    recorded.reason = BackendReason::Recorded("user-preference".into());
    assert_eq!(
        effective_backend(home.path(), &policy, Some(&recorded)),
        selected
    );
    // An explicit backend for this invocation outranks every other source.
    std::env::set_var("EFFIGY_COMPOSE_BACKEND", "docker");
    let explicit = effective_backend(home.path(), &policy, Some(&recorded));
    assert_eq!(explicit.engine, crate::BackendId::docker_compose());
    assert_eq!(
        explicit.reason,
        BackendReason::EnvironmentVariable("docker".into())
    );
    assert!(explicit
        .describe()
        .contains("EFFIGY_COMPOSE_BACKEND=docker"));
    let (home, backend) = previous;
    match home {
        Some(home) => std::env::set_var("HOME", home),
        None => std::env::remove_var("HOME"),
    }
    match backend {
        Some(backend) => std::env::set_var("EFFIGY_COMPOSE_BACKEND", backend),
        None => std::env::remove_var("EFFIGY_COMPOSE_BACKEND"),
    }
}

fn docker_selection() -> BackendSelection {
    BackendSelection {
        kind: if cfg!(target_os = "macos") {
            BackendKind::DockerDesktop
        } else {
            BackendKind::DockerEngine
        },
        engine: crate::BackendId::docker_compose(),
        context: "default".into(),
        reason: BackendReason::UserPreference,
        unknown: None,
    }
}

#[test]
fn docker_context_and_endpoint_are_explicit_on_apply_and_observation() {
    let tools = FakeTools::install();
    let workdir = tools.logs.parent().unwrap();
    for (context, flag) in [
        ("named-fixture", "--context"),
        ("unix:///fixture.sock", "--host"),
        ("/owned/docker.sock", "--host"),
        ("tcp://127.0.0.1:2376", "--host"),
    ] {
        let mut selected = docker_selection();
        selected.context = context.into();
        let (_, argv) = selected
            .compose_invocation(&["compose".into(), "up".into(), "-d".into()])
            .unwrap();
        assert_eq!(argv[0], flag);
        assert_eq!(argv[1], context);
        let env: std::collections::BTreeMap<_, _> =
            crate::environment::DockerTarget::resolve(context)
                .environment()
                .into_iter()
                .collect();
        let variable = if flag == "--host" {
            "DOCKER_HOST"
        } else {
            "DOCKER_CONTEXT"
        };
        assert_eq!(env.get(std::ffi::OsStr::new(variable)).unwrap(), context);
        if flag == "--host" {
            assert_eq!(env[std::ffi::OsStr::new("DOCKER_CONTEXT")], "");
        }

        assert!(matches!(
            super::super::backend::inventory(&selected, workdir, PROJECT),
            Observed::Verified(_, _)
        ));
        assert!(tools
            .calls("docker")
            .iter()
            .any(|call| call.starts_with(&format!("{flag} {context} ps"))));
    }
}

#[test]
fn unreadable_selected_context_refuses_without_launching_a_cli() {
    let tools = FakeTools::install();
    let workdir = tools.logs.parent().unwrap();
    let mut selected = docker_selection();
    selected.context.clear();
    assert!(matches!(
        selected.compose_invocation(&["compose".into(), "up".into()]),
        Err(BackendError::Refused(_))
    ));
    assert!(matches!(
        super::super::backend::inventory(&selected, workdir, PROJECT),
        Observed::Unknown(_)
    ));
    assert!(tools.calls("docker").is_empty());
}
