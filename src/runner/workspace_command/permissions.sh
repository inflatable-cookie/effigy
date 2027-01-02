#!/bin/sh
# Unified workspace permission check and repair script.
# Runs as root inside the workspace container (or against temp trees in tests).
# With --check, changes nothing (used by `effigy doctor` and verify-only runs).
# With --mounts-only, only verifies declared named-volume mounts and exits.
# Output uses NUL-delimited records so paths with spaces, tabs, newlines, and
# leading dashes are preserved losslessly.
#
# Data-safety rules by phase:
# - Phase 1 (mountinfo): Rule 1 (refuse detached volumes before any mutation)
#   and Rule 4 (leave unidentified/malformed mounts alone and report them).
# - Phase 2 (identity & privdrop): resolve uid:gid; refuse uid 0 in repair mode.
# - Mode A (--check): read-only inspection & access probe; zero mutations.
# - Mode B (repair): Step 3 pre-flight symlink/mount/forbidden-rust checks;
#   Steps 4-6 mutate ONLY --owned-* targets (Rule 2: never host/shared/external),
#   using find -P -xdev + boundary/mountinfo -prune + ! -type l + chown -h
#   (Rule 3: skip child mounts, never follow symlinks).

set -uf

check_only=0
mounts_only=0
mountinfo="/proc/self/mountinfo"
ws_user=""

# Dynamic arrays stored as <prefix>_1 .. <prefix>_N via `eval "arr_${n}=\$2"`,
# preserving spaces, newlines, globs, and leading dashes without expansion.
nv_n=0; bd_n=0; or_n=0; os_n=0; vr_n=0; vo_n=0; fr_n=0; rc_n=0; ns_n=0; ex_n=0

emit2() { printf '%s\0%s\0' "$1" "$2"; }
emit3() { printf '%s\0%s\0%s\0' "$1" "$2" "$3"; }
emit4() { printf '%s\0%s\0%s\0%s\0' "$1" "$2" "$3" "$4"; }
fail_out() { emit4 "FAIL" "$1" "$2" "$3"; exit 1; }

while [ "$#" -gt 0 ]; do
  case "$1" in
    --check) check_only=1; shift ;;
    --mounts-only) mounts_only=1; shift ;;
    --mountinfo) mountinfo=$2; shift 2 ;;
    --user) ws_user=$2; shift 2 ;;
    --named-volume) nv_n=$((nv_n + 1)); eval "nv_${nv_n}=\$2"; shift 2 ;;
    --boundary) bd_n=$((bd_n + 1)); eval "bd_${bd_n}=\$2"; shift 2 ;;
    --owned-recursive) or_n=$((or_n + 1)); eval "or_${or_n}=\$2"; shift 2 ;;
    --owned-shallow) os_n=$((os_n + 1)); eval "os_${os_n}=\$2"; shift 2 ;;
    --verify-required) vr_n=$((vr_n + 1)); eval "vr_${vr_n}=\$2"; shift 2 ;;
    --verify) vo_n=$((vo_n + 1)); eval "vo_${vo_n}=\$2"; shift 2 ;;
    --forbidden-rust) fr_n=$((fr_n + 1)); eval "fr_${fr_n}=\$2"; shift 2 ;;
    --ro-child) rc_n=$((rc_n + 1)); eval "rc_${rc_n}=\$2"; shift 2 ;;
    --nested) ns_n=$((ns_n + 1)); eval "nsp_${ns_n}=\$2"; eval "nsv_${ns_n}=\$3"; shift 3 ;;
    --extra) ex_n=$((ex_n + 1)); eval "ex_${ex_n}=\$2"; shift 2 ;;
    *) fail_out "invalid-arg" "$1" "unknown argument" ;;
  esac
done

# Detect stat format (GNU/BusyBox vs BSD/macOS) and find -execdir support once.
if stat -c '%u %g %a' -- / >/dev/null 2>&1; then stat_gnu=1; else stat_gnu=0; fi
if find -P /dev/null -maxdepth 0 -execdir true {} + >/dev/null 2>&1; then find_execdir=1; else find_execdir=0; fi

stat_meta() {
  if [ "$stat_gnu" -eq 1 ]; then stat -c '%u %g %a' -- "$1" 2>/dev/null
  else stat -f '%u %g %Lp' -- "$1" 2>/dev/null; fi
}

path_is_under() {
  _c=$1 _p=$2
  while [ "$_c" != "/" ] && [ "${_c%/}" != "$_c" ]; do _c=${_c%/}; done
  while [ "$_p" != "/" ] && [ "${_p%/}" != "$_p" ]; do _p=${_p%/}; done
  [ -z "$_p" ] || [ "$_c" = "$_p" ] && return 1
  if [ "$_p" = "/" ]; then case "$_c" in /*) return 0 ;; *) return 1 ;; esac; fi
  case "$_c" in "$_p"/*) return 0 ;; *) return 1 ;; esac
}

encode_mount_path() {
  P="$1" awk 'BEGIN {
    s = ENVIRON["P"]; sub(/\/+$/, "", s); if (s == "") s = "/"
    gsub(/\\/, "\\134", s); gsub(/ /, "\\040", s); gsub(/\t/, "\\011", s); gsub(/\n/, "\\012", s)
    printf "%s\n", s
  }'
}

decode_mount_path() {
  _dmp=$(P="$1" awk 'BEGIN {
    s = ENVIRON["P"]
    gsub(/\\040/, " ", s); gsub(/\\011/, "\t", s); gsub(/\\012/, "\n", s); gsub(/\\134/, "\\", s)
    printf "%sx", s
  }')
  DEC_OUT=${_dmp%x}
}

escape_find_path() {
  _efp=$(P="$1" awk 'BEGIN { s = ENVIRON["P"]; gsub(/[\\*?\[\]]/, "\\\\&", s); printf "%sx", s }')
  EFP_OUT=${_efp%x}
}

classify_mount() {
  ENC=$(encode_mount_path "$1") awk '
    BEGIN { enc = ENVIRON["ENC"]; state = "detached" }
    NF < 5 { next }
    {
      mp = $5; sub(/\/+$/, "", mp); if (mp == "") mp = "/"
      if (mp != enc) next
      sep = 0; for (i = 6; i <= NF; i++) if ($i == "-") { sep = i; break }
      state = (sep > 0 && sep + 2 <= NF && $(sep + 1) != "" && $(sep + 2) != "") ? "mounted" : "unidentified"
    }
    END { print state }
  ' "$mountinfo"
}

mountinfo_child_mounts() {
  [ -r "$mountinfo" ] || return 0
  ENC=$(encode_mount_path "$1") awk '
    BEGIN { enc = ENVIRON["ENC"] }
    NF < 5 { next }
    {
      mp = $5; sub(/\/+$/, "", mp); if (mp == "") mp = "/"
      if (mp == enc) next
      if (enc == "/" ? substr(mp, 1, 1) == "/" : substr(mp, 1, length(enc) + 1) == enc "/") print mp
    }
  ' "$mountinfo"
}

resolve_identity() {
  [ -n "$ws_user" ] || fail_out "identity-failed" "" "workspace user is empty"
  case "$ws_user" in
    *:*)
      uid=${ws_user%:*}
      gid=${ws_user#*:}
      ;;
    *)
      uid=$(id -u -- "$ws_user" 2>/dev/null) || fail_out "identity-failed" "$ws_user" "workspace user \`$ws_user\` is not present"
      gid=$(id -g -- "$ws_user" 2>/dev/null) || fail_out "identity-failed" "$ws_user" "workspace user \`$ws_user\` group is not present"
      ;;
  esac
  case "$uid" in ''|*[!0-9]*) fail_out "identity-failed" "$ws_user" "workspace identity probe returned non-numeric uid \`$uid\`" ;; esac
  case "$gid" in ''|*[!0-9]*) fail_out "identity-failed" "$ws_user" "workspace identity probe returned non-numeric gid \`$gid\`" ;; esac
  emit3 "IDENTITY" "$uid" "$gid"
}

emit_blocked_mounts() {
  _i=1; while [ "$_i" -le "$det_n" ]; do eval "_p=\$det_${_i}"; _i=$((_i + 1)); emit2 "DETACHED" "$_p"; done
  _i=1; while [ "$_i" -le "$unid_n" ]; do eval "_p=\$unid_${_i}"; _i=$((_i + 1)); emit3 "UNIDENTIFIED" "$_p" "mount entry in $mountinfo could not be identified"; done
}

# Phase 1: Mount verification (BEFORE any mkdir, scan, or chown).
det_n=0; unid_n=0
if [ "$nv_n" -gt 0 ]; then
  if [ ! -r "$mountinfo" ] || [ ! -s "$mountinfo" ]; then
    fail_out "mountinfo-error" "$mountinfo" "workspace named-volume mount verification read an empty or unreadable mountinfo"
  fi
  i=1
  while [ "$i" -le "$nv_n" ]; do
    eval "p=\$nv_${i}"; i=$((i + 1))
    case "$(classify_mount "$p")" in
      mounted) ;;
      detached) det_n=$((det_n + 1)); eval "det_${det_n}=\$p" ;;
      *) unid_n=$((unid_n + 1)); eval "unid_${unid_n}=\$p" ;;
    esac
  done
fi

is_blocked_mount() {
  _q=$1
  for _pair in "det $det_n" "unid $unid_n"; do
    set -- $_pair; _pfx=$1 _cnt=$2 _bi=1
    while [ "$_bi" -le "$_cnt" ]; do
      eval "_bm=\$${_pfx}_${_bi}"; _bi=$((_bi + 1))
      if [ "$_q" = "$_bm" ] || path_is_under "$_q" "$_bm"; then return 0; fi
    done
  done
  return 1
}

if [ "$mounts_only" -eq 1 ]; then
  if [ "$det_n" -gt 0 ] || [ "$unid_n" -gt 0 ]; then
    [ -n "$ws_user" ] && resolve_identity
    emit_blocked_mounts; exit 1
  fi
  printf 'OK\0'; exit 0
fi

if [ "$check_only" -eq 0 ] && { [ "$det_n" -gt 0 ] || [ "$unid_n" -gt 0 ]; }; then
  resolve_identity; emit_blocked_mounts; exit 1
fi

# Phase 2: Resolve workspace identity & privilege-drop mechanism.
resolve_identity
if [ "$check_only" -eq 0 ] && [ "$uid" = "0" ]; then
  fail_out "root-uid" "$ws_user" "workspace user \`$ws_user\` resolved to uid 0; refusing to treat root as the declared workspace identity"
fi

PROBE_SUBSCRIPT='
while [ "$#" -ge 2 ]; do
  p=$1; lock=$2; shift 2
  if [ -L "$p" ]; then printf "symlink\n"
  elif [ ! -e "$p" ]; then printf "missing\n"
  elif [ ! -r "$p" ] || [ ! -w "$p" ]; then printf "unwritable\n"
  elif [ "$lock" = yes ]; then
    probe="${p%/}/.effigy-write-probe-$$"
    if touch -- "$probe" 2>/dev/null && rm -f -- "$probe" 2>/dev/null; then printf "ready\n"; else printf "lock-failed\n"; fi
  else printf "ready\n"; fi
done
'

priv_mode=""; su_user=""
if [ "$(id -u)" = "$uid" ]; then priv_mode="direct"
elif command -v setpriv >/dev/null 2>&1 && setpriv --reuid "$uid" --regid "$gid" --clear-groups true 2>/dev/null; then priv_mode="setpriv"
elif command -v chroot >/dev/null 2>&1 && chroot --userspec="$uid:$gid" / true 2>/dev/null; then priv_mode="chroot"
elif command -v su >/dev/null 2>&1; then
  su_user="$ws_user"
  case "$su_user" in *[!0-9]*) ;; *) su_user=$(awk -F: -v u="$uid" '$3 == u { print $1; exit }' /etc/passwd 2>/dev/null) ;; esac
  [ -n "$su_user" ] && su -s /bin/sh "$su_user" -c true 2>/dev/null && priv_mode="su"
fi

require_priv_mode() {
  [ -n "$priv_mode" ] || fail_out "privdrop-failed" "$ws_user" "cannot drop privileges to uid=$uid gid=$gid"
}

run_access_probe() {
  case "$priv_mode" in
    direct) sh -c "$PROBE_SUBSCRIPT" effigy-probe "$@" ;;
    setpriv) setpriv --reuid "$uid" --regid "$gid" --clear-groups sh -c "$PROBE_SUBSCRIPT" effigy-probe "$@" ;;
    chroot) chroot --userspec="$uid:$gid" / sh -c "$PROBE_SUBSCRIPT" effigy-probe "$@" ;;
    su) su -s /bin/sh "$su_user" -c "$PROBE_SUBSCRIPT" -- effigy-probe "$@" ;;
    *) return 1 ;;
  esac
}

# Mode A: --check (read-only doctor / verification mode). Changes nothing.
if [ "$check_only" -eq 1 ]; then
  chk_n=0
  add_chk() {
    is_blocked_mount "$1" && return 0
    _ci=1; while [ "$_ci" -le "$chk_n" ]; do eval "_ce=\$chk_${_ci}"; _ci=$((_ci + 1)); [ "$_ce" = "$1" ] && return 0; done
    chk_n=$((chk_n + 1)); eval "chk_${chk_n}=\$1"
  }
  for _pair in "or $or_n" "os $os_n" "vr $vr_n" "vo $vo_n" "fr $fr_n" "ex $ex_n"; do
    set -- $_pair; _pfx=$1 _cnt=$2 _i=1
    while [ "$_i" -le "$_cnt" ]; do eval "_p=\$${_pfx}_${_i}"; _i=$((_i + 1)); add_chk "$_p"; done
  done

  probe_check_path() {
    _cp=$1 _had=0
    if [ -L "$_cp" ]; then emit3 "FINDING" "symlink" "$_cp"; return 1; fi
    [ -e "$_cp" ] || return 0
    _meta=$(stat_meta "$_cp") || fail_out "stat-failed" "$_cp" "failed to stat \`$_cp\`"
    set -- $_meta; _puid=$1 _pgid=$2
    require_priv_mode
    _acc=$(run_access_probe "$_cp" no) || fail_out "access-failed" "$_cp" "access probe failed"
    [ "$_acc" = "unwritable" ] && { emit3 "FINDING" "unwritable" "$_cp"; _had=1; }
    if [ "$_puid" != "$uid" ] || [ "$_pgid" != "$gid" ]; then emit3 "FINDING" "unowned" "$_cp"; _had=1; fi
    return "$_had"
  }

  clean_n=0; i=1
  while [ "$i" -le "$chk_n" ]; do
    eval "p=\$chk_${i}"; i=$((i + 1))
    if probe_check_path "$p"; then clean_n=$((clean_n + 1)); eval "clean_${clean_n}=\$p"; fi
  done

  ci=1
  while [ "$ci" -le "$clean_n" ]; do
    eval "parent=\$clean_${ci}"; ci=$((ci + 1)); ni=1
    while [ "$ni" -le "$ns_n" ]; do
      eval "np=\$nsp_${ni}"; eval "nv=\$nsv_${ni}"; ni=$((ni + 1))
      if [ "$np" = "$parent" ] && ! is_blocked_mount "$nv"; then
        probe_check_path "$nv" || break
      fi
    done
  done
  emit_blocked_mounts; printf 'OK\0'; exit 0
fi

# Mode B: Repair mode (default).
pr_n=0
add_probe() {
  _pi=1; while [ "$_pi" -le "$pr_n" ]; do eval "_pe=\$prp_${_pi}"; _pi=$((_pi + 1)); [ "$_pe" = "$1" ] && return 0; done
  pr_n=$((pr_n + 1)); eval "prp_${pr_n}=\$1"; eval "pro_${pr_n}=\$2"; eval "prr_${pr_n}=\$3"
}
add_nested_for() {
  _ni=1
  while [ "$_ni" -le "$ns_n" ]; do
    eval "_np=\$nsp_${_ni}"; eval "_nv=\$nsv_${_ni}"; _ni=$((_ni + 1))
    [ "$_np" = "$1" ] && add_probe "$_nv" "$2" 0
  done
}
for _spec in "or $or_n 1 1" "os $os_n 1 1" "vr $vr_n 0 1" "vo $vo_n 0 0" "fr $fr_n 0 0"; do
  set -- $_spec; _pfx=$1 _cnt=$2 _own=$3 _req=$4 _i=1
  while [ "$_i" -le "$_cnt" ]; do eval "_p=\$${_pfx}_${_i}"; _i=$((_i + 1)); add_probe "$_p" "$_own" "$_req"; add_nested_for "$_p" "$_own"; done
done

# Step 3: Pre-flight checks (no mutations yet).
check_no_symlinks() {
  _label=$1
  for _pair in "prp $pr_n" "rc $rc_n"; do
    set -- $_pair; _pfx=$1 _cnt=$2 _si=1
    while [ "$_si" -le "$_cnt" ]; do
      eval "_sp=\$${_pfx}_${_si}"; _si=$((_si + 1))
      [ -L "$_sp" ] && fail_out "symlink" "$_sp" "$_label"
    done
  done
}
check_no_symlinks "refusing to follow symlink"

for _pair in "vr $vr_n" "rc $rc_n"; do
  set -- $_pair; _pfx=$1 _cnt=$2 _i=1
  while [ "$_i" -le "$_cnt" ]; do
    eval "_p=\$${_pfx}_${_i}"; _i=$((_i + 1))
    [ -e "$_p" ] || fail_out "missing-mount" "$_p" "declared child mount is missing"
  done
done
for _pair in "or $or_n" "os $os_n"; do
  set -- $_pair; _pfx=$1 _cnt=$2 _i=1
  while [ "$_i" -le "$_cnt" ]; do
    eval "_p=\$${_pfx}_${_i}"; _i=$((_i + 1))
    [ -e "$_p" ] && [ ! -d "$_p" ] && fail_out "not-dir" "$_p" "disposable path is not a directory"
  done
done
if [ "$fr_n" -gt 0 ]; then
  eval "p=\$fr_1"
  fail_out "forbidden-rust" "$p" "declared rust build/cache path is a foreign, shared, or read-only mount"
fi

# Step 4: Create missing owned directories ONLY.
made_any=0
for _pair in "or $or_n" "os $os_n"; do
  set -- $_pair; _pfx=$1 _cnt=$2 _i=1
  while [ "$_i" -le "$_cnt" ]; do
    eval "_p=\$${_pfx}_${_i}"; _i=$((_i + 1))
    if [ ! -e "$_p" ]; then
      mkdir -p -- "$_p" 2>/dev/null || fail_out "mkdir-failed" "$_p" "failed to create owned workspace path"
      made_any=1
    fi
  done
done
[ "$made_any" -eq 1 ] && check_no_symlinks "refusing to follow symlink"

# Step 5: Repair ownership on owned targets ONLY (pruning child mounts, no symlinks).
run_find_scope() {
  _action=$1 _scope=$2 _fp=$2
  case "$_fp" in /*|./*) ;; *) _fp="./$_fp" ;; esac
  set -- -P "$_fp" -xdev
  _bi=1
  while [ "$_bi" -le "$bd_n" ]; do
    eval "_b=\$bd_${_bi}"; _bi=$((_bi + 1))
    if path_is_under "$_b" "$_scope"; then
      _fb=$_b
      case "$_scope" in /*|./*) ;; *) case "$_fb" in /*|./*) ;; *) _fb="./$_fb" ;; esac ;; esac
      escape_find_path "$_fb"; set -- "$@" "(" -path "$EFP_OUT" -prune ")" -o
    fi
  done
  _mchildren=$(mountinfo_child_mounts "$_scope")
  if [ -n "$_mchildren" ]; then
    _old_ifs=$IFS; IFS='
'
    for _mc in $_mchildren; do
      decode_mount_path "$_mc"; escape_find_path "$DEC_OUT"
      set -- "$@" "(" -path "$EFP_OUT" -prune ")" -o
    done
    IFS=$_old_ifs
  fi
  if [ "$_action" = "first" ]; then
    find "$@" ! -type l ! "(" -user "$uid" -a -group "$gid" ")" -print -quit
  elif [ "$find_execdir" -eq 1 ]; then
    find "$@" ! -type l ! "(" -user "$uid" -a -group "$gid" ")" -execdir chown -h "$uid:$gid" -- {} +
  else
    find "$@" ! -type l ! "(" -user "$uid" -a -group "$gid" ")" -exec chown -h "$uid:$gid" -- {} +
  fi
}

repaired_any=0; i=1
while [ "$i" -le "$or_n" ]; do
  eval "p=\$or_${i}"; i=$((i + 1))
  [ -L "$p" ] && fail_out "symlink" "$p" "refusing to follow symlink"
  [ -e "$p" ] || continue
  first=$(run_find_scope first "$p") || fail_out "chown-failed" "$p" "ownership scan failed"
  if [ -n "$first" ]; then
    repaired_any=1
    _err=$(run_find_scope chown "$p" 2>&1 >/dev/null) || fail_out "chown-failed" "$p" "${_err:-bulk chown failed}"
    if [ -L "$p" ] || [ ! -e "$p" ]; then fail_out "changed-identity" "$p" "path changed identity during ownership repair"; fi
    rem=$(run_find_scope first "$p") || fail_out "chown-failed" "$p" "post-repair ownership scan failed"
    [ -n "$rem" ] && fail_out "unowned-remains" "$p" "$rem"
  fi
done

i=1
while [ "$i" -le "$os_n" ]; do
  eval "p=\$os_${i}"; i=$((i + 1))
  [ -L "$p" ] && fail_out "symlink" "$p" "refusing to follow symlink"
  [ -e "$p" ] || continue
  _meta=$(stat_meta "$p") || fail_out "chown-failed" "$p" "failed to stat shallow target"
  set -- $_meta
  if [ "$1" != "$uid" ] || [ "$2" != "$gid" ]; then
    repaired_any=1
    chown -h "$uid:$gid" -- "$p" 2>/dev/null || fail_out "chown-failed" "$p" "shallow chown failed"
  fi
done
[ "$repaired_any" -eq 1 ] && check_no_symlinks "refusing to follow symlink after repair"

# Step 6: Access probe as numeric uid:gid, with owner-write chmod retry ONLY for owned targets.
ap_n=0; set --; i=1
while [ "$i" -le "$pr_n" ]; do
  eval "p=\$prp_${i}"; eval "owned=\$pro_${i}"; eval "req=\$prr_${i}"; i=$((i + 1))
  [ -e "$p" ] || [ -L "$p" ] || continue
  is_dir=0; [ -d "$p" ] && [ ! -L "$p" ] && is_dir=1
  need_lock=no; [ "$is_dir" -eq 1 ] && [ "$owned" -eq 1 ] && need_lock=yes
  ap_n=$((ap_n + 1))
  eval "app_${ap_n}=\$p"; eval "apo_${ap_n}=\$owned"; eval "apr_${ap_n}=\$req"; eval "apd_${ap_n}=\$is_dir"
  set -- "$@" "$p" "$need_lock"
done

if [ "$ap_n" -gt 0 ]; then
  require_priv_mode
  acc_out=$(run_access_probe "$@") || fail_out "access-failed" "" "numeric-user access probe failed"
  cm_n=0; ai=0; _old_ifs=$IFS; IFS='
'
  for res in $acc_out; do
    ai=$((ai + 1))
    eval "p=\$app_${ai}"; eval "owned=\$apo_${ai}"; eval "req=\$apr_${ai}"; eval "is_dir=\$apd_${ai}"
    case "$res" in
      ready) ;;
      symlink) fail_out "symlink" "$p" "refusing to follow symlink during access verification" ;;
      missing) [ "$req" -eq 1 ] && fail_out "missing-after-prep" "$p" "declared workspace mount path is missing after preparation" ;;
      lock-failed) fail_out "lock-failed" "$p" "cannot create a lock" ;;
      unwritable)
        if [ "$owned" -eq 1 ]; then cm_n=$((cm_n + 1)); eval "cmp_${cm_n}=\$p"; eval "cmd_${cm_n}=\$is_dir"
        else fail_out "unwritable" "$p" "cannot read/write"; fi ;;
      *) fail_out "access-failed" "$p" "invalid access probe record: $res" ;;
    esac
  done
  IFS=$_old_ifs
  [ "$ai" -ne "$ap_n" ] && fail_out "access-failed" "" "numeric-user access probe returned $ai records for $ap_n paths"

  if [ "$cm_n" -gt 0 ]; then
    set --; ci=1
    while [ "$ci" -le "$cm_n" ]; do
      eval "p=\$cmp_${ci}"; eval "is_dir=\$cmd_${ci}"; ci=$((ci + 1))
      mode=u+w; [ "$is_dir" -eq 1 ] && mode=u+wx
      chmod -- "$mode" "$p" 2>/dev/null || fail_out "chmod-failed" "$p" "failed to restore owner write"
      need_lock=no; [ "$is_dir" -eq 1 ] && need_lock=yes
      set -- "$@" "$p" "$need_lock"
    done
    re_out=$(run_access_probe "$@") || fail_out "access-failed" "" "post-chmod numeric-user access probe failed"
    ci=0; _old_ifs=$IFS; IFS='
'
    for res in $re_out; do
      ci=$((ci + 1)); eval "p=\$cmp_${ci}"
      [ "$res" != "ready" ] && fail_out "still-unwritable" "$p" "still cannot use path after owner-write repair"
    done
    IFS=$_old_ifs
    [ "$ci" -ne "$cm_n" ] && fail_out "access-failed" "" "post-chmod numeric-user access probe returned $ci records for $cm_n paths"
  fi
fi

printf 'OK\0'
exit 0
