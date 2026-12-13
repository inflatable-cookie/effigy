//! Inside a workspace container the host `.effigy/state` root is
//! root-masked by design (contract 052 §7.1), so the non-root workspace
//! user cannot read it. Read-only `container hosts` runs there (Vite
//! configs, worktree tooling) and must still report the exact manifest
//! host map, for the default container and for a sibling alike, while
//! state-requiring surfaces such as `container render` keep failing
//! closed on the unreadable state root.
use effigy_test_support::process::FixtureCommandExt;
use effigy_test_support::Fixture as DirectoryFixture;
use serde_json::Value;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::process::{Command, Output};

const MANIFEST: &str = r#"
[containers]
default = "web"

[containers.web]
project_name = "app-dev"
primary_service = "app"

[containers.web.dns]
base_domain = "acme.test"
routes = [{ domain = "app.acme.test", tls = true, service = "app" }]

[containers.web.services.app]
catalog = "workspace-rust-bun"

[containers.web.services.postgres]
catalog = "postgres"

[containers.hybrid]
project_name = "app-hybrid"
primary_service = "api"

[containers.hybrid.dns]
base_domain = "acme.test"
routes = [{ domain = "api.acme.test", tls = false, service = "api" }]

[containers.hybrid.services.api]
catalog = "workspace-rust-bun"
"#;

struct Fixture {
    owner: DirectoryFixture,
    repo: PathBuf,
    state: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let owner = DirectoryFixture::workspace("effigy-guest-hosts-").unwrap();
        let root = owner.path().canonicalize().unwrap();
        let repo = root.join("checkout");
        fs::create_dir_all(repo.join(".git")).unwrap();
        // A recorded checkout identity is what makes the recorded-backend
        // read reach the state root; without it the masked-state failure
        // this guards never triggers.
        fs::write(
            repo.join(".git/effigy-checkout-id"),
            "0123456789abcdef0123456789abcdef",
        )
        .unwrap();
        fs::write(repo.join("effigy.toml"), MANIFEST).unwrap();
        let state = repo.join(".effigy/state");
        fs::create_dir_all(&state).unwrap();
        for directory in [root.join("home")] {
            fs::create_dir_all(directory).unwrap();
        }
        Self { owner, repo, state }
    }

    fn masked_state_is_simulable(&self) -> bool {
        // Root bypasses permission bits, so a masked state root cannot be
        // simulated; there is nothing to prove under root.
        fs::metadata(&self.owner.path()).unwrap().uid() != 0
    }

    fn mask_state(&self) {
        fs::set_permissions(&self.state, fs::Permissions::from_mode(0o000)).unwrap();
    }

    fn restore_state(&self) {
        fs::set_permissions(&self.state, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn run(&self, args: &[&str]) -> Output {
        let root = self.owner.path().canonicalize().unwrap();
        Command::new(env!("CARGO_BIN_EXE_effigy"))
            .args(args)
            .current_dir(&self.repo)
            .env("HOME", root.join("home"))
            .env("EFFIGY_TEST_CONTAINERS_HOME", root.join("home/.effigy"))
            .env("EFFIGY_COMPOSE_BACKEND", "docker")
            .output_owned()
            .unwrap()
    }

    fn hosts(&self, name: &str) -> Value {
        let output = self.run(&["container", name, "hosts", "--json"]);
        assert!(
            output.status.success(),
            "container {name} hosts: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        value.get("result").cloned().unwrap_or(value)
    }
}

#[test]
fn guest_hosts_inspection_succeeds_with_masked_state_and_render_still_fails_closed() {
    let f = Fixture::new();
    if !f.masked_state_is_simulable() {
        return;
    }

    let baseline_web = f.hosts("web");
    let baseline_hybrid = f.hosts("hybrid");
    assert_eq!(baseline_web["schema"], "effigy.container.hosts.v1");
    assert_eq!(baseline_web["routes"][0]["effective"], "app.acme.test");
    assert_eq!(baseline_web["routes"][1]["effective"], "postgres.acme.test");

    f.mask_state();
    let masked_web = f.run(&["container", "web", "hosts", "--json"]);
    let masked_hybrid = f.run(&["container", "hybrid", "hosts", "--json"]);
    let masked_render = f.run(&["container", "web", "render", "--json"]);
    f.restore_state();

    for (label, output) in [("web", &masked_web), ("hybrid", &masked_hybrid)] {
        assert!(
            output.status.success(),
            "masked-state container {label} hosts: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let masked_web: Value = serde_json::from_slice(&masked_web.stdout).unwrap();
    let masked_web = masked_web.get("result").cloned().unwrap_or(masked_web);
    assert_eq!(
        masked_web, baseline_web,
        "masked-state hosts must be byte-identical in result to the host run"
    );
    let masked_hybrid: Value = serde_json::from_slice(&masked_hybrid.stdout).unwrap();
    let masked_hybrid = masked_hybrid
        .get("result")
        .cloned()
        .unwrap_or(masked_hybrid);
    assert_eq!(
        masked_hybrid, baseline_hybrid,
        "sibling container hosts must stay exact under the mask"
    );

    assert!(
        !masked_render.status.success(),
        "render is a state-requiring surface and must fail closed: {:?}",
        String::from_utf8_lossy(&masked_render.stdout)
    );
    // The JSON envelope carries the refusal on stdout, not stderr.
    let mut refusal = String::from_utf8_lossy(&masked_render.stdout).into_owned();
    refusal.push_str(&String::from_utf8_lossy(&masked_render.stderr));
    assert!(
        refusal.contains("may not read the state"),
        "render names the unreadable state: {refusal}"
    );
}

#[test]
fn guest_hosts_keep_ephemeral_scope_token_and_kind_with_masked_state() {
    let f = Fixture::new();
    if !f.masked_state_is_simulable() {
        return;
    }
    // Mark the clone ephemeral and record its scope token beside Git
    // metadata, the way a Nucleus task workspace presents inside a guest.
    // The token and kind come from `.git`, never from the masked state root.
    fs::write(
        f.repo.join(".git/config"),
        "[effigy]\n\truntimeScope = ephemeral\n",
    )
    .unwrap();
    let token = "abcdef0123456789abcdef0123456789";
    fs::write(f.repo.join(".git/effigy-runtime-scope"), token).unwrap();

    f.mask_state();
    let masked = f.run(&["container", "web", "hosts", "--json"]);
    f.restore_state();

    assert!(
        masked.status.success(),
        "ephemeral-clone hosts under the mask: {}",
        String::from_utf8_lossy(&masked.stderr)
    );
    let value: Value = serde_json::from_slice(&masked.stdout).unwrap();
    let result = value.get("result").cloned().unwrap_or(value);
    assert_eq!(result["scope"]["kind"], "ephemeral-clone", "{result}");
    assert_eq!(result["scope"]["token"], token, "{result}");
    assert_eq!(result["scope"]["host_key"], "abcdef01", "{result}");
    assert_eq!(result["routes"][0]["declared"], "app.acme.test", "{result}");
    assert_eq!(
        result["routes"][0]["effective"], "app.acme-wabcdef01.test",
        "{result}"
    );
}
