use super::*;
use effigy_test_support::process::FixtureCommandExt;

#[test]
fn cli_config_global_json_mode_emits_machine_readable_payload() {
    let stdout = run_effigy(&["--json", "config"], None, false);
    let parsed: Value = serde_json::from_str(&stdout).expect("json parse");
    assert_eq!(parsed["schema"], "effigy.command.v1");
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["command"]["kind"], "task");
    assert_eq!(parsed["command"]["name"], "config");
    assert_eq!(parsed["result"]["schema"], "effigy.config.v1");
    assert_eq!(parsed["result"]["mode"], "reference");
    assert!(parsed["result"]["text"]
        .as_str()
        .is_some_and(|text| text.contains("# 086 - Manifest Key Reference")));
}

/// Plain and forced-color rows share one listing presentation contract; the
/// adjacent JSON test carries the same task in machine form.
#[test]
fn cli_tasks_color_policy_preserves_plain_and_styled_rows() {
    let root = write_catalog_build_workspace("cli-color-task-style");

    let catalog = root.file_name().unwrap().to_str().unwrap();
    for plain in [true, false] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_effigy"));
        command
            .arg("--repo")
            .arg(&root)
            .arg("tasks")
            .env("EFFIGY_COLOR", "always");
        if plain {
            command.env("NO_COLOR", "1");
        } else {
            command.env_remove("NO_COLOR");
        }
        let output = command.output_owned().expect("run tasks");
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8(output.stdout).expect("utf8 stdout");
        let required: &[&str] = if plain {
            assert!(!text.contains('\u{1b}'), "NO_COLOR output: {text}");
            &["EFFIGY", "Catalogs", catalog, "cattle-grid/build"]
        } else {
            &[
                "\u{1b}[1m\u{1b}[37mcattle-grid/build\u{1b}[0m",
                "\u{1b}[38;5;244mcattle-grid/effigy.toml\u{1b}[0m",
                "\u{1b}[2m\u{1b}[38;5;117mtsc -p tsconfig.json {args}\u{1b}[0m",
                "\u{1b}[1m\u{1b}[37mhelp\u{1b}[0m",
                "\u{1b}[38;5;244mShow general help (same as --help)\u{1b}[0m",
            ]
        };
        for marker in required {
            assert!(text.contains(marker), "{marker:?}: {text}");
        }
    }
}
