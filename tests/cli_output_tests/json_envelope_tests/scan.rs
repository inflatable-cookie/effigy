use super::*;

#[test]
fn cli_json_mode_scan_wraps_successes_and_findings() {
    type Scanner = (
        &'static str,
        fn(&Path),
        &'static [&'static str],
        &'static [&'static str],
    );
    let cases: &[Scanner] = &[
        (
            "god-files",
            write_god_file_fixture,
            &["--threshold", "10"],
            &["--threshold", "10", "--fail-on-findings", "--json"],
        ),
        (
            "duplicate-blocks",
            write_duplicate_block_fixture,
            &[],
            &["--fail-on-findings"],
        ),
    ];
    for &(scan, fixture, success, findings) in cases {
        for (ok, args) in [(true, success), (false, findings)] {
            let root = temp_workspace(&format!("scan-{scan}"));
            fs::write(root.join("effigy.toml"), "").expect("write manifest");
            fixture(&root);
            let parsed = run_scan_command(&root, scan, args);
            let schema = format!("effigy.scan.{scan}.v1");
            let result = if ok {
                assert_scan_success(&parsed, &schema, scan);
                &parsed["result"]
            } else {
                assert_scan_failure(&parsed, &schema);
                &parsed["error"]["details"]
            };
            assert_eq!(result["finding_count"], 1, "{scan} {args:?}");
        }
    }
}

#[test]
fn cli_json_mode_scan_retired_scanner_reports_its_replacement() {
    let root = temp_workspace("cli-json-scan-retired-scanner");
    fs::write(root.join("effigy.toml"), "").expect("write manifest");

    let parsed = run_scan_command(&root, "attention-markers", &[]);

    assert_eq!(parsed["schema"], "effigy.command.v1");
    assert_eq!(parsed["ok"], false);
    let message = parsed["error"]["message"].as_str().expect("error message");
    assert!(message.contains("removed in v0.15"), "{message}");
    assert!(message.contains("rg -n 'TODO|FIXME'"), "{message}");
    assert!(message.contains("CHANGELOG.md"), "{message}");
}
