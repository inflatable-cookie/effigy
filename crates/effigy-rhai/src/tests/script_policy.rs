use super::*;

#[test]
fn run_effigy_json_surfaces_callback_errors_as_runtime_errors() {
    let root = temp_root("effigy-json-error");
    let context = ScriptContext {
        cwd: root.clone(),
        repo_root: root,
        task_name: "demo".to_owned(),
        stop_requested: install_stop_requested_flag().expect("stop flag"),
    };
    let callbacks = HostCallbacks {
        run_task: callbacks().run_task,
        run_effigy: Arc::new(|_, _, _| {
            Err(EffigyCommandError {
                message: "boom".to_owned(),
                rendered_output: "rendered".to_owned(),
            })
        }),
        run_feature: callbacks().run_feature,
        container_up: callbacks().container_up,
        container_down: callbacks().container_down,
        container_shell: callbacks().container_shell,
        container_exec: callbacks().container_exec,
        container_exec_with_options: callbacks().container_exec_with_options,
        container_exec_stream: callbacks().container_exec_stream,
    };

    let error = execute_rhai_script(&context, "effigy::run_json([\"demo\"]);", &[], &callbacks)
        .expect_err("must fail");
    let rendered = error.to_string();
    assert!(rendered.contains("boom"), "{rendered}");
    assert!(
        !rendered.contains("rendered"),
        "callback output is not an error: {rendered}"
    );
}

#[test]
fn host_log_message_colors_known_status_prefixes() {
    let rendered = render_host_log_message(
        "[ok] passed\n[check] running\n[gateway] route installed\n[bootstrap] starting dev\n[next] inspect\n",
        true,
    );

    assert!(
        rendered.contains("\u{1b}["),
        "expected ansi styles in: {rendered:?}"
    );
    assert!(rendered.contains("[ok]"));
    assert!(rendered.contains(" passed"));
    assert!(rendered.contains("[check]"));
    assert!(rendered.contains(" running"));
    assert!(rendered.contains("[gateway]"));
    assert!(rendered.contains(" route installed"));
    assert!(rendered.contains("[bootstrap]"));
    assert!(rendered.contains(" starting dev"));
    assert!(rendered.contains("[next]"));
    assert!(rendered.contains(" inspect"));
}

#[test]
fn host_log_message_leaves_plain_text_unchanged_without_color() {
    let rendered = render_host_log_message("plain\n[warn] careful\n", false);
    assert_eq!(rendered, "plain\n[warn] careful\n");
}

/// Whether a script, given its repo-relative path and text, breaks a rule.
type Violates = Box<dyn Fn(&str, &str) -> bool>;

/// One rule over the first-party script inventory. `violates` gets the
/// repo-relative path and the script text.
struct ScriptRule {
    label: &'static str,
    message: &'static str,
    violates: Violates,
}

#[test]
fn first_party_rhai_scripts_follow_the_script_rules() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("repo root")
        .to_path_buf();
    let module_call = regex::Regex::new(
        r"\b(?:time|path|fs|process|http|json|toml|str|regex|random|search|config|task|container|scan|docs|deploy|system|demo|changelog|cache|gateway|bundle|service|catalog|doctor|contracts|unlock|test|effigy)\.[A-Za-z_][A-Za-z0-9_]*\s*\(",
    )
    .expect("module regex");
    let rules = [
        ScriptRule {
            label: "no recursive effigy",
            message: "first-party Rhai scripts must use typed host helpers instead of recursive Effigy escape hatches",
            violates: Box::new(|_, contents| {
                [
                    "process::run(\"effigy\"",
                    "process::run(`effigy`",
                    "process::stream(\"effigy\"",
                    "process::stream(`effigy`",
                    "process::tee(\"effigy\"",
                    "process::tee(`effigy`",
                    "effigy::run(",
                    "effigy::run_json(",
                ]
                .iter()
                .any(|needle| contents.contains(needle))
            }),
        },
        ScriptRule {
            label: "process calls allowlisted",
            message: "first-party Rhai process helper usage must be explicitly allowlisted or replaced with typed host helpers",
            violates: Box::new(|relative, contents| {
                ["process::run(", "process::stream(", "process::tee("]
                    .iter()
                    .any(|needle| contents.contains(needle))
                    && !allowed_first_party_process_script(relative, contents)
            }),
        },
        ScriptRule {
            label: "container commands use exec::run",
            message: "first-party Rhai scripts must use exec::run(..., #{ run_in: \"container\", ... }) for container commands",
            violates: Box::new(|_, contents| contents.contains("container::exec(")),
        },
        ScriptRule {
            label: "no module dot calls",
            message: "first-party Rhai scripts must use `module::func(...)` syntax, not `module.func(...)`",
            violates: Box::new(move |_, contents| {
                module_call.is_match(&strip_rhai_string_literals(contents))
            }),
        },
    ];

    let scripts = collect_rhai_scripts(&repo_root);
    assert!(
        !scripts.is_empty(),
        "first-party Rhai script inventory is empty"
    );
    let mut violations = vec![Vec::new(); rules.len()];
    for script in scripts {
        let contents = fs::read_to_string(&script).expect("read script");
        let relative = script
            .strip_prefix(&repo_root)
            .unwrap_or(&script)
            .display()
            .to_string();
        for (rule, found) in rules.iter().zip(&mut violations) {
            if (rule.violates)(&relative, &contents) {
                found.push(relative.clone());
            }
        }
    }
    for (rule, found) in rules.iter().zip(&violations) {
        assert!(
            found.is_empty(),
            "{}: {}: {}",
            rule.label,
            rule.message,
            found.join(", ")
        );
    }
}

#[test]
fn execute_rhai_script_rejects_legacy_module_dot_calls() {
    let root = temp_root("legacy-dot-calls");
    let context = ScriptContext {
        cwd: root.clone(),
        repo_root: root,
        task_name: "demo".to_owned(),
        stop_requested: install_stop_requested_flag().expect("stop flag"),
    };

    let error = execute_rhai_script(
        &context,
        r#"process.run("sh", ["-lc", "printf nope"]);"#,
        &[],
        &callbacks(),
    )
    .expect_err("legacy module dot syntax should fail");

    assert!(
        error.to_string().contains("Variable not found: process"),
        "got: {error}"
    );
}

#[test]
fn first_party_script_inventory_excludes_generated_fixture_directories() {
    for indexed in [false, true] {
        let root = temp_root("script-policy-inventory");
        let source = root.join("scripts/source.rhai");
        for relative in [
            "scripts/source.rhai",
            "nested/target/generated.rhai",
            "nested/.effigy/local.rhai",
        ] {
            let path = root.join(relative);
            fs::create_dir_all(path.parent().expect("script parent")).expect("script directory");
            fs::write(&path, "container::exec(\"fixture\", [\"true\"]);").expect("script contents");
        }
        if indexed {
            for args in [vec!["init", "--quiet"], vec!["add", "scripts/source.rhai"]] {
                let output = std::process::Command::new("git")
                    .arg("-C")
                    .arg(&root)
                    .args(args)
                    .output()
                    .expect("private fixture Git command");
                assert!(output.status.success(), "{output:?}");
            }
            fs::write(root.join("scripts/untracked.rhai"), "fixture input")
                .expect("untracked script");
        }
        assert_eq!(
            collect_rhai_scripts(&root),
            vec![source],
            "indexed={indexed}"
        );
        fs::remove_dir_all(root).expect("remove private script inventory fixture");
    }
}
