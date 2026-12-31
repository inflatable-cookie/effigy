# 067 - Catalog Services Reference

Use this guide when you want to know exactly which shipped service fragments
Effigy can compose into a `[containers.<name>]` manifest, what each one
accepts, and what it exposes by default.

These fragments are what make `services.<svc> catalog = "<name>"` work. Each
one is a small pinned compose fragment with a narrow parameter surface and
explicit defaults.

If you want to author or change a catalog service, use
[`071-catalog-service-authoring.md`](071-catalog-service-authoring.md).

## How To Use A Catalog Service

Catalog-driven form in `effigy.toml`:

```toml
[containers.web.services.db]
catalog = "postgres"
version = "16"
database = "my_app"

[containers.web.services.cache]
catalog = "redis"
```

Any service can also set `shm_size` (a Compose byte value such as `256m` or
`1g`) to size its `/dev/shm`. It overrides the catalog's own default and is
rendered as the service's `shm_size`. A malformed value fails manifest load.

Systems don't declare services: a `[systems.<name>.workspaces.<ws>]` binds to
a container with `container = "<env>"`, and the catalog services live under
that `[containers.<env>.services.*]`. (`ManifestSystemConfig` rejects a
`services` key; only `ManifestContainerConfig` owns one.)

Inspect the active repo bundle source directly:

```sh
effigy bundle inspect
effigy bundle sync
```

Catalog-driven services are rendered into the environment's immutable object
generation; see
[`063-container-system-guide.md`](063-container-system-guide.md) for the
runtime layout.

## Catalog Sources

Fragments resolve from catalog sources in one fixed order, highest priority
first:

1. `project` — `<repo>/infra/dev/catalog/<name>/`, committed with the repo
2. `bundle` — `catalog/<name>/` shipped inside the pinned bundle
3. declared sources — `[catalog.sources.<handle>]`, in handle order
4. `baseline` — the fragments listed below, compiled into the binary

`effigy service list` names the source each fragment resolves from, its path,
and any lower sources it shadows. `effigy container render <NAME>` names the
source of each environment service.

Pick one source explicitly with a qualified name:

```toml
[containers.web.services.cache]
catalog = "baseline/redis"   # skip project, bundle and declared copies

[containers.web.services.queue]
catalog = "acme/queue"       # only the declared `acme` source
```

`project`, `bundle` and `baseline` are reserved handles. Shared services
(`shared = true`) are machine-scoped and always resolve from the baseline.

### Declared sources

Declare extra fragment directories from git, OCI or a local path:

```toml
[catalog.sources.acme]
type = "git"
url = "https://github.com/acme/effigy-services.git"
ref = "main"

[catalog.sources.local]
type = "path"
dir = "../shared-services"
```

A source is a directory of fragment directories, exactly like
`infra/dev/catalog/`. Sources are pinned per checkout in
`.effigy/sources.lock.json` alongside the bundle. The host's Prepare paths
(`effigy dev`, `effigy bootstrap`, `effigy container up`) acquire a missing pin
and update a stale one themselves, and `effigy bundle sync` does the same on
demand; `update = "manual"` in one `[catalog.sources.<name>]` keeps it on
explicit sync only. Reads never fetch: a source that was never prepared is an
error naming `effigy bundle sync`, and a changed declaration keeps resolving
the pinned bytes until a Prepare runs. A workspace guest reads the same pins
through the checkout mount and has no acquisition authority.

### Fragment requirements

A fragment written for a newer Effigy declares what it needs:

```toml
[requires]
effigy = ">=0.16"
schema = 2
capabilities = ["loopback-alias"]
```

A release that cannot meet the requirements refuses the fragment and names
the Effigy range, schema and capabilities it lacks. See
[`071-catalog-service-authoring.md`](071-catalog-service-authoring.md).

### Retired catalog packs

The installed catalog-pack runtime and `effigy service pack` are retired in
v0.15. Existing `~/.effigy/catalog-packs/` state is ignored and left
untouched (v0.16 removed the one-release notice); delete it when convenient. Pack v1.2.0 added `silo`; the
0.15.0 baseline goes one step further and retires `minio` (below), so a project
that resolved `minio` from the pack or the baseline must move to `silo`. To
ship services without an Effigy release, publish them as a bundle `catalog/`
or a declared source.

### Retired catalog services

The built-in baseline `minio` service is retired (effigy#424): Effigy no
longer ships a MinIO fragment. A manifest whose `catalog = "minio"` has no
higher-priority definition gets the ordinary not-found diagnostic; the old name
is never silently remapped (v0.16 removed the dedicated one-release refusal
that named `silo`). Existing volumes and data are untouched.

Catalog sources still come first (Q-005): a project, bundle or declared source
that defines its own `minio` fragment keeps serving it, and `effigy service
list` / `effigy container render` attribute the service to that source instead
of the baseline. Use `silo` for new object storage; Effigy supports no shipped
MinIO fragment.

## Catalog Services

Each section below covers one shipped fragment. Parameters shown with
`default` are the current built-in defaults; override them inline under the
service definition.

### `workspace-rust-bun`

Long-running Rust + Bun workspace container. Used by `[bundle].base =
"workspace-app"` as the default workspace service and by managed tasks that open
`role = "shell" service = "workspace"`.

- The idle workspace runs under Compose's init process so it exits on
  the stop signal without using up the grace period.
- Image: custom Dockerfile on `rust:<rust_version>-trixie` (Rust + Bun
  base). Debian Trixie supplies Git 2.47.3 (>= 2.47), so offline
  missing-object inspection in filtered clones (`GIT_NO_LAZY_FETCH=1` with
  an empty `GIT_ALLOW_PROTOCOL`) succeeds where Bookworm's Git 2.39 exited
  128. Existing images adopt it on the next `effigy container up`, which
  rebuilds an edited catalog Dockerfile and applies the new image without a
  prior `down`.
- Parameters:
  - `rust_version` (default `"1.91"`) — Rust base image tag on Debian
    Trixie (`rust:<version>-trixie`).
  - `bun_version` (default `"1.3.14"`) — pinned Bun release; the
    Dockerfile downloads the matching `bun-v<version>` GitHub release
    archive and verifies its SHA256 against the release's
    `SHASUMS256.txt`. The build fails when the version is empty.
  - `browser_runtime` (default `"none"`) — opt-in Chromium system-library
    layer. `"chromium"` installs Debian Trixie runtime libraries and a
    basic font set as root at image build. Unknown values fail the image
    build. The image does not contain a browser binary, Playwright, Node,
    or `npx`; each repo installs its matching browser into the `dev` user
    cache. The extra packages increase image size, and changing the value
    requires a rebuild.
  - `workspace_mount` (default `"/workspace-root"`) — in-container mount
    point for the workspace root.
  - `working_subdir` (default `""`) — subdirectory of `workspace_mount` used
    as the container's `working_dir`.
  - `host_ports` (default `[]`) — explicit host port bindings (for example
    filled in by a workspace-app bundle from `api_port`/`admin_port`/
    `front_port`).
- Exposed ports: driven by `host_ports`.
- Volumes: `cargo-registry` at `/usr/local/cargo/registry` and `cargo-git` at
  `/usr/local/cargo/git`, both named and persistent.
- Healthcheck: `command -v cargo && command -v bun`.
- Shell target: yes (`/bin/bash`); usable for `effigy workspace` and
  `role = "shell"` tabs.

### `postgres`

PostgreSQL database server.

- Image: `postgres:16-alpine` (override via `version`).
- Parameters: `version` (`"16"`), `database` (`"app"`), `databases`
  (string array, optional), `password` (`"secret"`).
- Exposed port: `5432`.
- Volume: persistent data volume at `/var/lib/postgresql/data`.
- Healthcheck: `pg_isready -U postgres`.
- Shared memory: `shm_size: 256m` by default, because the runtime's 64 MB
  `/dev/shm` makes parallel queries fail with "could not resize shared memory
  segment". Set `shm_size` on the service to change it.
- Shell target: yes (`/bin/bash`).
- Gateway: eligible for TCP DNS alias + loopback IP allocation when the
  containing environment declares `[containers.<name>.dns]`.
- Multi-database mode: set `databases = ["app", "app_test", "reporting"]`
  to create more than one database at startup. The first entry becomes the
  primary app database (compatible with `database`); all entries are
  created on first boot. Singular `database` keeps working for single-db
  stacks.

### `dbgate`

Modern SQL/NoSQL database manager with a spreadsheet-style data grid,
row editing, foreign-key lookups, form view for wide tables, and a SQL
editor with history. This is the default database UI in the shipped
`workspace-app` bundle.

- Image: `dbgate/dbgate:7.2.3` (override via `version`).
- Parameters: `version` (`"7.2.3"`), `database_host` (`"postgres"`),
  `database_port` (`5432`), `database` (`"postgres"`),
  `database_user` (`"postgres"`), `database_password` (`""`),
  `engine` (`"postgres@dbgate-plugin-postgres"`),
  `connection_label` (`"Postgres"`), `login` (`""`), `password` (`""`).
- Auth: no web-UI login by default. That is only acceptable because
  generated compose binds published ports to `127.0.0.1`; set `login` /
  `password` (DbGate's `LOGIN` / `PASSWORD` env contract) when publishing
  beyond loopback, and source them from the effigy secrets vault.
- Exposed port: `3000`.
- Volume: persistent `data` volume at `/root/.dbgate` for saved queries
  and settings.
- Healthcheck: HTTP `GET /` on port 3000.
- Shell target: no.
- Depends on: optional `postgres` or `mariadb` service in the same
  environment. Pulls the target `database` / `password` from the linked
  service's params when those inputs are left unset.
- Engine override: set `engine = "mysql@dbgate-plugin-mysql"` (or
  `"mariadb@dbgate-plugin-mysql"`) to front MariaDB/MySQL instead.
- Gateway: typically exposed as `dbgate.<host>` via
  `[containers.<name>.dns]`.

### `pgweb`

Lightweight browser UI for local PostgreSQL access. Read-oriented — no
row editor, write operations happen through the built-in SQL query tab.
Kept in the catalog as a lean alternative to `dbgate` when the heavier
UI is not needed.

- Image: `sosedoff/pgweb:0.17.0` (override via `version`).
- Parameters: `version` (`"0.17.0"`), `database_host` (`"postgres"`),
  `database_port` (`5432`), `database` (`"postgres"`),
  `database_user` (`"postgres"`), `database_password` (`""`).
- Exposed port: `8081`.
- Volumes: none.
- Healthcheck: HTTP `GET /` on port 8081.
- Shell target: no.
- Depends on: optional `postgres` service in the same environment.
- Gateway: typically exposed as `pgweb.<host>` via
  `[containers.<name>.dns]`.

### `mariadb`

MariaDB database server.

- Image: `mariadb:10.11` (override via `version`).
- Parameters: `version` (`"10.11"`), `database` (`"app"`), `databases`
  (string array, optional), `password` (`"secret"`).
- Exposed port: `3306`.
- Volume: persistent data volume at `/var/lib/mysql`.
- Healthcheck: `healthcheck.sh --connect --innodb_initialized`.
- Shell target: yes (`/bin/bash`).
- Gateway: eligible for TCP DNS alias + loopback IP allocation.
- Multi-database mode: set `databases = ["app", "app_test"]` to create
  more than one database at startup. The first entry becomes the primary
  app database (compatible with `database`); all entries are created on
  first boot.

### `redis`

Redis key-value store.

- Image: `redis:7-alpine` (override via `version`).
- Parameters: `version` (`"7"`).
- Exposed port: `6379`.
- Volumes: none (in-memory).
- Healthcheck: none built in.
- Shell target: yes (`/bin/sh`).
- Gateway: eligible for TCP DNS alias + loopback IP allocation.

### `memcached`

Memcached in-memory cache.

- Image: `memcached:1.6-alpine` (override via `version`).
- Parameters: `version` (`"1.6"`), `memory` (`64` MB).
- Exposed port: `11211`.
- Volumes: none.
- Healthcheck: none built in.
- Shell target: no.
- Gateway: eligible for TCP DNS alias + loopback IP allocation.

### `mailpit`

Local SMTP catcher and web UI for development email.

- Image: `axllent/mailpit:v1.30.6` (override via `version`).
- Parameters: `version` (`"v1.30.6"`), `smtp_port` (`1025`), `ui_port`
  (`8025`).
- Exposed ports: SMTP on `1025`, web UI on `8025`.
- Volumes: none.
- Healthcheck: HTTP `GET /` on the UI port.
- Shell target: no.
- Gateway: eligible for HTTP route (for example `mailpit.<host>`) through
  `[containers.<name>.dns]`; also gets a TCP loopback alias for the SMTP
  port when the bundle wires one.

For shipped PHP workspaces, Effigy also configures a sendmail-compatible
`msmtp` shim so PHP `mail()` calls are forwarded to the local Mailpit SMTP
listener by default.

### `silo`

Local S3-compatible object storage from PGSTY Silo, a maintained
S3-compatible server. This is the only shipped object-storage fragment; the
retired `minio` name has no shipped fragment and is never remapped.

- Image: digest-pinned `docker.io/pgsty/silo:RELEASE.2026-09-16T00-00-00Z`
  (override via `image`).
- Parameters: `image`, `root_user` (`"minioadmin"`), `root_password`
  (`"minioadmin"`), `api_port` (`9000`), `console_port` (`9001`).
- Exposed ports: S3 API on `9000`, console on `9001`.
- Volume: persistent `data` volume at `/data`.
- Healthcheck: `mc ready local` (the image ships `mc`).
- Shell target: yes (`/bin/sh`).
- Gateway: eligible for HTTPS app-facing routes plus a TCP loopback alias
  (`s3`) for the raw S3 port.

### `elasticsearch`

Elasticsearch search engine.

- Image: `elasticsearch:8.15.0` (override via `version`).
- Parameters: `version` (`"8.15.0"`), `java_opts` (`"-Xms512m -Xmx512m"`).
- Exposed port: `9200` (HTTP API).
- Volume: persistent `data` volume at `/usr/share/elasticsearch/data`.
- Healthcheck: `curl -sf http://127.0.0.1:9200/_cluster/health`.
- Shell target: yes (`/bin/bash`).
- Gateway: eligible for HTTP route + TCP loopback alias.

### `phpmyadmin`

Web UI for MariaDB/MySQL.

- Image: `phpmyadmin:5.2.3` (override via `version`).
- Parameters: `version` (`"5.2.3"`), `database_host` (`"db"`),
  `database_port` (`3306`), `database_password` (`""`).
- Exposed port: `80`.
- Volumes: none.
- Healthcheck: HTTP `GET /` on port 80.
- Shell target: no.
- Depends on: optional `mariadb` or `postgres` service in the same
  environment.
- Gateway: typically exposed as `pma.<host>` via `[containers.<name>.dns]`.

### `nginx`

Nginx reverse proxy / static web server for PHP-FPM setups.

- Image: `nginx:alpine`.
- Parameters:
  - `document_root` (default `"public"`)
  - `working_dir` (default `"/var/www/html"`)
  - `front_controller_fallback` (default `"/index.php?$query_string"`)
  - `asset_fallback` (default `"/index.php?$query_string"`)
  - `rewrite_all_to` (default `""`)
  - `error_page_404` (default `"/index.php"`)
- Exposed port: `80`.
- Volumes: repo root (read-only bind) plus service config (read-only bind).
- Healthcheck: HTTP `GET /` on port 80. Any HTTP response, including 404,
  is healthy; connection and other wget failures stay unhealthy. Generated
  Compose keeps the wget exit-code shell variable after interpolation.
- Shell target: no.
- Depends on: optional `php-fpm` service in the same environment.
- Gateway: typically the primary HTTP route (`<host>`) via
  `[containers.<name>.dns]`.

Config variants (selected via `variant = "<name>"` on the service or via
the bundle that owns the service):

- `default` — generic PHP front controller. Honors `rewrite_all_to`,
  `asset_fallback`, `front_controller_fallback`, and `error_page_404`.
  Includes static-asset caching, deny rules for hidden/sensitive files,
  gzip, and standard FastCGI tuning.
- `php-app` — minimal monolithic front controller used by the
  `php-app` bundle. Rewrites every request to `/vendor/genesis.php`
  and hands off to php-fpm. No `try_files`, no asset caching, no security
  locations — PHP app apps handle routing, asset serving, and error
  pages in PHP. The `rewrite_all_to`, `asset_fallback`, and
  `error_page_404` params are not consumed under this variant.
- `laravel`, `spa`, `wordpress` — additional shipped variants tuned for
  those framework patterns.

An explicit repo-local `config = "..."` path on the service overrides the
variant lookup entirely. Use that when a stack needs a custom multi-vhost or
proxy layout that does not fit one of the shipped variants.

### `php-fpm`

PHP-FPM workspace / application server.

- Image: custom Dockerfile (PHP-FPM base).
- Parameters:
  - `version` (default `"8.3"`)
  - `extensions` (default `""`)
  - `document_root` (default `"public"`)
  - `working_dir` (default `"/var/www/html"`)
  - `isolated_dirs` (default `[]`)
  - `host_ports` (default `[]`) — explicit host port bindings for temporary
    workspace-side servers such as a Vite/Zest dev process
  - `node_version` (default `""`)
  - `node_global_packages` (default `""`)
  - `composer_global_packages` (default `""`)
- Exposed ports: none by default; explicit `host_ports` can publish
  workspace-side development servers.
- Volumes: repo root (bind mount).
- Hot-dir overlays:
  - `isolated_dirs = ["vendor", "node_modules"]` moves those repo-root dirs
    onto named volumes.
  - entries are relative to `working_dir`, so `"packages/foo/vendor"` targets
    `/var/www/html/packages/foo/vendor`.
- Healthcheck: none built in.
- Shell target: yes (`/bin/bash`).
- Depends on: optional `mariadb`, `postgres`, `redis`, `memcached` in the
  same environment.
- Gateway: not itself HTTP-facing; pair with `nginx` for route exposure.

Composer state:

- The service adds no Composer mounts. `COMPOSER_HOME` is
  `/home/dev/.config/composer` and `COMPOSER_CACHE_DIR` is
  `/home/dev/.cache/composer`; both stay inside the container unless the
  workspace declares mounts there.
- To share them across PHP checkouts, declare `shared_volume` and
  `shared_cache` entries on the workspace `mounts` (see the
  [container system guide](063-container-system-guide.md)). A bundle can declare
  them for its users.

PHP runtime defaults:

- Effigy writes a dev `.ini` fragment into the image.
- It also increases PHP path caching for bind-mounted development trees.
- `opcache` is explicitly enabled for FPM requests.
- `short_open_tag` is explicitly disabled.
- Dev defaults currently set:
  - `realpath_cache_size = 4096K`
  - `realpath_cache_ttl = 600`
  - `short_open_tag = Off`
  - `opcache.enable = 1`
  - `opcache.enable_cli = 0`
  - `opcache.memory_consumption = 256`
  - `opcache.interned_strings_buffer = 16`
  - `opcache.max_accelerated_files = 20000`
  - `opcache.validate_timestamps = 1`
  - `opcache.revalidate_freq = 1`

## Gateway Eligibility Summary

Services that expose a TCP port are eligible for automatic loopback IP
allocation and TCP DNS alias registration through the container gateway when
the environment declares `[containers.<name>.dns]`:

- `postgres` (`5432`), `dbgate` (`3000`), `pgweb` (`8081`), `mariadb` (`3306`),
  `redis` (`6379`), `memcached` (`11211`), `mailpit` (`1025`, `8025`),
  `silo` (`9000`, `9001`), `elasticsearch` (`9200`), `phpmyadmin` (`80`),
  `nginx` (`80`), `workspace-rust-bun` (via `host_ports`).

See [`063-container-system-guide.md`](063-container-system-guide.md) for
the loopback IP pool, alias hostname behavior, and resolver details.

## Related Guides

- [`022-manifest-cookbook.md`](022-manifest-cookbook.md)
- [`025-command-reference-matrix.md`](025-command-reference-matrix.md)
- [`063-container-system-guide.md`](063-container-system-guide.md)
- [`064-system-workspace-and-dev-contract.md`](064-system-workspace-and-dev-contract.md)
- [`065-external-bundle-adoption.md`](065-external-bundle-adoption.md)

## Expected Outcome

After this guide, you should be able to:

- pick the right catalog service for the next repo by name, default image,
  and exposed ports
- know which parameters can be set inline under `services.<svc>` without
  reading the fragment source
- predict which services will end up on a loopback IP via the gateway and
  which will not

## Next Step

When adding a service to a repo's substrate, start with the default catalog
parameters in this reference, then narrow only the parameters that matter.
If the repo needs a service shape not listed here, either extract the
closest fragment with `effigy service extract <name>` or write a project
fragment under `infra/dev/catalog/<name>/`. A repo-owned `compose_file` is
deprecated; `effigy container migrate` converts it, as documented in
[`063-container-system-guide.md`](063-container-system-guide.md).
