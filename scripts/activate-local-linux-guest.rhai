let install_dir = path::join(repo_root, ".local-install/bin");
let activated = "";
for triple in ["aarch64-unknown-linux-gnu", "x86_64-unknown-linux-gnu", "aarch64-unknown-linux-musl", "x86_64-unknown-linux-musl"] {
    let guest = path::join(install_dir, "guest/" + triple + "/effigy");
    let ready = true;
    for suffix in [".new", ".active-version.new", ".receipt.new"] {
        let staged = guest + suffix;
        if !fs::exists(staged) || fs::is_symlink(staged) || !fs::is_file(staged) { ready = false; }
    }
    if ready {
        fs::move_path(guest + ".new", guest);
        fs::move_path(guest + ".active-version.new", guest + ".active-version");
        fs::move_path(guest + ".receipt.new", guest + ".receipt");
        if activated != "" { activated += ", "; }
        activated += triple;
    }
}
log("[ok] activated Linux guests: " + activated);
