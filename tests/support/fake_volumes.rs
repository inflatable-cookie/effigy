//! The fixture of the volume tests: two providers that each own a set of
//! volumes, answered by `fake_volume_runtime.sh`.

use std::fs;
use std::path::{Path, PathBuf};

use effigy_test_support::process::FixtureCommandExt;
use serde_json::{json, Value};

use crate::fake_containers::{effigy, install, Backend};

pub(crate) struct FakeVolumes {
    pub(crate) root: PathBuf,
    _owner: effigy_test_support::Fixture,
}

impl FakeVolumes {
    pub(crate) fn new(prefix: &str) -> Self {
        let owner = effigy_test_support::Fixture::new(prefix).expect("private volume fixture");
        let root = owner.path().to_path_buf();
        for dir in ["bin", "home", "colima", "volumes/docker", "volumes/colima"] {
            fs::create_dir_all(root.join(dir)).expect("create fixture directory");
        }
        install(&root.join("bin"), include_str!("fake_volume_runtime.sh"));
        Self {
            root,
            _owner: owner,
        }
    }

    /// Write one of the script's optional files.
    pub(crate) fn set(&self, file: &str, contents: &str) {
        fs::write(self.root.join(file), contents).expect("configure the fake volume runtime");
    }

    pub(crate) fn volume(&self, provider: &str, name: &str, labels: Value) {
        let record = json!({"Name": name, "Labels": labels, "UsageData": {"Size": 1024}});
        self.set(&format!("volumes/{provider}/{name}"), &record.to_string());
    }

    /// Run `container <args>` from `cwd` and return its result, or the error
    /// details when `status` is a failure.
    pub(crate) fn run(&self, backend: Backend, cwd: &Path, args: &[&str], status: i32) -> Value {
        let root = &self.root;
        let output = effigy(&root.join("home"), &root.join("bin"), backend)
            .args(["--json", "container"])
            .args(args)
            .current_dir(cwd)
            .env("COLIMA_HOME", root.join("colima"))
            .env("DOCKER_CONFIG", root.join("home/.docker"))
            // Make the Docker endpoint participate without a real socket or daemon.
            .env("DOCKER_HOST", "tcp://127.0.0.1:9")
            .env_remove("DOCKER_CONTEXT")
            .output_owned()
            .expect("run effigy against fake providers");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(
            output.status.code(),
            Some(status),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let mut envelope: Value = serde_json::from_str(&stdout).expect("command JSON");
        if status == 0 {
            envelope["result"].take()
        } else {
            assert_eq!(envelope["ok"], false, "{envelope}");
            envelope["error"]["details"].take()
        }
    }

    pub(crate) fn calls(&self) -> String {
        fs::read_to_string(self.root.join("calls")).unwrap_or_default()
    }

    pub(crate) fn removals(&self) -> Vec<String> {
        self.calls()
            .lines()
            .filter(|line| line.contains(" volume rm "))
            .map(str::to_owned)
            .collect()
    }
}
