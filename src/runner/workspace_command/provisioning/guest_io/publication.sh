# Shared by the read-only inspection and the commit. All paths are supplied
# by the host. The activation fence serializes publication for this container.
set -eu
umask 022

refuse() {
    printf '%s\n' "$*" >&2
    exit 1
}

exists() {
    [ -e "$1" ] || [ -L "$1" ]
}

regular_file() {
    [ ! -L "$1" ] && [ -f "$1" ] || refuse "workspace path is not a regular file: $1"
}

protected_dir() {
    [ ! -L "$1" ] && [ -d "$1" ] || refuse "unsafe workspace directory: $1"
    metadata=$(stat -c '%u:%a' -- "$1")
    case "$metadata" in
        0:*[2367]?|0:*[2367]) refuse "workspace directory is writable by non-root users: $1" ;;
        0:*) ;;
        *) refuse "workspace directory is not owned by root: $1" ;;
    esac
}

# Walk from the trusted root so a symlink or a writable ancestor cannot
# redirect even a read to somewhere a workspace user controls.
check_tree() {
    [ -n "$1" ] || return 0
    check_tree "${1%/*}"
    if exists "$1"; then protected_dir "$1"; fi
}

make_tree() {
    [ -n "$1" ] || return 0
    make_tree "${1%/*}" 0755
    if ! exists "$1"; then mkdir -m "$2" -- "$1"; fi
    protected_dir "$1"
}

sha256_file() {
    if command -v sha256sum >/dev/null 2>&1; then
        line=$(sha256sum < "$1") || return 1
        printf '%s' "${line%% *}"
    elif command -v shasum >/dev/null 2>&1; then
        line=$(shasum -a 256 < "$1") || return 1
        printf '%s' "${line%% *}"
    elif command -v openssl >/dev/null 2>&1; then
        line=$(openssl dgst -sha256 < "$1") || return 1
        printf '%s' "${line##* }"
    else
        refuse "workspace publication requires sha256sum, shasum or openssl"
    fi
}

observe_digest() {
    check_tree "${1%/*}"
    if exists "$1"; then
        regular_file "$1"
        digest=$(sha256_file "$1")
        printf 'digest=%s\n' "$digest"
    else
        printf 'digest=-\n'
    fi
}

current_generation() {
    check_tree "${current%/*}"
    if ! exists "$current"; then
        printf '0'
        return
    fi
    regular_file "$current"
    generation=$(head -c 128 -- "$current")
    case "$generation" in
        ''|0*|*[!0-9]*) refuse "workspace context pointer does not name a generation" ;;
    esac
    printf '%s' "$generation"
}

verify_object() {
    regular_file "$1"
    [ "$(stat -c '%u:%a' -- "$1")" = "0:$3" ] || refuse "workspace object is not sealed: $1"
    [ "$(sha256_file "$1")" = "$2" ] || refuse "workspace object does not match its pinned digest: $1"
}

publish_object() {
    path=$1
    parent=${path%/*}
    make_tree "$parent" 0555
    # Older publishers opened these directories as 0755 before writing. Seal
    # an interrupted directory when adopting it, without replacing its files.
    case "$(stat -c '%a' -- "$parent")" in
        555) ;;
        755) chmod 0555 -- "$parent" ;;
        *) refuse "workspace directory is not sealed: $parent" ;;
    esac
    if ! exists "$path"; then
        object_stage=$(mktemp -- "$parent/.stage.XXXXXX")
        case "$4" in
            copy) regular_file "$copy_stage"; cp -- "$copy_stage" "$object_stage" ;;
            bytes) base64 -d > "$object_stage" ;;
            existing) refuse "workspace object disappeared after inspection: $path" ;;
        esac
        chmod "$3" -- "$object_stage"
        verify_object "$object_stage" "$2" "$3"
        # A concurrent creation must not cause replacement of an immutable inode.
        ln -T -- "$object_stage" "$path"
        rm -f -- "$object_stage"
        object_stage=
    else
        verify_object "$path" "$2" "$3"
    fi
}

selector_stage() {
    make_tree "${1%/*}" 0755
    [ ! -d "$1" ] || [ -L "$1" ] || refuse "workspace selector is a directory: $1"
    mktemp -d -- "$1.stage.XXXXXX"
}
