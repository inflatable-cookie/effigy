use effigy_manifest::TaskManifest;

#[test]
fn platform_manifest_accepts_barge_grammar_and_rejects_invalid_values() {
    let host_with_needs = format!(
        "{}-{}+cores=8+memory=16g",
        if cfg!(target_os = "macos") {
            "darwin"
        } else {
            std::env::consts::OS
        },
        std::env::consts::ARCH
    );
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
        ("arm64", "any-aarch64".into()),
        ("aarch64", "any-aarch64".into()),
        ("x86_64", "any-x86_64".into()),
        ("amd64", "any-x86_64".into()),
        ("any+display", "any+display".into()),
        ("any+display+remote", "any+display+remote".into()),
        ("linux-x86_64+gpu", "linux-x86_64+gpu".into()),
        ("host+cores=8+memory=16g", host_with_needs),
        ("linux+label=oxide", "linux-any+label=oxide".into()),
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
    for invalid in ["bogus", "linux-unknown", "linux+dispaly", "any+cores=0"] {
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
    let bare_arch: TaskManifest =
        toml::from_str("[tasks]\nstep = { run = 'true', timeout_ms = 500, platform = 'arm64' }")
            .expect("bare architecture");
    assert_eq!(
        bare_arch
            .task_platform(&bare_arch.tasks["step"])
            .to_string(),
        "any-aarch64"
    );
    assert!(toml::from_str::<TaskManifest>(
        "[tasks]\nstep = { run = 'true', timeout_ms = 500, platform = 'bogus' }"
    )
    .is_err());
}

#[test]
fn test_suite_platform_uses_barge_grammar_and_rejects_invalid_values() {
    let host_with_needs = format!(
        "{}-{}+cores=8+memory=16g",
        if cfg!(target_os = "macos") {
            "darwin"
        } else {
            std::env::consts::OS
        },
        std::env::consts::ARCH
    );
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
        ("arm64", "any-aarch64".into()),
        ("aarch64", "any-aarch64".into()),
        ("x86_64", "any-x86_64".into()),
        ("amd64", "any-x86_64".into()),
        ("any+display", "any+display".into()),
        ("any+display+remote", "any+display+remote".into()),
        ("linux-x86_64+gpu", "linux-x86_64+gpu".into()),
        ("host+cores=8+memory=16g", host_with_needs),
        ("linux+label=oxide", "linux-any+label=oxide".into()),
    ] {
        let text = format!("[test.suites.unit]\nrun = 'true'\nplatform = '{input}'\n");
        let manifest: TaskManifest = toml::from_str(&text).expect("valid suite platform");
        let declared = manifest.test.as_ref().expect("test config").suites["unit"]
            .platform()
            .expect("suite platform");
        assert_eq!(declared, &expected, "{input}");
    }

    for invalid in ["bogus", "linux-unknown", "linux+dispaly", "any+cores=0"] {
        let text = format!("[test.suites.unit]\nrun = 'true'\nplatform = '{invalid}'\n");
        assert!(toml::from_str::<TaskManifest>(&text).is_err(), "{text}");
    }
}
