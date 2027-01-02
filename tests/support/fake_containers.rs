//! One launcher and one fake container runtime for the whole-command tests.
//!
//! Every launch names its backend. There is no default, because a shared one
//! would hide a fault that reaches only the other backend.

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use effigy_test_support::process::FixtureCommandExt;

/// The backend a launch selects, and how Effigy learns about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Backend {
    /// `EFFIGY_COMPOSE_BACKEND=docker`.
    Docker,
    /// `EFFIGY_COMPOSE_BACKEND=colima`.
    Colima,
    /// No override: Effigy finds Colima through the fixture's own `PATH`.
    DetectedColima,
}

impl Backend {
    fn program(self) -> &'static str {
        match self {
            Self::Docker => "docker",
            Self::Colima | Self::DetectedColima => "colima",
        }
    }
}

/// An `effigy` command with a private home, the fakes in `bin` first on `PATH`
/// and the named backend.
pub(crate) fn effigy(home: &Path, bin: &Path, backend: Backend) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_effigy"));
    command
        .env("NO_COLOR", "1")
        .env("HOME", home)
        .env("EFFIGY_TEST_CONTAINERS_HOME", home.join(".effigy"))
        .env("PATH", path_with(bin));
    match backend {
        Backend::Docker => command.env("EFFIGY_COMPOSE_BACKEND", "docker"),
        Backend::Colima => command.env("EFFIGY_COMPOSE_BACKEND", "colima"),
        Backend::DetectedColima => command.env_remove("EFFIGY_COMPOSE_BACKEND"),
    };
    command
}

pub(crate) fn path_with(bin: &Path) -> OsString {
    let inherited = std::env::var_os("PATH").expect("PATH");
    std::env::join_paths(
        std::iter::once(bin.to_path_buf()).chain(std::env::split_paths(&inherited)),
    )
    .expect("fixture PATH")
}

/// Install one script as both `colima` and `docker`.
pub(crate) fn install(bin: &Path, script: &str) {
    for program in ["colima", "docker"] {
        write_executable(&bin.join(program), script);
    }
}

pub(crate) fn write_executable(path: &Path, contents: &str) {
    fs::write(path, contents).expect("write executable");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod executable");
}

/// A checkout whose `colima` and `docker` are both `fake_container_runtime.sh`:
/// the named backend runs one `fixture-web-dev` stack, and the other refuses.
pub(crate) struct FakeContainers {
    pub(crate) root: PathBuf,
    /// The private `HOME`, kept apart from the checkout root: a checkout that
    /// is its own `HOME` puts its journal where the machine store looks for an
    /// unimported predecessor, and every shared read refuses.
    pub(crate) home: PathBuf,
    pub(crate) bin: PathBuf,
    backend: Backend,
    _owner: Option<effigy_test_support::Fixture>,
}

impl FakeContainers {
    pub(crate) fn new(prefix: &str, backend: Backend) -> Self {
        let owner =
            effigy_test_support::Fixture::workspace(prefix).expect("exclusive fake runtime root");
        let mut fake = Self::at(owner.path(), backend);
        fake._owner = Some(owner);
        fake
    }

    /// Install into a checkout that another fixture owns.
    pub(crate) fn at(root: &Path, backend: Backend) -> Self {
        let root = fs::canonicalize(root).expect("canonical fixture root");
        let (home, bin) = (root.join("home"), root.join("bin"));
        fs::create_dir_all(home.join(".colima")).expect("private fixture home");
        fs::create_dir_all(&bin).expect("fake runtime bin");
        fs::write(root.join("package.json"), "{}\n").expect("fixture marker");
        fs::write(root.join("backend"), backend.program()).expect("name the backend");
        let inspect = serde_json::json!([{
            "Id": "a".repeat(64),
            "Name": "/fixture-web-dev-app-1",
            "State": {"Status": "running", "Running": true},
            "Config": {"Labels": {
                "com.docker.compose.project": "fixture-web-dev",
                "com.docker.compose.service": "app",
                "com.docker.compose.oneoff": "False",
                "com.docker.compose.project.working_dir": root
            }},
            "NetworkSettings": {"Ports": {
                "80/tcp": [{"HostIp": "0.0.0.0", "HostPort": "8080"}]
            }},
            "Mounts": [{
                "Type": "volume",
                "Name": "fixture-web-dev-app-pnpm-store",
                "Destination": "/home/dev/.local/share/pnpm/store",
                "RW": true
            }]
        }]);
        fs::write(
            root.join("owned-container-inspect.json"),
            inspect.to_string(),
        )
        .expect("owned container inspect");
        install(&bin, include_str!("fake_container_runtime.sh"));
        Self {
            root,
            home,
            bin,
            backend,
            _owner: None,
        }
    }

    /// Start with the Colima VM already running.
    pub(crate) fn running(self) -> Self {
        fs::write(self.root.join("colima-running"), "running\n").expect("running fake Colima");
        self
    }

    /// List the service only between `up` and `down`, not all the time.
    pub(crate) fn tracking_service(self) -> Self {
        fs::write(self.root.join("service-tracked"), "").expect("track the fake service");
        self
    }

    pub(crate) fn service(&self) -> PathBuf {
        self.root.join("service-running")
    }

    pub(crate) fn effigy(&self) -> Command {
        let mut command = effigy(&self.home, &self.bin, self.backend);
        // No VM mounts this checkout, so where it lives does not matter.
        command.env("EFFIGY_TEST_SKIP_COLIMA_HOST_PATH_CHECK", "1");
        command
    }

    /// `effigy <args> --repo <root>`.
    pub(crate) fn command(&self, args: &[&str]) -> Command {
        let mut command = self.effigy();
        command.args(args).arg("--repo").arg(&self.root);
        command
    }

    pub(crate) fn run(&self, args: &[&str]) -> Output {
        self.command(args).output_owned().expect("run effigy")
    }

    /// The result of a `--json` command that must succeed.
    pub(crate) fn result(&self, args: &[&str]) -> serde_json::Value {
        json_result(&self.run(args))
    }

    /// Every call the named backend received, one `<epoch> <argv>` per line.
    pub(crate) fn calls(&self) -> String {
        fs::read_to_string(
            self.root
                .join(format!("{}-args.log", self.backend.program())),
        )
        .unwrap_or_default()
    }
}

impl Drop for FakeContainers {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        let other = match self.backend {
            Backend::Docker => "colima",
            Backend::Colima | Backend::DetectedColima => "docker",
        };
        let calls = fs::read_to_string(self.root.join(format!("{other}-args.log")));
        assert!(calls.is_err(), "{other} was called too: {calls:?}");
    }
}

pub(crate) fn json_result(output: &Output) -> serde_json::Value {
    assert!(output.status.success(), "command failed: {output:?}");
    let mut envelope: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("command JSON");
    envelope["result"].take()
}
