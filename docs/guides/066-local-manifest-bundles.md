# Local Manifest Bundles

Local manifest bundles are now the only bundle format Effigy supports.
The old compiled-in shipped bundle catalog is gone.

Use one of these typed source forms:

```toml
[bundle]
base = { type = "path", dir = "bundles/acme" }
```

```toml
[bundle]
base = { type = "git", url = "git@github.com:org/acme-bundle.git", ref = "main" }
```

```toml
[bundle]
base = { type = "oci", url = "ghcr.io/org/acme-bundle:v1" }
```

Legacy forms are removed:

- `base = "workspace-app"`
- `[bundle].name`
- `[bundle].base_path`

## Directory Contract

A local bundle directory contains:

```text
bundles/acme/
├── bundle.toml
├── export.toml
└── scripts/...
```

- `bundle.toml` declares bundle metadata and inputs
- `export.toml` is the defaults template rendered before merge
- optional assets and scripts live under the bundle root and can be referenced
  with `{{ bundle.root }}`

Paths in `base = { type = "path", dir = "..." }` resolve relative to the
consuming `effigy.toml` unless absolute.

## `bundle.toml`

```toml
[bundle]
name = "acme"
description = "Acme local dev stack."
defaults = "export.toml"
minimum_effigy_version = "0.15.0"
# Optional upper bound:
# maximum_effigy_version = "0.16.99"

[[inputs]]
name = "host"
type = "string"
required = true
description = "Primary local hostname."
example = "acme.test"
```

Optional Effigy version compatibility bounds:

- `minimum_effigy_version` and `maximum_effigy_version` under `[bundle]` in
  `bundle.toml` (or under `[manifest]` in the bundle's `defaults` file) declare
  the Effigy versions that can load the bundle.
- Bounds are validated strictly as SemVer (`X.Y.Z`) with
  `minimum_effigy_version <= maximum_effigy_version`. Pre-release identifiers
  and local `+local.<sha>` build metadata on the running binary are ignored
  when comparing against bundle bounds.
- When a consumer tracks a floating Git branch (such as `ref = "main"` or an
  omitted `ref`) whose tip requires a newer Effigy version, Effigy boundedly
  inspects the repository's tags newest-first (SemVer order) and automatically
  selects the newest compatible tag, emitting a notice in output,
  `effigy bundle inspect`, and `effigy doctor`. Upgrading Effigy immediately
  re-evaluates the floating branch and moves back to it.
- Explicit commit `rev` pins and explicit tag pins never fall back silently;
  they fail clearly with the required vs running Effigy version before parsing
  bundle defaults.

Supported input types:

- `string`
- `integer`
- `bool`
- `list`

Every key under `[bundle]` other than `base` must be declared in
`bundle.toml`. Misspelled inputs fail manifest loading.

## Machine-Local Input Values

A repo can also leave an input to the machine. `~/.effigy/config.toml` holds
one bundle-keyed block per bundle, matched on the bundle's declared `name`
(for a path, Git or OCI base alike):

```toml
# ~/.effigy/config.toml
[bundle.decodelabs]
inputs = { php_version = "8.5" }
```

Precedence, lowest to highest:

1. the bundle input's own `default`
2. the machine-local `[bundle.<name>].inputs` value
3. the repo's `[bundle]` keys
4. `effigy.local.toml`

A repo that sets a value keeps it, and a block naming a bundle the project does
not select does nothing. Values are validated against the bundle's declared
`[[inputs]]`: an undeclared input or a wrong-typed value is ignored with a
warning naming `~/.effigy/config.toml`, the bundle and the input, and the layer
below supplies the value. That warning — rather than a hard error — keeps one
stale block in a file shared by every project from stopping unrelated
checkouts from loading; a project manifest with an undeclared input still
fails as before.

This is the one-machine route to test a stack change (a new PHP version, a
ported database) across every consumer without touching each repo or affecting
another developer. `effigy config inspect` reports the effective value and its
source, e.g. `php_version = 8.5 (user config)`; `--json` carries it under
`bundle_inputs`. Edit the file to set the values; `effigy config --user-inspect`
prints it back. See [guide 069](069-workspace-host-integration.md#machine-local-input-values).

## Override Semantics

A repo manifest wins wherever it sets a value; the bundle only fills what the
manifest leaves unset. Ordinary tables merge key by key, so a repo manifest can
add `[secrets.keys.*]` or one container route without restating the bundle.

Step-shaped tables are different. A table that names an executor (`run`,
`task`, `draft` or `rhai`) is a task step: a vault generator
(`[secrets.vault].generate`), a deploy hook, a bootstrap entry, or the
single-object `run = { ... }` shorthand. Naming an executor there replaces the
bundle's whole executor group, so this override is valid:

```toml
# bundle default: generate = { rhai = "generate-dev-secrets.rhai", run_in = "host" }
[secrets.vault]
generate = { task = "secrets generate" }
```

The resolved step is `{ task = "secrets generate", run_in = "host" }`: the
`rhai` executor is gone, and unset step metadata (`run_in`, `env`, `env_file`,
`id`, `timeout_ms`) still defaults from the bundle. Metadata the manifest sets
always wins. Composition never rewrites a manifest's own keys, so a step that
names two executors stays malformed and the exactly-one-executor validation
refuses it instead of one executor silently disappearing.

Bundle defaults in `export.toml` should therefore keep executors and step
metadata in the same table, and repo overrides should switch executors by
naming the new executor rather than deleting the old one.

v0.15 normalised a retired `[bootstrap]` spelling on both sides before that
merge; v0.16 refuses it. A bundle or repo that still writes `run`, an inline
`setup`/`start` definition or chain, a `submodules` policy string or
`[bootstrap].children` fails the manifest with the replacement named, so
refresh a pinned bundle with `effigy bundle sync` or migrate the declaration.
See [guide 085](085-v0.15.0-consumer-migration.md).

## Inspect and Sync

Use:

```sh
effigy bundle inspect
effigy bundle sync
```

- `bundle inspect` reports the active source type, local materialized path,
  version hint, and stale state
- `bundle sync` snapshots path, Git and OCI sources and updates checkout pins
- after editing a local path bundle, the next `effigy dev`, `effigy bootstrap`
  or `effigy container up` re-snapshots it and prints
  `bundle updated <old> → <new> (content changed)`; `bundle sync` does the same
  on demand
- `update = "manual"` in `[bundle]` (or in one `[catalog.sources.<name>]`) keeps
  the strict rule where only `bundle sync` moves the pin
- inspection and discovery never fetch or write source state

## Template Notes

`export.toml` is a Minijinja template. Resolved inputs are available under
`inputs`.

Bundle-owned assets are available under `{{ bundle.root }}`.

That keeps repo manifests small while still letting the bundle ship helper
scripts, env templates, and other glue beside the defaults template.

For a Git bundle, `effigy config inspect` also shows the requested ref, the
selected ref and the full revision of the bundle actually loaded. A default
floating ref is labelled as such; a compatibility selection or an older lock
can select a different ref. Inspection reads the local selection without
refreshing it. The revision is shown as unavailable if the local record does
not contain a full Git object ID.
