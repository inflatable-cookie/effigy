// Private positive/negative proof for the runtime/container drift guard.
// Disposable fixture trees only. No live runtime, no production scan.

fn collect_matches(root, pattern, options) {
    if root == () || str::trim(root) == "" {
        return [];
    }

    let result = search::files(root, pattern, options);
    if result["count"] == 0 {
        return [];
    }

    result["matches"]
}

fn normalize_path(entry_path, scan_root) {
    let rendered = entry_path.to_string();
    let prefix = scan_root + "/";
    if str::starts_with(rendered, prefix) {
        return str::replace(rendered, prefix, "");
    }

    rendered
}

fn unexpected_matches(scan_root, roots, pattern, options, allowed_path_regex) {
    let unexpected = [];
    for root in roots {
        let matches = collect_matches(root, pattern, options);
        for entry in matches {
            if !regex::is_match(allowed_path_regex, normalize_path(entry["path"], scan_root)) {
                unexpected.push(
                    normalize_path(entry["path"], scan_root)
                        + ":"
                        + entry["line"].to_string()
                        + ":"
                        + entry["text"].to_string()
                );
            }
        }
    }
    unexpected
}

fn require_contains(source, needle, label) {
    if !str::contains(source, needle) {
        throw "drift-guard controls: production script lost " + label + ": " + needle;
    }
}

fn require_absent(source, needle, label) {
    if str::contains(source, needle) {
        throw "drift-guard controls: production script regained prohibited " + label + ": " + needle;
    }
}

fn path_hit(unexpected, path_prefix) {
    for line in unexpected {
        if str::starts_with(line, path_prefix) {
            return true;
        }
    }
    false
}

fn expect_allowed(label, unexpected, path_prefix) {
    if path_hit(unexpected, path_prefix) {
        throw "drift-guard controls: authorized boundary failed (" + label + " at " + path_prefix + ")";
    }
    log("[ok] authorized " + label + " at " + path_prefix);
}

fn expect_rejected(label, unexpected, path_prefix) {
    if !path_hit(unexpected, path_prefix) {
        throw "drift-guard controls: prohibited " + label + " was not rejected at " + path_prefix;
    }
    log("[ok] rejected " + label + " at " + path_prefix);
}

let guard_source = fs::read_file(path::join(repo_root, "scripts/check-runtime-container-drift.rhai"));

require_contains(guard_source, `command_context/cwd|exec_command/tests`, "cwd allowlist");
require_contains(
    guard_source,
    `src/runner/workspace_command/permissions_gnu_accept\.rs`,
    "gnu-accept raw-CLI allowlist",
);
require_contains(guard_source, "010-package-map.md", "guard diagnostic owner");
require_absent(guard_source, "052-drift-guards-and-architecture-proof-matrix-strict-lane.md", "obsolete diagnostic");
require_absent(guard_source, "qa_group_command/execute", "qa-group cwd whole-file waiver");
require_absent(
    guard_source,
    "src/runner/workspace_command/permissions.rs$",
    "permission-prep whole-file waiver",
);

let cwd_pattern = `std::env::current_dir\(`;
let backend_pattern = `select_backend\(|resolve_compose_backend|ComposeBackend`;
let raw_pattern = `Command::new\("(docker|colima|nerdctl)"`;
let compose_pattern = `compose_(project_)?args\(`;
let glob = #{ glob: "*.rs" };

let cwd_allow = `^src/runner/(command_context/cwd|exec_command/tests)\.rs$`;
let backend_allow = `^(crates/effigy-runtime/src/read\.rs|src/runner/doctor_ports\.rs|src/runner/exec_command/transport/argv\.rs|src/runner/container_command/lifecycle/prepare\.rs|src/runner/container_command/gateway_registration/mod\.rs)$`;
let raw_allow = `^(src/runner/doctor_ports\.rs|src/runner/workspace_command/permissions_gnu_accept\.rs|src/runner/container_command/gateway_registration/mod\.rs)$`;
let compose_allow = `^(src/runner/container_command/(handover|lifecycle/barge_tests)\.rs|src/runner/managed_shell\.rs|src/runner/exec_command/transport\.rs|src/runner/exec_command/transport/colima\.rs|src/runner/deferral/run\.rs|src/runner/execute/pipeline/managed\.rs|src/runner/container_command/support/shared_compose\.rs|src/runner/container_command/support/shared_services\.rs|src/runner/workspace_command/provisioning/guest_io\.rs)$`;

require_contains(guard_source, cwd_allow, "cwd allowlist regex");
require_contains(guard_source, backend_allow, "backend allowlist regex");
require_contains(guard_source, raw_allow, "raw-CLI allowlist regex");
require_contains(guard_source, compose_allow, "compose_args allowlist regex");

let fixture = fs::make_temp_dir("effigy-runtime-container-drift-controls");
let runner = path::join(fixture, "src/runner");
let runtime = path::join(fixture, "crates/effigy-runtime/src");
fs::write_file(
    path::join(runtime, "read.rs"),
    "fn status() { let _ = select_backend(root, policy); }\n",
);

fs::write_file(
    path::join(runner, "exec_command/tests.rs"),
    "fn fixture() { let _ = std::env::current_dir(); }\n",
);
fs::write_file(
    path::join(runner, "command_context/cwd.rs"),
    "fn adapter() { let _ = std::env::current_dir(); }\n",
);
fs::write_file(
    path::join(runner, "qa_group_command/execute.rs"),
    "fn production() { let _ = std::env::current_dir(); }\n",
);
fs::write_file(
    path::join(runner, "doctor_ports.rs"),
    "fn adapter() {\n    let _ = ComposeBackend::Docker;\n    let _ = std::process::Command::new(\"colima\");\n    let _ = compose_args(policy, [\"ps\"]);\n}\n",
);
fs::write_file(
    path::join(runner, "exec_command/transport.rs"),
    "fn adapter() { let _ = resolve_compose_backend_for_repo(root, policy); let _ = compose_args(policy, [\"exec\"]); }\n",
);
fs::write_file(
    path::join(runner, "container_runtime_prep/prep.rs"),
    "fn adapter() { let _ = resolve_compose_backend_for_repo(root, policy); let _ = compose_args(policy, [\"up\"]); }\n",
);
fs::write_file(
    path::join(runner, "container_command/lifecycle/prepare.rs"),
    "fn adapter() { let _ = select_backend(root, policy); }\n",
);
fs::write_file(
    path::join(runner, "exec_command/transport/argv.rs"),
    "fn adapter() { let _ = resolve_compose_backend_for_repo(root, policy); }\n",
);
fs::write_file(
    path::join(runner, "container_command/gateway_registration/mod.rs"),
    "fn adapter() {\n    let _ = resolve_compose_backend_for_repo(root, policy);\n    let _ = std::process::Command::new(\"colima\");\n}\n",
);
fs::write_file(
    path::join(runner, "container_command/lifecycle/up.rs"),
    "fn orchestration() { let _ = select_backend(root, policy); }\n",
);
fs::write_file(
    path::join(runner, "bootstrap_command/mod.rs"),
    "fn adapter() { let _ = std::process::Command::new(\"docker\"); }\n",
);
fs::write_file(
    path::join(runner, "workspace_command/permissions_gnu_accept.rs"),
    "fn fixture() { let _ = std::process::Command::new(\"colima\"); }\n",
);
fs::write_file(
    path::join(runner, "workspace_command/permissions.rs"),
    "fn production_exec() { let _ = compose_args(policy, [\"exec\", \"-T\"]);\n    let _ = std::process::Command::new(\"colima\");\n}\n#[cfg(test)]\nfn fixture() { let _ = std::process::Command::new(\"colima\"); }\n",
);
fs::write_file(
    path::join(runner, "execute/pipeline/standard.rs"),
    "fn production() {\n    match ComposeBackend::Docker { _ => \"docker-compose\" }\n    let _ = compose_args(policy, [\"down\"]);\n}\n",
);
fs::write_file(
    path::join(runner, "container_command/handover.rs"),
    "fn adapter() { let _ = compose_project_args(policy, peer, [\"stop\"]); }\n",
);
fs::write_file(
    path::join(runner, "container_command/lifecycle/barge_tests.rs"),
    "fn peer_fixture() { let _ = compose_project_args(policy, peer, [\"stop\"]); }\n",
);
fs::write_file(
    path::join(runner, "managed_shell.rs"),
    "fn adapter() { let _ = compose_args(policy, [\"up\"]); }\n",
);
fs::write_file(
    path::join(runner, "exec_command/transport/colima.rs"),
    "fn adapter() { let _ = compose_args(policy, [\"ps\"]); }\n",
);
fs::write_file(
    path::join(runner, "container_runtime_prep/mod.rs"),
    "fn adapter() { let _ = compose_project_args(policy, peer, [\"stop\"]); }\n",
);
fs::write_file(
    path::join(runner, "container_command/support.rs"),
    "fn adapter() { let _ = compose_args(policy, [\"up\"]); }\n",
);
fs::write_file(
    path::join(runner, "deferral/run.rs"),
    "fn adapter() { let _ = compose_args(policy, [\"exec\"]); }\n",
);
fs::write_file(
    path::join(runner, "execute/pipeline/managed.rs"),
    "fn adapter() { let _ = compose_args(policy, [\"down\"]); }\n",
);
fs::write_file(
    path::join(runner, "workspace_command/provisioning.rs"),
    "fn adapter() { let _ = compose_args(policy, [\"exec\"]); }\n",
);
fs::write_file(
    path::join(runner, "container_command/support/shared_compose.rs"),
    "fn adapter() { let _ = compose_args(policy, [\"up\"]); }\n",
);
fs::write_file(
    path::join(runner, "container_command/support/shared_services.rs"),
    "fn adapter() { let _ = compose_args(policy, [\"up\"]); }\n",
);
fs::write_file(
    path::join(runner, "workspace_command/provisioning/guest_io.rs"),
    "fn adapter() { let _ = compose_args(policy, [\"exec\"]); }\n",
);

// The repaired runner callers are not newly allowed adapters. Reintroducing
// their original bypasses must still be rejected by the unchanged guard.
fs::write_file(
    path::join(runner, "container_command/shell_prep.rs"),
    "fn bypass() { let _ = resolve_compose_backend_for_repo(root, policy); }\n",
);
fs::write_file(
    path::join(runner, "environment.rs"),
    "fn bypass() { let _ = ComposeBackend::Docker; }\n",
);

let runner_root = path::join(fixture, "src/runner");
let runtime_root = path::join(fixture, "crates/effigy-runtime/src");
let cwd_roots = [runner_root];
let shared_roots = [runner_root, runtime_root];

let cwd_hits = unexpected_matches(fixture, cwd_roots, cwd_pattern, glob, cwd_allow);
expect_allowed("cwd", cwd_hits, "src/runner/exec_command/tests.rs");
expect_allowed("cwd", cwd_hits, "src/runner/command_context/cwd.rs");
expect_rejected("current_dir", cwd_hits, "src/runner/qa_group_command/execute.rs");

let backend_hits = unexpected_matches(fixture, shared_roots, backend_pattern, glob, backend_allow);
expect_allowed("backend", backend_hits, "crates/effigy-runtime/src/read.rs");
expect_allowed("backend", backend_hits, "src/runner/doctor_ports.rs");
expect_rejected("backend", backend_hits, "src/runner/exec_command/transport.rs");
expect_allowed("backend", backend_hits, "src/runner/container_command/lifecycle/prepare.rs");
expect_allowed("backend", backend_hits, "src/runner/exec_command/transport/argv.rs");
expect_allowed("backend", backend_hits, "src/runner/container_command/gateway_registration/mod.rs");
expect_rejected("backend", backend_hits, "src/runner/container_command/lifecycle/up.rs");
expect_rejected("backend", backend_hits, "src/runner/execute/pipeline/standard.rs");
expect_rejected("backend", backend_hits, "src/runner/container_command/shell_prep.rs");
expect_rejected("backend", backend_hits, "src/runner/environment.rs");

let raw_hits = unexpected_matches(fixture, shared_roots, raw_pattern, glob, raw_allow);
expect_allowed("raw runtime", raw_hits, "src/runner/doctor_ports.rs");
expect_allowed("raw runtime", raw_hits, "src/runner/container_command/gateway_registration/mod.rs");
expect_rejected("raw runtime", raw_hits, "src/runner/bootstrap_command/mod.rs");
expect_allowed("raw runtime", raw_hits, "src/runner/workspace_command/permissions_gnu_accept.rs");
expect_rejected("raw runtime", raw_hits, "src/runner/workspace_command/permissions.rs");

let compose_hits = unexpected_matches(fixture, shared_roots, compose_pattern, glob, compose_allow);
expect_allowed("compose_args", compose_hits, "src/runner/container_command/handover.rs");
expect_allowed("compose_args", compose_hits, "src/runner/container_command/lifecycle/barge_tests.rs");
expect_allowed("compose_args", compose_hits, "src/runner/container_command/support/shared_compose.rs");
expect_allowed("compose_args", compose_hits, "src/runner/container_command/support/shared_services.rs");
expect_allowed("compose_args", compose_hits, "src/runner/workspace_command/provisioning/guest_io.rs");
expect_rejected("compose_args", compose_hits, "src/runner/workspace_command/provisioning.rs");
expect_rejected("compose_args", compose_hits, "src/runner/container_command/support.rs");
expect_rejected("compose_args", compose_hits, "src/runner/container_runtime_prep/prep.rs");
expect_rejected("compose_args", compose_hits, "src/runner/container_runtime_prep/mod.rs");
expect_rejected("compose_args", compose_hits, "src/runner/execute/pipeline/standard.rs");
expect_rejected("compose_args", compose_hits, "src/runner/doctor_ports.rs");
expect_rejected("compose_args", compose_hits, "src/runner/workspace_command/permissions.rs");

fs::remove(fixture);
log("[ok] runtime/container drift-guard positive and negative controls");
