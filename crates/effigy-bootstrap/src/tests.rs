use super::{
    derive_repo_name, normalize_bootstrap_repo_url, plan_bootstrap_request, render_bootstrap_plan,
    render_bootstrap_result, resolve_bootstrap_request, BootstrapRequest, PinnedSourceReport,
    SubmoduleReport,
};
use effigy_manifest::PinnedSourceState;
use std::path::{Path, PathBuf};

#[test]
fn derive_repo_name_supports_https_and_ssh_git_urls() {
    assert_eq!(
        derive_repo_name("https://github.com/inflatable-cookie/effigy.git"),
        Some("effigy".to_owned())
    );
    assert_eq!(
        derive_repo_name("git@github.com:inflatable-cookie/loophole.git"),
        Some("loophole".to_owned())
    );
    assert_eq!(
        derive_repo_name("ssh://git@github.com/inflatable-cookie/northstar.git"),
        Some("northstar".to_owned())
    );
}

#[test]
fn normalize_bootstrap_repo_url_rewrites_scp_style_ssh_remotes() {
    assert_eq!(
        normalize_bootstrap_repo_url("git@github.com:betterthanclay/effigy.git"),
        "ssh://git@github.com/betterthanclay/effigy"
    );
    assert_eq!(
        normalize_bootstrap_repo_url("https://github.com/betterthanclay/effigy.git"),
        "https://github.com/betterthanclay/effigy"
    );
}

#[test]
fn resolve_bootstrap_request_defaults_destination_under_cwd() {
    let cwd = Path::new("/tmp/dev");
    let resolved =
        resolve_bootstrap_request(cwd, Some("git@github.com:acme/app.git"), None, None, true)
            .expect("resolve request");
    assert_eq!(resolved.destination, cwd.join("app"));
    assert_eq!(resolved.destination_source, "cwd-default");
    assert_eq!(
        resolved.repo_url.as_deref(),
        Some("git@github.com:acme/app.git")
    );
    assert!(resolved.start_requested);
}

#[test]
fn resolve_bootstrap_request_refuses_a_branch_without_a_url() {
    let fixture = tempfile::tempdir().expect("temp dir");
    let error = resolve_bootstrap_request(fixture.path(), None, None, Some("main"), true)
        .expect_err("branch without url");
    assert!(error.to_string().contains("`--branch`"), "{error}");
}

#[test]
fn resolve_bootstrap_request_rejects_a_branch_that_looks_like_an_option() {
    let fixture = tempfile::tempdir().expect("temp dir");
    for branch in ["--upload-pack=touch-pwned", "-f"] {
        let error = resolve_bootstrap_request(
            fixture.path(),
            Some("git@github.com:acme/app.git"),
            None,
            Some(branch),
            true,
        )
        .expect_err("option-like branch");
        assert!(
            error.to_string().contains("must not start with `-`"),
            "{branch}: {error}"
        );
    }
}

#[test]
fn resolve_bootstrap_request_requires_an_existing_directory_without_a_url() {
    let fixture = tempfile::tempdir().expect("temp dir");
    let error =
        resolve_bootstrap_request(fixture.path(), None, Some(Path::new("missing")), None, true)
            .expect_err("missing checkout");
    assert!(error.to_string().contains("not a directory"), "{error}");
}

#[test]
fn a_plan_lists_clone_sources_submodules_setup_and_start() {
    let fixture = tempfile::tempdir().expect("temp dir");
    let checkout = fixture.path().join("app");
    std::fs::create_dir_all(&checkout).expect("mkdir");
    std::fs::write(
        checkout.join("effigy.toml"),
        r#"
[bootstrap]
setup = ["workspace:js:prepare", "db:seed"]
seed = ["container data seed", "seed:legacy"]
start = "dev"
submodules = true
"#,
    )
    .expect("write manifest");
    let request = resolve_bootstrap_request(fixture.path(), None, Some(&checkout), None, true)
        .expect("request");
    let plan = plan_bootstrap_request(&request).expect("plan");
    assert!(plan.manifest_found);
    assert_eq!(plan.setup, vec!["workspace:js:prepare", "db:seed"]);
    assert_eq!(plan.seed, vec!["container data seed", "seed:legacy"]);
    assert_eq!(plan.start.as_deref(), Some("dev"));
    assert!(plan.submodules);

    let text = render_bootstrap_plan(&plan, false);
    assert!(text.contains("clone: no"), "{text}");
    assert!(text.contains("sources: none"), "{text}");
    assert!(text.contains("submodules: recursive init"), "{text}");
    assert!(
        text.contains("setup: workspace:js:prepare, db:seed"),
        "{text}"
    );
    assert!(text.contains("start: dev"), "{text}");

    let json: serde_json::Value =
        serde_json::from_str(&render_bootstrap_plan(&plan, true)).expect("plan json");
    assert_eq!(json["schema"], "effigy.bootstrap.v1");
    assert_eq!(json["plan"]["setup"][0], "workspace:js:prepare");
    assert_eq!(json["plan"]["seed"][1], "seed:legacy");
    assert_eq!(json["plan"]["seed_requested"], false);
    assert_eq!(json["plan"]["start"], "dev");
    assert_eq!(json["plan"]["submodules"], true);
}

#[test]
fn a_plan_reports_an_unreadable_manifest_without_failing() {
    let fixture = tempfile::tempdir().expect("temp dir");
    let checkout = fixture.path().join("app");
    std::fs::create_dir_all(&checkout).expect("mkdir");
    std::fs::write(
        checkout.join("effigy.toml"),
        "[bootstrap]\nsubmodules = 5\n",
    )
    .expect("write manifest");
    let request = resolve_bootstrap_request(fixture.path(), None, Some(&checkout), None, true)
        .expect("request");
    let plan = plan_bootstrap_request(&request).expect("plan");
    assert!(plan.manifest_found);
    let reason = plan.manifest_unreadable.as_deref().unwrap_or_default();
    assert!(reason.contains("bootstrap"), "{reason}");
    let text = render_bootstrap_plan(&plan, false);
    assert!(text.contains("manifest: unreadable"), "{text}");
}

fn source_report(state: PinnedSourceState, dirty: bool) -> PinnedSourceReport {
    PinnedSourceReport {
        name: "book".to_owned(),
        git: "git@example.test:book.git".to_owned(),
        revision: "0123456789abcdef0123456789abcdef01234567".to_owned(),
        path: PathBuf::from("/dev/book"),
        state,
        head: Some("89abcdef0123456789abcdef0123456789abcdef".to_owned()),
        dirty,
        detail: Some("details".to_owned()),
    }
}

#[test]
fn a_result_renders_sources_submodules_setup_and_start() {
    let result = super::BootstrapExecutionResult {
        request: BootstrapRequest {
            repo_url: Some("git@example.test:app.git".to_owned()),
            destination: PathBuf::from("/dev/app"),
            destination_source: "explicit-path",
            branch: None,
            start_requested: true,
            ephemeral: false,
            runtime_scope: "primary".to_owned(),
            seed_requested: false,
            start_skip_reason: None,
        },
        root_repo_state: "cloned",
        manifest_path: PathBuf::from("/dev/app/effigy.toml"),
        manifest_found: true,
        bootstrap_contract_found: true,
        sources: vec![source_report(PinnedSourceState::Drift, true)],
        submodules: SubmoduleReport {
            requested: true,
            applied: false,
            drift: vec!["submodule `vendor/lib` has local changes; left untouched".to_owned()],
        },
        setup_selectors: vec!["prepare".to_owned()],
        seed_selectors: Vec::new(),
        seed_ran: Vec::new(),
        setup_ran: vec!["prepare".to_owned()],
        start_selector: Some("dev".to_owned()),
        start_ran: true,
        warnings: vec!["pinned source `book` is drift".to_owned()],
    };
    let text = render_bootstrap_result(&result, false);
    assert!(text.contains("root repo: cloned"), "{text}");
    assert!(text.contains("- source book: drift"), "{text}");
    assert!(text.contains("submodules: recursive init"), "{text}");
    assert!(text.contains("[warn] submodule `vendor/lib`"), "{text}");
    assert!(text.contains("setup: prepare"), "{text}");
    assert!(text.contains("start: dev (ran)"), "{text}");

    let json: serde_json::Value =
        serde_json::from_str(&render_bootstrap_result(&result, true)).expect("result json");
    assert_eq!(json["schema"], "effigy.bootstrap.v1");
    assert_eq!(json["sources"][0]["state"], "drift");
    assert_eq!(json["submodules"]["requested"], true);
    assert_eq!(json["setup"]["ran"][0], "prepare");
    assert_eq!(json["start"]["ran"], true);
}

#[test]
fn a_result_without_a_start_says_so() {
    let result = super::BootstrapExecutionResult {
        request: BootstrapRequest {
            repo_url: None,
            destination: PathBuf::from("/dev/app"),
            destination_source: "existing-checkout",
            branch: None,
            start_requested: true,
            ephemeral: false,
            runtime_scope: "primary".to_owned(),
            seed_requested: false,
            start_skip_reason: None,
        },
        root_repo_state: "existing",
        manifest_path: PathBuf::from("/dev/app/effigy.toml"),
        manifest_found: true,
        bootstrap_contract_found: false,
        sources: Vec::new(),
        submodules: SubmoduleReport::default(),
        setup_selectors: Vec::new(),
        seed_selectors: Vec::new(),
        seed_ran: Vec::new(),
        setup_ran: Vec::new(),
        start_selector: None,
        start_ran: false,
        warnings: Vec::new(),
    };
    let text = render_bootstrap_result(&result, false);
    assert!(text.contains("no [bootstrap] contract was found"), "{text}");
    assert!(text.contains("setup: none"), "{text}");
    assert!(text.contains("start: none"), "{text}");

    let json: serde_json::Value =
        serde_json::from_str(&render_bootstrap_result(&result, true)).expect("result json");
    assert_eq!(json["schema"], "effigy.bootstrap.v1");
    assert_eq!(json["manifest"]["bootstrap_contract_found"], false);
    assert_eq!(json["setup"]["ran"].as_array().map(Vec::len), Some(0));
    assert_eq!(json["start"]["ran"], false);
}

#[test]
fn scp_short_name_normalization_and_spaced_submodule_paths() {
    assert_eq!(
        derive_repo_name("git@host:repo.git").as_deref(),
        Some("repo")
    );
    assert_eq!(
        normalize_bootstrap_repo_url("git@host:repo.git/"),
        normalize_bootstrap_repo_url("ssh://git@host/repo/")
    );
    assert_eq!(
        super::parse_submodule_status(" abc123 dir with spaces (heads/main)"),
        Some((' ', "dir with spaces"))
    );
    assert_eq!(
        super::parse_submodule_status("-abc123 dir with spaces"),
        Some(('-', "dir with spaces"))
    );
    assert_eq!(
        super::parse_submodule_status("éabc123 dir with spaces (v1)"),
        Some(('é', "dir with spaces"))
    );
}

#[test]
fn clean_first_submodule_retains_marker_and_detects_dirty_files() {
    let root = tempfile::tempdir().unwrap();
    let child = root.path().join("child");
    let parent = root.path().join("parent");
    std::fs::create_dir(&child).unwrap();
    std::fs::create_dir(&parent).unwrap();
    let git = |dir: &Path, args: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    for dir in [&child, &parent] {
        git(dir, &["init", "-q"]);
        git(dir, &["config", "user.email", "test@example.test"]);
        git(dir, &["config", "user.name", "Test"]);
    }
    std::fs::write(child.join("file"), "clean").unwrap();
    git(&child, &["add", "file"]);
    git(&child, &["commit", "-qm", "initial"]);
    git(
        &parent,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            child.to_str().unwrap(),
            "vendor",
        ],
    );
    git(&parent, &["commit", "-qam", "submodule"]);
    let status = super::git_stdout(&parent, &["submodule", "status", "--recursive"]).unwrap();
    assert!(status.starts_with(' '), "{status:?}");
    assert!(super::prepare_submodules(&parent, true)
        .unwrap()
        .drift
        .is_empty());
    std::fs::write(parent.join("vendor/file"), "dirty").unwrap();
    assert!(super::prepare_submodules(&parent, true).unwrap().drift[0].contains("local changes"));
}
