use super::*;
use crate::support::{parse_stdout_json, private_effigy_home};

#[test]
fn cli_json_mode_wraps_core_command_payloads() {
    for (command, schema, manifest) in [
        (
            "tasks",
            "effigy.tasks.v1",
            Some("[tasks.dev]\nrun = 'printf dev'\n"),
        ),
        (
            "doctor",
            "effigy.doctor.v1",
            Some("[tasks.health]\nrun = 'printf healthy'\n"),
        ),
        ("deps", "effigy.deps.status.v1", None),
    ] {
        let root = temp_workspace(&format!("cli-json-{command}"));
        if let Some(manifest) = manifest {
            fs::write(root.join("effigy.toml"), manifest).expect("write manifest");
        }
        let repo = root.to_str().unwrap();
        let args = if command == "deps" {
            ["--repo", repo, "--json", command]
        } else {
            ["--json", command, "--repo", repo]
        };
        let output = Command::new(env!("CARGO_BIN_EXE_effigy"))
            .args(args)
            .env("NO_COLOR", "1")
            .env("EFFIGY_TEST_CONTAINERS_HOME", private_effigy_home())
            .output_owned()
            .expect("run effigy");
        assert!(output.status.success(), "{command}: {output:?}");
        let json = parse_stdout_json(&output);
        assert_eq!(json["schema"], "effigy.command.v1", "{command}");
        assert_eq!(json["ok"], true, "{command}");
        assert_eq!(json["command"]["kind"], command);
        assert_eq!(json["command"]["name"], command);
        assert_eq!(json["result"]["schema"], schema);
        if command == "deps" {
            assert_eq!(
                json["result"]["repo_root"],
                fs::canonicalize(&root).unwrap().display().to_string()
            );
            assert_eq!(json["result"]["links"], serde_json::json!([]));
        }
    }
}
