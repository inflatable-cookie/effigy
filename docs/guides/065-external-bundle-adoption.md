# External Bundle Adoption

This guide covers consuming external Effigy bundle repos from a core Effigy
checkout. Core Effigy no longer ships product-specific starters for app
families such as Purpose-built external bundles or PHP app.

## Bundle Workflow

Use typed bundle sources in the consuming repo:

```toml
[bundle]
base = { type = "git", url = "git@github.com:example/acme-effigy-bundle.git", ref = "main" }
host = "acme.test"
project_name = "acme-dev"
```

Supported sources:

- `base = { type = "path", dir = "bundles/acme" }`
- `base = { type = "git", url = "...", ref = "main" }` (or `rev = "<commit-sha>"` for an explicit commit pin)
- `base = { type = "oci", url = "ghcr.io/acme/effigy-bundle:v1" }`

Legacy string bundle names are intentionally gone:

- `base = "workspace-app"`
- `base = "php-app"`

## Commands

```sh
effigy bundle inspect
effigy bundle sync
effigy config --inspect
effigy tasks
effigy doctor --verbose
```

`bundle inspect` reports the active source and materialized bundle root.

### Refreshing an existing checkout

When an existing checkout needs inputs added to a floating source, refresh it
from the host before checking selector help or the composed config. Run these
commands outside a workspace container:

```sh
effigy bundle sync
effigy bundle inspect
effigy <selector> --help
effigy config --inspect
```

Check the revision reported by `bundle inspect` and confirm it is the expected,
Effigy-compatible revision before relying on the new inputs. Inspection, help
and config views do not refresh an existing pin. In particular, `stale: false`
means the selected pin matches the current source declaration; it does not say
that a floating Git source is current with upstream.

Ordinary task runs and Prepare paths such as `effigy dev`, `effigy bootstrap`
and `effigy container up` refresh eligible stale sources before composing the
manifest, and report the selected update in one line:

```text
[bundle] bundle updated 544c0cc9 → 7111bf60 (upstream moved)
```

A floating Git ref is checked at most once per checkout per 10 minutes, so an
automatic check can use the previously selected revision while that check is
cached. An explicit `effigy bundle sync` reacquires selected sources without
waiting for that cache. A command uses the bytes it selected when it starts;
an upstream change during a task or managed run is picked up by a later
command.

A fresh checkout acquires missing sources before running a task. Help, task
listing and planning can also acquire a missing pin, but do not refresh an
existing one.

For a source declared `update = "manual"`, normal Prepare paths do not move an
existing pin; `effigy bundle sync` is the explicit updater. A full commit SHA
in `ref`, an explicit `rev` commit, and an OCI digest are immutable pins. A
branch or tag ref can follow upstream in auto mode; a tag stays at the selected
revision while its remote target is unchanged. If a floating branch declares
Effigy version bounds the running binary cannot meet, Effigy selects the newest
compatible tag and reports that selection. Explicit commit and tag pins do not
silently fall back when incompatible. Sync acquires and validates a new
generation before atomically selecting it in `.effigy/sources.lock.json`; a
failed acquisition keeps the previous bytes.

What an automatic Prepare path updates:

- a changed declaration (url, ref or path) is re-acquired immediately;
- a path bundle is re-snapshotted when its content changed, so editing a local
  bundle is enough - `target/`, `node_modules/` and `.git/` are skipped;
- a floating Git source (no `ref`, or a branch or tag) is checked with one
  bounded `git ls-remote` at most once per checkout per 10 minutes, and the
  new revision is acquired when upstream moved;
- when a floating Git branch tip declares `minimum_effigy_version` (or
  `maximum_effigy_version`) that the running Effigy binary does not satisfy,
  Effigy boundedly checks the repository's tags newest-first and selects the
  newest compatible tag automatically, surfacing the selection in output notes,
  `effigy bundle inspect`, and `effigy doctor` until Effigy is upgraded;
- explicit commit `rev` pins and explicit tag pins never silently fall back and
  instead refuse clearly with the required vs running Effigy version;
- a full commit id in `ref`, an OCI digest and a tag still at its pinned commit
  never move;
- an offline or failed update keeps the current pins and warns once; only a
  changed declaration with no usable pin fails the command.

Help, version, completion, task listing, plans, status, config views, doctor
and bundle inspection do not refresh an existing pin or check upstream. A read
can still acquire a missing pin in a fresh checkout. When a declaration has
changed, read paths name the locked revision and say the next Prepare path will
update it.

Effigy no longer reads or deletes `.effigy/cache/bundles` from v0.14.1; a
project coming straight from v0.14.1 without `.effigy/sources.lock.json` needs
access to its bundle source the first time it runs.
Declared `[catalog.sources.<name>]` use the same typed grammar and checkout lock
and accept their own `update = "manual"`; see
[the source contract](../knowledge/contracts/020-remote-bundle-sources-git-and-oci-delivery-contract.md).

## Starter Boundary

`effigy init` creates a generic starter manifest. Product-specific
starter manifests should live with their external bundle repo and be copied or
bootstrapped by that repo's own onboarding path.

Core Effigy owns typed bundle loading, bundle source materialization, manifest
composition, task routing, and container/runtime primitives.

External bundle repos own product-specific starter content, bundle defaults,
exported manifest fragments, Rhai helpers, and onboarding docs.

## Adoption Checklist

1. Add a typed `[bundle].base` source.
2. For an existing checkout adopting new floating-source inputs, run
   `effigy bundle sync` on the host, inspect the selected revision, and confirm
   it is compatible before checking selector help or config. A fresh checkout
   acquires missing sources automatically before its first task.
3. Run `effigy config --inspect` and check the composed manifest.
4. Run `effigy tasks` and `effigy doctor --verbose`.
5. Keep product-specific starter or migration checklists in the external
   bundle repo, not in core Effigy docs.
