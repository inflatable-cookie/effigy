#!/bin/sh
# Refuse a focused selector whose package() filter names a package this run
# will not build, before anything builds or runs.
#
#   sh scripts/focused-package-scope.sh nextest run ... -E 'package(x) | test(y)'
#
# An unscoped `effigy test:focused` builds only the workspace's default members
# (the root package and crates/effigy-kernel). A filterset that names another
# package, such as package(effigy-containers), then matches nothing that was
# built. Joined with `|` to a root test, the run still passes and the named
# crate's tests are skipped without a word. This wrapper reads the nextest
# arguments and fails early with the `-p` (or `--workspace`) the run needs.
# Anything it accepts runs unchanged, with the same arguments.
#
# Only Cargo-level arguments count. Tokens after `--` belong to the test
# binary, as in the built-in test scope (effigy-builtin test/planning/scope.rs).
set -eu

if [ "$#" -eq 0 ]; then
  echo "focused-package-scope: no command to run" >&2
  exit 2
fi

# Space-separated names, so membership is a plain pattern match.
packages=" "
filters=""
workspace=0
cargo_level=1
want=
for arg in "$@"; do
  if [ -n "$want" ]; then
    case $want in
      package) packages="$packages$arg " ;;
      filter) filters="$filters
$arg" ;;
    esac
    want=
    continue
  fi
  [ "$cargo_level" = 1 ] || continue
  case $arg in
    --) cargo_level=0 ;;
    --workspace | --all) workspace=1 ;;
    -p | --package) want=package ;;
    --package=*) packages="$packages${arg#--package=} " ;;
    -p?*)
      value=${arg#-p}
      packages="$packages${value#=} "
      ;;
    -E | --filterset) want=filter ;;
    --filterset=*) filters="$filters
${arg#--filterset=}" ;;
    -E?*) filters="$filters
${arg#-E}" ;;
  esac
done

if [ "$workspace" = 0 ] && [ -n "$filters" ]; then
  # nextest accepts any whitespace, newlines included, between `package` and
  # `(`. Flatten the filters to one line so the match sees every spelling, then
  # reduce each predicate to its bare name (a regex keeps its slashes).
  names=$(printf '%s' "$filters" | tr '\n' ' ' |
    grep -oE 'package[[:space:]]*\([^)]*\)' |
    sed -e 's/^package[[:space:]]*(//' -e 's/)$//' \
      -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//' \
      -e 's/^"//' -e 's/"$//' |
    tr '\n' ' ' || true)
  missing=""
  regex=0
  for name in $names; do
    case $name in
      /*) regex=1 ;;
      *)
        case $packages in
          *" $name "*) ;;
          *)
            case " $missing " in
              *" $name "*) ;;
              *) missing="$missing $name" ;;
            esac
            ;;
        esac
        ;;
    esac
  done
  if [ -n "$missing" ] || [ "$regex" = 1 ]; then
    flags=""
    for name in $missing; do
      flags="$flags -p $name"
    done
    echo "focused-package-scope: refusing an unscoped package() filter." >&2
    echo "The filter names a package this run does not build, so its tests would be" >&2
    echo "skipped silently: a union with a root test still passes." >&2
    if [ -n "$flags" ]; then
      echo "Add one -p for each package the filter names:${flags}" >&2
      echo "  effigy test:focused${flags} --lib -E '<your filter>'" >&2
    fi
    if [ "$regex" = 1 ]; then
      echo "A regex package(/.../) cannot be matched to packages here." >&2
    fi
    echo "Or pass --workspace to build every member." >&2
    exit 2
  fi
fi

exec "$@"
