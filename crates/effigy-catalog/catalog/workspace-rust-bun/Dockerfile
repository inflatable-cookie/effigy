ARG RUST_VERSION=1.91
# Debian Trixie ships Git 2.47.3, which succeeds on offline missing-object
# inspection in filtered clones (GIT_NO_LAZY_FETCH=1, empty GIT_ALLOW_PROTOCOL);
# Bookworm's Git 2.39 exits 128.
FROM rust:${RUST_VERSION}-trixie

ARG WORKSPACE_UID=1000
ARG WORKSPACE_GID=1000
ARG WORKSPACE_MOUNT=/workspace-root
# Mandatory: the bun release to install (e.g. 1.3.14). No default on
# purpose — the build fails fast when it is unset instead of silently
# pulling whatever `latest` happens to be.
ARG BUN_VERSION

# ── System tools ──────────────────────────────────────────────────────
# Tools every Rust/Bun workspace tends to need: build toolchain, TLS,
# git, and procps for interactive shell work.
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        build-essential \
        ca-certificates \
        curl \
        fd-find \
        git \
        jq \
        less \
        libssl-dev \
        openssh-client \
        pkg-config \
        procps \
        ripgrep \
        socat \
        unzip \
        wget \
    && rm -rf /var/lib/apt/lists/*

RUN ln -sf /usr/bin/fdfind /usr/local/bin/fd

# ── Non-root workspace user ───────────────────────────────────────────
# Always create (or reuse) a user named `dev`, aligned with the host
# UID/GID so bind-mounted workspace files round-trip cleanly. The name
# is fixed so `systems.<name>.user = "dev"` overrides stay stable across
# hosts with different uid/gid defaults.
RUN set -eux; \
    group_name=dev; \
    if getent group "${WORKSPACE_GID}" >/dev/null; then \
        group_name="$(getent group "${WORKSPACE_GID}" | cut -d: -f1)"; \
    else \
        groupadd --gid "${WORKSPACE_GID}" "${group_name}"; \
    fi; \
    useradd --uid "${WORKSPACE_UID}" --gid "${WORKSPACE_GID}" --create-home --shell /bin/bash dev; \
    if [ "${group_name}" != "dev" ]; then \
        usermod --gid "${group_name}" dev; \
    fi

# ── Bun ───────────────────────────────────────────────────────────────
# Pinned install: BUN_VERSION selects the exact GitHub release
# (bun-v${BUN_VERSION}) and the archive is verified against the release's
# published SHA256 checksums before anything is executed. The upstream
# installer script is deliberately not piped into bash — no unversioned,
# unverified code path.
ENV BUN_INSTALL=/usr/local/bun
RUN set -eux; \
    if [ -z "${BUN_VERSION}" ]; then \
        echo "BUN_VERSION build arg is required (e.g. BUN_VERSION=1.3.14); refusing to install an unpinned bun" >&2; \
        exit 1; \
    fi; \
    case "$(uname -m)" in \
        x86_64) bun_arch="x64" ;; \
        aarch64) bun_arch="aarch64" ;; \
        *) echo "unsupported architecture for bun: $(uname -m)" >&2; exit 1 ;; \
    esac; \
    release_base="https://github.com/oven-sh/bun/releases/download/bun-v${BUN_VERSION}"; \
    curl -fsSL "${release_base}/bun-linux-${bun_arch}.zip" -o "/tmp/bun-linux-${bun_arch}.zip"; \
    curl -fsSL "${release_base}/SHASUMS256.txt" -o /tmp/bun-SHASUMS256.txt; \
    grep "bun-linux-${bun_arch}\.zip\$" /tmp/bun-SHASUMS256.txt | (cd /tmp && sha256sum --check --strict -); \
    unzip -q "/tmp/bun-linux-${bun_arch}.zip" -d /tmp/bun-unpack; \
    mkdir -p "${BUN_INSTALL}/bin"; \
    install -m 0755 "/tmp/bun-unpack/bun-linux-${bun_arch}/bun" "${BUN_INSTALL}/bin/bun"; \
    ln -sf bun "${BUN_INSTALL}/bin/bunx"; \
    rm -rf "/tmp/bun-linux-${bun_arch}.zip" /tmp/bun-SHASUMS256.txt /tmp/bun-unpack \
    && ln -sf /usr/local/bun/bin/bun /usr/local/bin/bun \
    && ln -sf /usr/local/bun/bin/bunx /usr/local/bin/bunx

# ── Cargo on PATH for non-login shells ────────────────────────────────
RUN ln -sf /usr/local/cargo/bin/cargo /usr/local/bin/cargo \
    && ln -sf /usr/local/cargo/bin/rustc /usr/local/bin/rustc \
    && ln -sf /usr/local/cargo/bin/rustup /usr/local/bin/rustup

# ── Clippy ────────────────────────────────────────────────────────────
# Official `rust:` tags ship rustc/cargo but do not always include Clippy.
# Consumer validate tasks (`cargo clippy`) need it on a clean `container up`
# without an undocumented `rustup component add` step.
RUN rustup component add clippy \
    && ln -sf /usr/local/cargo/bin/cargo-clippy /usr/local/bin/cargo-clippy \
    && ln -sf /usr/local/cargo/bin/clippy-driver /usr/local/bin/clippy-driver

# ── Ownership alignment ───────────────────────────────────────────────
RUN mkdir -p /home/dev/.cargo "${WORKSPACE_MOUNT}" \
    && chown -R dev:"${WORKSPACE_GID}" /home/dev /usr/local/cargo /usr/local/bun "${WORKSPACE_MOUNT}"

# ── Optional Chromium system libraries ────────────────────────────────
# Declared here so toggling the option does not bust the Rust/Bun/Clippy
# layers. Default `none` is a no-op. `chromium` installs OS libraries and
# fonts only; browser binaries stay consumer-owned in the `dev` user cache.
# Unsupported values fail the build with a named error.
ARG BROWSER_RUNTIME=none
RUN set -eux; \
    case "${BROWSER_RUNTIME}" in \
        none) \
            echo "BROWSER_RUNTIME=none; skipping Chromium system libraries"; \
            ;; \
        chromium) \
            apt-get update; \
            apt-get install -y --no-install-recommends \
                fonts-dejavu-core \
                fonts-liberation \
                fonts-noto-color-emoji \
                fonts-unifont \
                libasound2t64 \
                libatk-bridge2.0-0t64 \
                libatk1.0-0t64 \
                libatspi2.0-0t64 \
                libcairo2 \
                libcups2t64 \
                libdbus-1-3 \
                libdrm2 \
                libgbm1 \
                libglib2.0-0t64 \
                libnspr4 \
                libnss3 \
                libpango-1.0-0 \
                libx11-6 \
                libxcb1 \
                libxcomposite1 \
                libxdamage1 \
                libxext6 \
                libxfixes3 \
                libxkbcommon0 \
                libxrandr2; \
            rm -rf /var/lib/apt/lists/*; \
            ;; \
        *) \
            echo "unsupported BROWSER_RUNTIME='${BROWSER_RUNTIME}'; expected none or chromium" >&2; \
            exit 1; \
            ;; \
    esac

ENV HOME=/home/dev
ENV CARGO_HOME=/usr/local/cargo

# ── Git safe.directory ────────────────────────────────────────────────
# Workspace-root and library-mount paths are bind-mounted from the host,
# owned by the developer's host UID. Tooling that runs as root inside the
# container (`effigy prep`, package managers, etc.) would otherwise hit
# git's "dubious ownership" guard. Trust is implicit in a dev container —
# every mounted tree is the developer's own working copy — so allow any
# path system-wide.
RUN git config --system --add safe.directory '*'

# ── SSH agent socket bridge ───────────────────────────────────────────
# Colima creates the forwarded host SSH agent socket inside its VM owned
# by root; bind-mounting it preserves those perms, so the non-root `dev`
# workspace user can't talk to it directly. We bridge it via socat to a
# dev-owned socket at `/tmp/effigy-ssh-auth.sock`, then point
# `SSH_AUTH_SOCK` at the bridge. Bridging avoids any Colima-side
# immutability that would defeat a plain chmod on the forwarded socket.
RUN set -eux; \
    { \
        echo '#!/bin/bash'; \
        echo 'set -e'; \
        echo 'host_sock=/run/host-services/ssh-auth.sock'; \
        echo 'bridge_sock=/tmp/effigy-ssh-auth.sock'; \
        echo 'log=/var/log/effigy-ssh-bridge.log'; \
        echo 'mkcert_ca=/usr/local/share/ca-certificates/effigy-mkcert.crt'; \
        echo 'log_optional() {'; \
        echo '    if ! printf "%s\n" "$*" >> "$log" 2>/dev/null; then'; \
        echo '        printf "%s\n" "$*" >&2'; \
        echo '    fi'; \
        echo '}'; \
        echo 'run_optional_logged() {'; \
        echo '    local output status'; \
        echo '    output=$("$@" 2>&1) && status=0 || status=$?'; \
        echo '    [ -z "$output" ] || log_optional "$output"'; \
        echo '    return "$status"'; \
        echo '}'; \
        echo 'if ! : > "$log" 2>/dev/null; then'; \
        echo '    printf "[effigy-entrypoint] WARNING bridge log unavailable at %s; continuing with diagnostics on stderr\n" "$log" >&2'; \
        echo 'fi'; \
        echo 'log_optional "[effigy-entrypoint] $(date -u +%FT%TZ) start"'; \
        echo 'if [ "$(id -u)" -eq 0 ]; then is_root=1; else is_root=0; fi'; \
        echo 'dev_uid=$(id -u dev 2>/dev/null || echo 1000)'; \
        echo 'dev_gid=$(id -g dev 2>/dev/null || echo 1000)'; \
        echo 'log_optional "[effigy-entrypoint] dev uid=$dev_uid gid=$dev_gid"'; \
        echo 'if [ -f "$mkcert_ca" ]; then'; \
        echo '    if [ "$is_root" -eq 0 ]; then'; \
        echo '        log_optional "[effigy-entrypoint] WARNING non-root startup cannot install the mkcert root CA; system trust was not updated"'; \
        echo '    elif run_optional_logged update-ca-certificates; then'; \
        echo '        log_optional "[effigy-entrypoint] mkcert root CA installed into system trust store"'; \
        echo '    else'; \
        echo '        log_optional "[effigy-entrypoint] WARNING update-ca-certificates failed; root trust was not updated"'; \
        echo '    fi'; \
        echo 'fi'; \
        echo 'if [ -S "$host_sock" ]; then'; \
        echo '    log_optional "[effigy-entrypoint] host_sock present at $host_sock"'; \
        echo '    rm -f "$bridge_sock"'; \
        echo '    if [ "$is_root" -eq 1 ]; then'; \
        echo '        socat UNIX-LISTEN:"$bridge_sock",fork,reuseaddr,unlink-early,user=$dev_uid,group=$dev_gid,mode=0600 UNIX-CONNECT:"$host_sock" > >(while IFS= read -r line; do log_optional "$line"; done) 2>&1 &'; \
        echo '    else'; \
        echo '        (umask 077; socat UNIX-LISTEN:"$bridge_sock",fork,reuseaddr,unlink-early,mode=0600 UNIX-CONNECT:"$host_sock" > >(while IFS= read -r line; do log_optional "$line"; done) 2>&1) &'; \
        echo '    fi'; \
        echo '    log_optional "[effigy-entrypoint] socat pid=$!"'; \
        echo '    for _ in 1 2 3 4 5 6 7 8 9 10; do'; \
        echo '        [ -S "$bridge_sock" ] && break'; \
        echo '        sleep 0.1'; \
        echo '    done'; \
        echo '    if [ -S "$bridge_sock" ]; then'; \
        echo '        log_optional "[effigy-entrypoint] bridge_sock created at $bridge_sock"'; \
        echo '    else'; \
        echo '        log_optional "[effigy-entrypoint] WARNING bridge_sock never appeared"'; \
        echo '    fi'; \
        echo 'else'; \
        echo '    log_optional "[effigy-entrypoint] WARNING host_sock missing at $host_sock - SSH agent forwarding will not work"'; \
        echo 'fi'; \
        echo 'exec "$@"'; \
    } > /usr/local/bin/effigy-entrypoint; \
    chmod 0755 /usr/local/bin/effigy-entrypoint

ENTRYPOINT ["/usr/local/bin/effigy-entrypoint"]

WORKDIR ${WORKSPACE_MOUNT}

CMD ["sleep", "infinity"]
