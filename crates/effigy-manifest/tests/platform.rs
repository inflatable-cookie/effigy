use effigy_manifest::TaskManifest;

#[test]
fn platform_manifest_accepts_barge_grammar_and_rejects_invalid_values() {
    for (input, expected) in [
        (
            "host",
            format!(
                "{}-{}",
                if cfg!(target_os = "macos") {
                    "darwin"
                } else {
                    std::env::consts::OS
                },
                std::env::consts::ARCH
            ),
        ),
        ("linux", "linux-any".into()),
        ("darwin", "darwin-any".into()),
        ("macos", "darwin-any".into()),
        ("any", "any".into()),
        ("local", "local".into()),
    ] {
        let text = format!("[task_defaults]\nplatform = '{input}'\n[tasks.a]\nrun = 'true'\n[tasks.b]\nrun = 'true'\nplatform = 'any-arm64'\n");
        let manifest: TaskManifest = toml::from_str(&text).expect("valid platform");
        assert_eq!(
            manifest.task_platform(&manifest.tasks["a"]).to_string(),
            expected,
            "{input}"
        );
        assert_eq!(
            manifest.task_platform(&manifest.tasks["b"]).to_string(),
            "any-aarch64"
        );
    }
    for invalid in ["arm64", "bogus", "linux-unknown"] {
        for text in [
            format!("[task_defaults]\nplatform = '{invalid}'"),
            format!("[tasks.a]\nrun = 'true'\nplatform = '{invalid}'"),
        ] {
            assert!(toml::from_str::<TaskManifest>(&text).is_err(), "{text}");
        }
    }
}

#[test]
fn platform_step_shorthand_is_validated() {
    let manifest: TaskManifest =
        toml::from_str("[tasks]\nstep = { run = 'true', timeout_ms = 500, platform = 'linux' }")
            .expect("shorthand");
    assert_eq!(
        manifest.task_platform(&manifest.tasks["step"]).to_string(),
        "linux-any"
    );
    assert!(toml::from_str::<TaskManifest>(
        "[tasks]\nstep = { run = 'true', timeout_ms = 500, platform = 'arm64' }"
    )
    .is_err());
}
