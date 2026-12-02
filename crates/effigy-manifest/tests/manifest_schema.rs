//! The published schema remains strict where the runtime accepts future task fields.

use std::path::Path;

use effigy_json_schema::CompiledSchema;
use effigy_manifest::TaskManifest;

fn published() -> CompiledSchema {
    let schema = effigy_json_schema::project_manifest_schema().expect("published schema");
    CompiledSchema::compile(&schema).expect("published schema compiles")
}

fn document(text: &str) -> toml::Value {
    toml::from_str(text).unwrap_or_else(|error| panic!("fixture is not TOML: {error}\n{text}"))
}

fn schema_errors(schema: &CompiledSchema, document: &toml::Value) -> Vec<String> {
    schema.validate(&serde_json::to_value(document).expect("TOML converts to JSON"))
}

/// What the loader decodes: `[manifest]` is consumed by composition first.
fn loader_result(document: &toml::Value) -> Result<TaskManifest, toml::de::Error> {
    let mut document = document.clone();
    if let Some(table) = document.as_table_mut() {
        table.remove("manifest");
    }
    document.try_into()
}

/// Every shorthand, alias and hand-written deserializer in one document.
const EVERY_SHAPE: &str = r#"
shell = { run = "exec zsh" }

[manifest]
include = ["one.toml", { path = "two.toml" }]
extend = ["three.toml"]
minimum_effigy_version = "0.15.0"

[catalog]
alias = "app"
members = { web = "apps/web" }
graph = { segmented = true }

[catalog.sources.shared]
type = "git"
url = "git@example.invalid:acme/shared.git"
rev = "0123456789abcdef0123456789abcdef01234567"
update = "manual"

[catalog.sources.local]
type = "path"
dir = "../local"

[bundle]
base = { type = "oci", url = "ghcr.io/acme/bundle:v1" }
update = "auto"
php_version = "8.4"

[defer]
run = "composer {request}"
run_in = "host"
builtins = ["test"]

[env]
APP = "demo"
uat = [{ APP = "uat" }]

[data.targets.main]
service = "db"
database = "app"

[deploy.uat]
anything = [1, 2]

[test]
max_parallel = 2
cargo_env_match = "shell-aware"
exclude_catalogs = ["legacy"]
runners = { vitest = "bun x vitest", nextest = { command = "cargo nextest run" } }

[test.suites]
unit = "cargo test"

[test.suites.web]
run = { task = "web:test" }
default = false
env = "uat"
env_file = [".env"]
setup = ["true", { run = "true" }]
teardown_policy = "always"

[package_manager]
js = "pnpm"

[scan.god_files]
warn = 500
format = "markdown"

[scan.duplicate_blocks]
warn = 10

[scan.dead_code]
warn = 1

[env_schema]
enabled = true
schema = ".env.schema"
exec_timeout = 5

[secrets]
backend = "effigy-vault"

[secrets.vault]
path = ".effigy/vault"
generate = { rhai = "scripts/generate.rhai", run_in = "host" }

[secrets.keys.API]
required = true
targets = ["tasks", "containers"]

[docs_policy]
graph = { roots = ["README.md"] }

[docs_policy.indexes.topic]
file = "docs/README.md"
dir = "docs"

[docs_policy.next_actions.vision]
index = "docs/README.md"
heading = "Next"
allowlist_file = "docs/allow.txt"

[docs_policy.sources]
share = true
front_doors = ["README.md"]
skill_roots = [".agents/skills"]

[task_defaults]
run_in = "either"

[bootstrap]
setup = ["prepare"]
start = "dev"
submodules = true

[sources.book]
git = "git@example.invalid:acme/book.git"
rev_file = "book.rev"
path = "../book"

[isolation]
paths = ["node_modules"]

[containers]
default = "web"

[containers.web]
driver = "colima"
startup = "detached"
primary_service = "app"
aliases = { php = "app", art = { service = "app", command = "php artisan" } }

[containers.web.services.app]
catalog = "php-fpm"
extensions = ["redis"]

[containers.web.dns]
domains = ["app.test"]
domain_defaults = { tls = true, service = "app" }
routes = [{ domain = "api.test", port = 8080 }]

[containers.web.lifecycle]
on_task_exit = "leave-running"
shutdown = "graceful"

[containers.web.health]
check = "true"

[containers.web.secrets]
delivery = "runtime-files"

[containers.web.host]
ports = ["80:80"]
mounts = ["src:/src", { host = "~/x", container = "/x", external = true }]
fs_events = { mode = "on", debounce_ms = 50 }

[containers.web.data]
media = ["storage"]

[containers.other.host]
fs_events = "off"

[[containers.web.host_processes]]
name = "tunnel"
run = "autossh"
restart = "on-failure"
listener = { bind = "127.0.0.1:0", readiness = { path = "/" }, route = { domain = "t.test" } }

[systems]
default = "dev"

[systems.dev]
default_workspace = "app"
container = "web"
mounts = ["shared:/shared:ro", { member = "web", target = "/web" }]
isolation = [{ repo = "../shared" }]

[systems.dev.workspaces.app]
container = { image = "alpine", user = "root" }
mounts = [{ source = "../x", target = "/x", options = ["ro"], catalog = true }]

[release]
version_file = "Cargo.toml"
pre_1_0 = true
approve = ["publish"]
gates = { fmt = "cargo fmt", qa = { task = "qa", stage = "pre" } }
identities = { core = { kind = "semver", tag_format = "v{version}" } }
artifacts = { site = { task = "build", path = "dist" } }
targets = { tags = { kind = "tag" } }

[contracts]
schema_index = "index.json"

[tasks]
string = "true"
sequence = ["true", { task = "string", timeout_ms = 5 }]
compact = { task = "string", visibility = "internal", group = "G", durable = true }
rhai = { rhai = "x.rhai", run_in = "host", description = "Rhai" }
step = { run = "true", timeout_ms = 5, id = "a", visibility = "public", group = "G", description = "Step", durable = true }

[tasks.dev]
mode = "tui"
description = "Dev"
env = { A = "b" }
env_file = ".env"
secrets = "required"
admission = "heavy"
cache = { enabled = true, inputs = ["src"] }
concurrent = [{ name = "api", run = "a", run_in = "host", setup = ["true"], after = ["environment"] }]
profiles = { admin = { concurrent = [{ task = "string" }] } }

[tasks.single]
run = { task = "string" }

[qa.groups.cli]
lifecycle = "maintained"
purpose = "CLI"
scope_policy = "required"
coverage_gaps = [{ input = "path:docs/**", reason = "docs" }]
proof_limits = ["CLI only"]

[[qa.groups.cli.members]]
id = "unit"
kind = "test"
task = "string"
targets = ["path:src/**"]
covers = "targets"
limits = ["unit"]
"#;

#[test]
fn every_manifest_shape_loads_and_validates() {
    let document = document(EVERY_SHAPE);
    loader_result(&document).expect("the loader accepts the fixture");
    let errors = schema_errors(&published(), &document);
    assert!(errors.is_empty(), "schema refused: {errors:#?}");
}

#[test]
fn the_schema_refuses_what_the_loader_refuses() {
    let schema = published();
    for text in [
        "not_a_table = 1",
        "[catalog]\nunknown = 1",
        "[tasks]\na = [{ run = \"true\", visibility = \"public\" }]",
        "[tasks]\na = { run = \"true\", visibility = \"private\" }",
        "[drafts.a]\nrun = \"true\"",
        "[state.a]\nschema = \"x\"",
        "[contracts]\nschema-index = \"x\"",
        "[sources.a]\ngit = \"g\"\npath = \"p\"\nrev-file = \"f\"",
        "[bootstrap]\nchildren = []",
        "[bootstrap]\nsubmodules = \"recursive\"",
        "[bundle]\nname = \"legacy\"",
        "[bundle]\nbase_path = \"legacy\"",
        "[bundle]\nbase = \"legacy\"",
        "[catalog.sources.a]\ntype = \"path\"\ndir = \"d\"\nurl = \"u\"",
        "[secrets.vault]\nidentity = \"x\"",
        "[release]\nsync-catalog-pack-support-policy = true",
        "[package_manager]\njs = \"yarn\"",
        "[package_manager]\njs_ts = \"bun\"",
        "[package_manager]\ntypescript = \"pnpm\"",
        "[scan.god_files]\nthreshold = 500",
        "[scan.duplicate_blocks]\nthreshold = 20",
        "[docs_policy.next-actions.a]\nindex = \"docs/README.md\"\nheading = \"Next\"\nallowlist_file = \"docs/allow.txt\"",
        "[docs_policy.sources]\nfront-doors = [\"README.md\"]",
        "[docs_policy.sources]\nskill-roots = [\".agents/skills\"]",
        "[docs_policy.next_actions.a]\nindex = \"docs/README.md\"\nheading = \"Next\"\nallowlist-file = \"docs/allow.txt\"",
        "[containers.web]\nunknown = 1",
        "[systems.dev]\nmounts = [{ source = \"x\", unknown = 1 }]",
        "[test.suites.a]\ndefault = true",
        "[qa.groups.a]\nlifecycle = \"maintained\"",
    ] {
        let document = document(text);
        assert!(
            loader_result(&document).is_err(),
            "loader accepted:\n{text}"
        );
        assert!(
            !schema_errors(&schema, &document).is_empty(),
            "schema accepted:\n{text}"
        );
    }
}

#[test]
fn unknown_task_fields_load_but_remain_schema_errors() {
    let schema = published();
    for text in [
        "[task_defaults]\nunknown = 1",
        "[tasks.a]\nrun = 'true'\nunknown = 1",
        "[tasks]\na = { task = 'b', unknown = 1 }",
        "[test.suites.a]\nrun = 'true'\nunknown = 1",
    ] {
        let document = document(text);
        loader_result(&document).expect("runtime accepts unknown field");
        assert!(
            !schema_errors(&schema, &document).is_empty(),
            "schema accepted: {text}"
        );
    }
}

#[test]
fn deprecated_release_kebab_aliases_still_load_and_validate() {
    let schema = published();
    let doc = document(
        r#"
[release]
version-file = "Cargo.toml"
version-path = "workspace.package.version"
pre-1-0 = true
initial-tag-current-version = true
sync-files = ["Cargo.lock"]
tag-format = "v{version}"

[release.identities.core]
version-file = "packages/core/package.json"
version-path = "version"
tag-format = "core-v{version}"
"#,
    );
    loader_result(&doc).expect("the loader accepts deprecated release kebab aliases");
    let errors = schema_errors(&schema, &doc);
    assert!(errors.is_empty(), "schema refused: {errors:#?}");
}

/// This repository's own manifests are the largest real documents to hand.
#[test]
fn repository_manifests_validate() {
    let schema = published();
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for path in [
        "effigy.toml",
        "config/tasks.toml",
        "config/containers.toml",
        "config/scan.toml",
        "config/release.toml",
        "crates/effigy-catalog/starters/minimal/effigy.toml",
        "examples/render-provider-smoke/effigy.toml",
        "docs/knowledge/contracts/fixtures/container-runtime/effigy.toml",
    ] {
        let text = std::fs::read_to_string(workspace.join(path))
            .unwrap_or_else(|error| panic!("read {path}: {error}"));
        let document = document(&text);
        loader_result(&document).unwrap_or_else(|error| panic!("load {path}: {error}"));
        let errors = schema_errors(&schema, &document);
        assert!(errors.is_empty(), "{path}: {errors:#?}");
    }
}
