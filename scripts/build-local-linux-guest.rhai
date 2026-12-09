// Build and stage guest artifacts without replacing the active install.
fn run_check(label, program, process_args) {
    let result = process::run(program, process_args);
    if result["success"] {
        return;
    }

    let status = result["status"].to_string();
    let stdout = result["stdout"].to_string();
    let stderr = result["stderr"].to_string();
    throw "[error] " + label + " failed with status " + status
        + "\nstdout:\n" + stdout + "\nstderr:\n" + stderr;
}

fn run_check_stream(label, program, process_args) {
    let result = process::stream(program, process_args);
    if result["success"] {
        return;
    }

    let status = result["status"].to_string();
    throw "[error] " + label + " failed with status " + status;
}

fn run_check_stream(label, program, process_args, options) {
    let result = process::stream(program, process_args, options);
    if result["success"] {
        return;
    }

    let status = result["status"].to_string();
    throw "[error] " + label + " failed with status " + status;
}

fn capture_process(program, process_args) {
    let result = process::run(program, process_args);
    if !result["success"] {
        return ();
    }

    trim_line_endings(result["stdout"].to_string())
}

fn trim_line_endings(text) {
    str::replace(str::replace(text, "\r", ""), "\n", "")
}

fn workspace_package_version() {
    let cargo_toml = path::join(repo_root, "Cargo.toml");
    let in_workspace_package = false;
    for line in fs::read_lines(cargo_toml) {
        if line == "[workspace.package]" {
            in_workspace_package = true;
            continue;
        }
        if str::starts_with(line, "[") {
            in_workspace_package = false;
        }
        if in_workspace_package && str::starts_with(line, "version = \"") {
            return str::replace(
                str::replace(line, "version = \"", ""),
                "\"",
                "",
            );
        }
    }

    throw "[error] failed to resolve workspace.package.version from " + cargo_toml;
}

fn local_active_version() {
    let base = workspace_package_version();
    let hash = capture_process("git", ["rev-parse", "--short=7", "HEAD"]);
    if hash == () || hash == "" {
        return "v" + base + "+local.unknown";
    }

    let dirty = capture_process("git", ["status", "--short", "--untracked-files=normal"]);
    if dirty != () && str::trim(dirty) != "" {
        return "v" + base + "+local." + hash + ".dirty";
    }

    "v" + base + "+local." + hash
}

fn require_regular_file(path, label) {
    if fs::is_symlink(path) {
        throw "[error] refusing symlink " + label + ": " + path;
    }
    if !fs::exists(path) || !fs::is_file(path) {
        throw "[error] missing " + label + ": " + path;
    }
}

fn require_unsupported_artifact_free(path) {
    if fs::is_symlink(path) {
        throw "[error] refusing symlinked build artifact: " + path;
    }
    if fs::exists(path) && !fs::is_file(path) {
        throw "[error] refusing unsupported build artifact path: " + path;
    }
}

// A stale artifact from an earlier build must never stand in for the build this
// activation claims to install, so remove it first and require the build to
// produce its own output at the exact uplifted release path.
fn clear_stale_release_artifact(path) {
    require_unsupported_artifact_free(path);
    if fs::is_file(path) {
        fs::remove(path);
    }
}

fn require_replaceable_active_binary(path) {
    if !fs::exists(path) && !fs::is_symlink(path) {
        return;
    }
    if fs::is_symlink(path) || !fs::is_file(path) {
        throw "[error] refusing to replace non-regular active effigy binary: " + path
            + "\n[error] move it aside yourself if you want install:local to manage it";
    }
}

fn verify_staged_copy(source, staged, label) {
    let source_digest = fs::sha256(source);
    let staged_digest = fs::sha256(staged);
    if source_digest != staged_digest {
        try {
            fs::remove(staged);
        } catch (error) {
            log_warn("[warn] could not remove the refused staged copy: " + staged);
        }
        throw "[error] " + label + " is not a byte-identical copy of the release binary"
            + "\nsource sha256: " + source_digest
            + "\nstaged sha256: " + staged_digest;
    }
}


// Never activate leftovers from a failed earlier install.
for triple in ["aarch64-unknown-linux-gnu", "x86_64-unknown-linux-gnu", "aarch64-unknown-linux-musl", "x86_64-unknown-linux-musl"] {
    let guest = path::join(repo_root, ".local-install/bin/guest/" + triple + "/effigy");
    for suffix in [".new", ".active-version.new", ".receipt.new"] {
        let staged = guest + suffix;
        require_unsupported_artifact_free(staged);
        if fs::exists(staged) { fs::remove(staged); }
    }
}
let requested = str::trim(env("EFFIGY_INSTALL_LINUX_TARGETS"));
if requested.to_lower() == "off" || requested.to_lower() == "none" {
    log("[note] skipped Linux guest binary (EFFIGY_INSTALL_LINUX_TARGETS=" + requested + ")");
} else {
    let supported = ["aarch64-unknown-linux-gnu", "x86_64-unknown-linux-gnu", "aarch64-unknown-linux-musl", "x86_64-unknown-linux-musl"];
    let targets = [];
    if requested == "" {
        let arch = capture_process("uname", ["-m"]);
        if arch == "arm64" || arch == "aarch64" { targets.push(supported[0]); }
        else if arch == "x86_64" || arch == "amd64" { targets.push(supported[1]); }
        else { throw "[error] unsupported host architecture: " + arch; }
    } else {
        for item in requested.split(",") {
            let triple = str::trim(item);
            if !supported.contains(triple) { throw "[error] unsupported Linux guest target: " + triple; }
            if !targets.contains(triple) { targets.push(triple); }
        }
    }
    let version = local_active_version();
    for triple in targets {
        let source = path::join(repo_root, "target/" + triple + "/release/effigy");
        clear_stale_release_artifact(source);
        let build_args = ["scripts/oxide-selector.sh", "build", "--release", "--bin", "effigy", "--target", triple];
        let gnu = str::ends_with(triple, "-gnu");
        let escape = env("EFFIGY_OXIDE_ESCAPE") == "cargo";
        if gnu && !escape { build_args.push("--glibc"); build_args.push("2.35"); }
        let built = false;
        if gnu && !escape && env("EFFIGY_OXIDE_REMOTE_CROSS") != "0" {
            let remote = build_args;
            remote.insert(2, "--admission-budget");
            remote.insert(3, "60s");
            remote.push("--platform");
            let arch = if str::starts_with(triple, "aarch64-") { "aarch64" } else { "x86_64" };
            remote.push("linux+label=cross-" + arch + "-gnu");
            let result = process::stream("sh", remote);
            built = result["success"];
            if !built {
                log("[note] remote Linux guest build failed; trying local Oxide cross-build");
                clear_stale_release_artifact(source);
            }
        }
        if !built { run_check_stream("build Linux guest " + triple, "sh", build_args); }
        require_regular_file(source, "built Linux guest binary");
        let dir = path::join(repo_root, ".local-install/bin/guest/" + triple);
        fs::create_dir(dir);
        let target = path::join(dir, "effigy");
        let staged = target + ".new";
        require_replaceable_active_binary(target);
        run_check("stage Linux guest binary", "cp", [source, staged]);
        verify_staged_copy(source, staged, "staged Linux guest binary");
        run_check("mark staged Linux guest binary executable", "chmod", ["0755", staged]);
        fs::write_file(target + ".active-version.new", version + "\n");
        let completed = capture_process("date", ["-u", "+%Y-%m-%dT%H:%M:%SZ"]);
        fs::write_file(target + ".receipt.new", "binary=" + target + "\nrelease_triple=" + triple + "\nsha256=" + fs::sha256(staged) + "\nbuild_kind=install-local-guest\ncompleted_at=" + completed + "\n");
        log("[ok] built and staged Linux guest " + triple + " (" + version + ")");
    }
}
