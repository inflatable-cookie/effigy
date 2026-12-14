use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{git, EFFIGY};

/// One fake Docker project's live service rows: (service, full id, published
/// container ports).
pub(crate) type ServiceRows<'a> = (&'a String, Vec<(&'static str, &'static str, Vec<u16>)>);

/// The checkout-shaped private host whose build is this run's Effigy, with the
/// Linux guest artifact and the producer-shaped receipt that authenticates it.
///
/// The workspace handoff takes the guest artifact from the co-located guest
/// directory beside the local host binary (`<host_binary.parent()>/guest/<triple>/effigy`);
/// it refuses to substitute the published release for a local build (effigy#701).
/// A hard link (a copy when the volumes differ) at `<root>/target/debug/effigy`
/// makes this run's own build look like a local build output, so provenance is
/// genuine and nothing is downloaded. The artifact bytes are never executed -
/// the private guest adapter stands in for the guest - and its receipt carries
/// the fields the guest verifier reads (`release_triple`, `sha256`,
/// `build_kind=local-install`).
pub(crate) struct LocalEffigyHost {
    pub(crate) binary: PathBuf,
    pub(crate) artifact: PathBuf,
}

pub(crate) const LOCAL_GUEST_TARGET: &str = "x86_64-unknown-linux-gnu";
pub(crate) const LOCAL_GUEST_BYTES: &[u8] = b"private local guest artifact, never executed\n";

pub(crate) fn seed_local_effigy_host(fixture: &Path) -> LocalEffigyHost {
    use sha2::{Digest, Sha256};

    let root = fixture.join("effigy-local-host");
    fs::create_dir_all(root.join("target/debug")).expect("local host build directory");
    let binary = root.join("target/debug/effigy");
    if fs::hard_link(EFFIGY, &binary).is_err() {
        // Separate volumes cannot share an inode; a copy is the same build.
        fs::copy(EFFIGY, &binary).expect("copy this run's Effigy build into the private host");
    }

    let artifact = root
        .join("target/debug/guest")
        .join(LOCAL_GUEST_TARGET)
        .join("effigy");
    fs::create_dir_all(artifact.parent().expect("private artifact parent"))
        .expect("private local artifact directory");
    let digest = Sha256::digest(LOCAL_GUEST_BYTES)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    fs::write(&artifact, LOCAL_GUEST_BYTES).expect("private local guest artifact");
    fs::write(
        artifact.with_extension("active-version"),
        effigy_core::build_info::active_version(),
    )
    .expect("local artifact version");
    fs::write(
        artifact.with_extension("receipt"),
        format!(
            "release_triple={LOCAL_GUEST_TARGET}\nsha256={digest}\nbuild_kind=local-install\n",
        ),
    )
    .expect("local artifact producer receipt");
    LocalEffigyHost { binary, artifact }
}

/// A private guest store for the scoped handover cases. Preparation
/// publishes real context bytes and verifies their digests; the fake never
/// executes the guest artifact or writes to host paths named by guest scripts.
///
/// The artifact it is handed is [`seed_local_effigy_host`]'s: a local
/// development host's own build, never the published release. This fixture used
/// to seed a release-shaped cache and force `download`; a local Effigy build
/// refusing that substitute is product truth (effigy#701), so the fixture
/// acquires the artifact from a private local checkout instead.
pub(crate) fn write_switch_fake_guest(root: &Path) -> PathBuf {
    let adapter = root.join("guest-adapter.py");
    fs::create_dir(root.join("guest")).expect("private guest store");
    fs::write(
        &adapter,
        include_str!("../../fixtures/workspace-publication-docker.py"),
    )
    .expect("write private guest adapter");
    adapter
}

/// The `workspace-app` bundle declares pinned sibling sources. Seed their
/// working copies, as a consumer of that bundle has them, so the fixture never
/// clones a repository: these proofs are about managed listeners, and a private
/// fixture must not need network or credentials to reach them.
/// `prepare_pinned_sources` inspects an existing checkout and reports drift
/// instead of cloning it.
pub(crate) fn seed_bundle_pinned_sources(fixture: &Path) {
    for (name, origin) in [
        ("platform", "git@github.com:example/platform.git"),
        ("poodle", "git@github.com:inflatable-cookie/poodle.git"),
    ] {
        let path = fixture.join(name);
        fs::create_dir_all(&path).expect("pinned source directory");
        git(&path, &["init", "--initial-branch=main"]);
        git(&path, &["config", "user.name", "Pinned Source Fixture"]);
        git(
            &path,
            &["config", "user.email", "pinned-source@example.invalid"],
        );
        fs::write(
            path.join("README.md"),
            format!("{name} fixture pinned source\n"),
        )
        .expect("pinned source content");
        git(&path, &["add", "README.md"]);
        git(&path, &["commit", "-m", "fixture pinned source"]);
        git(&path, &["remote", "add", "origin", origin]);
    }
}

/// Seed owned `ps-<project>.txt` and `inspect-<container>.json` rows for the
/// bundle-driven `stack` / `hybrid` switch fixtures.
pub(crate) fn seed_bundle_docker_state(
    state: &Path,
    checkout: &Path,
    scope_token: &str,
    stack_project: &String,
    hybrid_project: &String,
) {
    let workspace = (
        "workspace",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        vec![41001, 41002, 41003],
    );
    let postgres = (
        "postgres",
        "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
        vec![5432],
    );
    let silo = (
        "silo",
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        vec![9000, 9001],
    );
    let dbgate = (
        "dbgate",
        "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
        vec![3000],
    );
    let mailpit = (
        "mailpit",
        "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd",
        vec![1025, 8025],
    );
    let project_services: [ServiceRows; 2] = [
        (
            stack_project,
            vec![workspace.clone(), postgres, silo, dbgate, mailpit],
        ),
        (hybrid_project, vec![workspace]),
    ];
    for (project, services) in project_services {
        let mut ps_rows = String::new();
        for (service, id, ports) in services {
            let container = format!("{project}-{service}-1");
            let bindings = ports
                .iter()
                .map(|port| format!("127.0.0.1:{port}->{port}/tcp"))
                .collect::<Vec<_>>()
                .join(", ");
            ps_rows.push_str(&format!(
                "{container}\tUp 1 minute\t{bindings}\t{project}\t{}\t{service}\tFalse\n",
                checkout.display()
            ));
            let inspect_ports = ports
                .iter()
                .map(|port| {
                    (
                        format!("{port}/tcp"),
                        serde_json::json!([{"HostIp": "127.0.0.1", "HostPort": port.to_string()}]),
                    )
                })
                .collect::<serde_json::Map<String, Value>>();
            let labels = serde_json::json!({
                "com.docker.compose.project": project,
                "com.docker.compose.service": service,
                "com.docker.compose.oneoff": "False",
                "com.effigy.checkout": checkout,
                "com.effigy.scope": scope_token,
            });
            let proof = serde_json::json!([{
                "Id": id,
                "Name": format!("/{container}"),
                "State": {"Status": "running", "Running": true},
                "Config": {"Labels": labels},
                "NetworkSettings": {"Ports": inspect_ports},
            }]);
            fs::write(
                state.join(format!("inspect-{container}.json")),
                serde_json::to_vec(&proof).expect("proof json"),
            )
            .expect("write owned proof");
        }
        fs::write(state.join(format!("ps-{project}.txt")), ps_rows).expect("write ps rows");
    }
}

pub(crate) fn write_fake_docker(path: &Path) {
    fs::write(
        path,
        r#"#!/bin/sh
set -eu
printf '%s\n' "$*" >> "$FAKE_DOCKER_LOG"
if [ -n "${FAKE_DYNAMIC_PROOF-}" ] && [ -f "$FAKE_DYNAMIC_PROOF" ]; then
  FAKE_OWNED_CONTAINER=$(cat "$FAKE_DYNAMIC_PROOF")
fi
# The environment view's own reads prefix the backend's global `--context`
# before the subcommand; a fixture dispatches on what follows it.
if [ "${1-}" = --context ]; then shift 2; fi
if [ "${1-}" = container ] && [ "${2-}" = inspect ]; then shift 2; set -- inspect "$@"; fi
if [ "${1-}" = ps ]; then
  [ -f "${FAKE_OWNED_ACTIVE-}" ] || exit 0
  # Shell field extraction, not a Python heredoc: these branches answer
  # Effigy's polling reads, and an interpreter start per read dominated the
  # scoped-listener proof's wall time (effigy#1290). The proof JSON is
  # fixture-written on one line with each key present exactly once.
  json_field() { printf '%s' "$FAKE_OWNED_CONTAINER" | sed -n "s/.*\"$1\"[[:space:]]*:[[:space:]]*\"\([^\"]*\)\".*/\1/p"; }
  owned_name=$(json_field Name)
  owned_project=$(json_field com.docker.compose.project)
  owned_checkout=$(json_field com.effigy.checkout)
  owned_service=$(json_field com.docker.compose.service)
  [ -n "$owned_project" ] || exit 1
  printf '%s\tUp 1 minute\t\t%s\t%s\t%s\tFalse\n' "${owned_name#/}" "$owned_project" "$owned_checkout" "$owned_service"
elif [ "${1-}" = inspect ]; then
  [ -f "${FAKE_OWNED_ACTIVE-}" ] || exit 1
  json_field() { printf '%s' "$FAKE_OWNED_CONTAINER" | sed -n "s/.*\"$1\"[[:space:]]*:[[:space:]]*\"\([^\"]*\)\".*/\1/p"; }
  owned_id=$(json_field Id)
  owned_name=$(json_field Name)
  owned_name=${owned_name#/}
  [ -n "$owned_id" ] || exit 1
  [ "${2-}" = "$owned_id" ] || [ "${2-}" = "$owned_name" ] || exit 1
  printf '[%s]\n' "$FAKE_OWNED_CONTAINER"
elif [ "${1-}" = exec ]; then
  shift
  while [ "$#" -gt 0 ]; do
    case "$1" in
      -i|-t|--tty=false) shift ;;
      -w|-e|-u|--user|--env|--workdir) shift 2 ;;
      *) break ;;
    esac
  done
  [ "${1-}" = aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa ] || exit 96
  for arg in "$@"; do
    case "$arg" in
      *patch_alias*)
        printf '%s\n' "$arg" | awk -F"'" '/^[[:space:]]*patch_alias / { printf "written\t%s\t%s\n", $2, $4 }'
        ;;
    esac
  done
elif [ "${1-}" = compose ]; then
  shift
  # The detached bring-up pins the project directory to the rendered Compose
  # directory, so a value-taking long option is two tokens; a bare `--*` shift
  # would strand its value here and never reach the `up` case.
  while [ "$#" -gt 0 ]; do
    case "$1" in
      -p|--project-name) project=$2; shift 2 ;;
      -f|--file|--project-directory|--env-file|--profile) shift 2 ;;
      --*) shift ;;
      *) break ;;
    esac
  done
  case "${1-}" in
    up)
      if [ -n "${FAKE_DYNAMIC_PROOF-}" ]; then
        python3 - "$FAKE_DYNAMIC_PROOF" "$project" "$FAKE_CHECKOUT" "$FAKE_SCOPE_FILE" <<'PYDYNAMIC'
import json,sys
path,project,checkout,scope = sys.argv[1:]
labels = {'com.docker.compose.project': project, 'com.docker.compose.service': 'app', 'com.docker.compose.oneoff': 'False', 'com.effigy.checkout': checkout}
with open(scope) as token: labels['com.effigy.scope'] = token.read().strip()
with open(path, 'w') as out: json.dump({'Id':'a'*64, 'Name':'/'+project+'-app-1', 'State':{'Status':'running','Running':True}, 'Config':{'Labels':labels}, 'NetworkSettings':{'Ports':{}}}, out)
PYDYNAMIC
      fi
      : > "$FAKE_OWNED_ACTIVE" ;;
    down) rm -f "$FAKE_OWNED_ACTIVE" ;;
    ps) printf '[]\n' ;;
    exec)
      if [ "${FAKE_WORKSPACE_PERMISSION_PROOF-}" = 1 ]; then
        shift
        args="$*"
        case "$args" in
          *effigy-named-volume-mounts*)
            record=0
            for arg in "$@"; do
              if [ "$arg" = effigy-named-volume-mounts ]; then record=1; continue; fi
              if [ "$record" -eq 1 ]; then printf "1 0 0:1 / %s rw - ext4 /dev/vdb rw\n" "$arg"; fi
            done
            ;;
          *effigy-perm-inspect-batch*)
            record=0
            for arg in "$@"; do
              if [ "$arg" = effigy-perm-inspect-batch ]; then record=1; continue; fi
              if [ "$record" -eq 1 ]; then printf "dir 501 20 755\n"; fi
            done
            ;;
          *effigy-perm-find-batch*)
            record=0; skip=2
            for arg in "$@"; do
              if [ "$arg" = effigy-perm-find-batch ]; then record=1; continue; fi
              if [ "$record" -eq 1 ]; then
                if [ "$skip" -gt 0 ]; then skip=$((skip - 1)); else printf "clean\n"; fi
              fi
            done
            ;;
          *effigy-perm-access-batch*)
            record=0; directory=0
            for arg in "$@"; do
              if [ "$arg" = effigy-perm-access-batch ]; then record=1; continue; fi
              if [ "$record" -eq 1 ]; then
                if [ "$directory" -eq 0 ]; then directory=1; else printf "ready\n"; directory=0; fi
              fi
            done
            ;;
          *effigy-workspace-identity*|*"id -u"*) printf "501\n20\n" ;;
        esac
      fi
      ;;
  esac
fi
exit 0
"#,
    )
    .expect("write disposable Docker command adapter");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .expect("make fake Docker executable");
    }
}

/// A Docker adapter whose one service reports `starting` until the test writes
/// the `FAKE_HEALTHY` marker, then `healthy`. Everything else mirrors
/// `write_fake_docker`, so a real `container up` reaches the service readiness
/// wait and stays there until the service itself says it is ready.
pub(crate) fn write_slow_health_fake_docker(path: &Path) {
    fs::write(
        path,
        r#"#!/bin/sh
set -eu
printf '%s\n' "$*" >> "$FAKE_DOCKER_LOG"
# The environment view's own reads prefix the backend's global `--context`
# before the subcommand; a fixture dispatches on what follows it.
if [ "${1-}" = --context ]; then shift 2; fi
if [ "${1-}" = container ] && [ "${2-}" = inspect ]; then shift 2; set -- inspect "$@"; fi
if [ "${1-}" = ps ]; then
  [ -f "${FAKE_OWNED_ACTIVE-}" ] || exit 0
  python3 - "$FAKE_OWNED_CONTAINER" <<'PYOWNED'
import json,sys
r=json.loads(sys.argv[1]); p=r['Config']['Labels']
print(r['Name'].lstrip('/')+'\tUp 1 minute\t\t'+p['com.docker.compose.project']+'\t'+p['com.effigy.checkout']+'\t'+p['com.docker.compose.service']+'\tFalse')
PYOWNED
elif [ "${1-}" = inspect ]; then
  [ -f "${FAKE_OWNED_ACTIVE-}" ] || exit 1
  python3 - "$FAKE_OWNED_CONTAINER" "${2-}" "${FAKE_HEALTHY-}" <<'PYOWNED'
import json,os,sys
r=json.loads(sys.argv[1])
if sys.argv[2] not in [r['Id'],r['Name'].lstrip('/')]: sys.exit(1)
state=dict(r.get('State') or {})
healthy=bool(sys.argv[3]) and os.path.exists(sys.argv[3])
state['Health']={'Status':'healthy' if healthy else 'starting','FailingStreak':0,'Log':[]}
r['State']=state
print(json.dumps([r]))
PYOWNED
elif [ "${1-}" = exec ]; then
  shift
  while [ "$#" -gt 0 ]; do
    case "$1" in
      -i|-t|--tty=false) shift ;;
      -w|-e|-u|--user|--env|--workdir) shift 2 ;;
      *) break ;;
    esac
  done
  [ "${1-}" = aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa ] || exit 96
  for arg in "$@"; do
    case "$arg" in
      *patch_alias*)
        printf '%s\n' "$arg" | awk -F"'" '/^[[:space:]]*patch_alias / { printf "written\t%s\t%s\n", $2, $4 }'
        ;;
    esac
  done
elif [ "${1-}" = compose ]; then
  shift
  # The detached bring-up pins the project directory to the rendered Compose
  # directory, so a value-taking long option is two tokens; a bare `--*` shift
  # would strand its value here and never reach the `up` case.
  while [ "$#" -gt 0 ]; do
    case "$1" in
      -f|-p|--file|--project-name|--project-directory|--env-file|--profile) shift 2 ;;
      --*) shift ;;
      *) break ;;
    esac
  done
  case "${1-}" in
    up) : > "$FAKE_OWNED_ACTIVE" ;;
    down) rm -f "$FAKE_OWNED_ACTIVE" ;;
    ps) printf '[]\n' ;;
    exec)
      shift
      # Compose exec tail: `exec -T [-u USER] [-w DIR] [-e VAR] <service>
      # sh -c <script> <marker> [...]`. The workspace permission preparation
      # that `container up` runs answers marker-driven batches; everything else
      # stays silent success.
      args="$*"
      case "$args" in
        *effigy-named-volume-mounts*)
          record=0
          for arg in "$@"; do
            if [ "$arg" = effigy-named-volume-mounts ]; then record=1; continue; fi
            if [ "$record" -eq 1 ]; then printf "1 0 0:1 / %s rw - ext4 /dev/vdb rw\n" "$arg"; fi
          done
          ;;
        *effigy-perm-inspect-batch*)
          record=0
          for arg in "$@"; do
            if [ "$arg" = effigy-perm-inspect-batch ]; then record=1; continue; fi
            if [ "$record" -eq 1 ]; then
              case "$arg" in
                */.cargo-build-lock) printf "file 501 20 644\n" ;;
                *) printf "dir 501 20 755\n" ;;
              esac
            fi
          done
          ;;
        *effigy-perm-find-batch*)
          record=0; skip=2
          for arg in "$@"; do
            if [ "$arg" = effigy-perm-find-batch ]; then record=1; continue; fi
            if [ "$record" -eq 1 ]; then
              if [ "$skip" -gt 0 ]; then skip=$((skip - 1)); else printf "clean\n"; fi
            fi
          done
          ;;
        *effigy-perm-access-batch*)
          record=0; directory=0
          for arg in "$@"; do
            if [ "$arg" = effigy-perm-access-batch ]; then record=1; continue; fi
            if [ "$record" -eq 1 ]; then
              if [ "$directory" -eq 0 ]; then directory=1; else printf "ready\n"; directory=0; fi
            fi
          done
          ;;
      esac
      ;;
  esac
fi
exit 0
"#,
    )
    .expect("write slow-health Docker command adapter");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .expect("make slow-health fake Docker executable");
    }
}

/// A per-project fake Docker adapter: each environment's containers are live
/// only while its `active-<project>` marker exists, `compose up`/`down`
/// maintain the markers, and `ps` reports the project's owned container with a
/// published loopback port for gateway route readiness.
pub(crate) fn write_switch_fake_docker(path: &Path) {
    fs::write(
        path,
        r#"#!/bin/sh
set -eu
printf '%s\n' "$*" >> "$FAKE_DOCKER_LOG"
# The environment view's own reads prefix the backend's global `--context`
# before the subcommand; a fixture dispatches on what follows it.
if [ "${1-}" = --context ]; then shift 2; fi
if [ "${1-}" = container ] && [ "${2-}" = inspect ]; then shift 2; set -- inspect "$@"; fi
state="$FAKE_OWNED_STATE"
project_from_filters() {
  requested=""
  for arg in "$@"; do
    case "$arg" in
      label=com.docker.compose.project=*) requested="${arg#label=com.docker.compose.project=}" ;;
    esac
  done
  printf '%s' "$requested"
}
if [ "${1-}" = ps ]; then
  requested=$(project_from_filters "$@")
  if [ -n "${MATRIX_EXEC:-}" ]; then
    perl "$MATRIX_ADAPTER" ps "$@"
    exit $?
  fi
  if [ -n "$requested" ] && [ -f "$state/active-$requested" ]; then
    case "$*" in
        *"--format {{.ID}}"*) perl - "$state" "$requested" <<'LABELS'
use JSON::PP;
my ($state,$project)=@ARGV;
open my $fh,'<',"$state/ps-$project.txt" or exit 1;
my @lines=<$fh>;
close $fh;
for my $line (@lines){
 my ($name)=split(/\t/,$line,-1);
 open my $pf,'<',"$state/inspect-$name.json" or exit 1;
 my $proof=do{local $/; JSON::PP->new->decode(<$pf>)}->[0];
 print $proof->{Id},"\n";
}
LABELS
          ;;
        *"{{.ID}}"*) perl - "$state" "$requested" "$*" <<'LABELS'
use JSON::PP;
my ($state,$project,$args)=@ARGV;
my $service;
for my $a (split(/ /,$args)){
 $service=$1 if $a =~ /^label=com\.docker\.compose\.service=(.*)\z/;
}
open my $fh,'<',"$state/ps-$project.txt" or exit 1;
my @lines=<$fh>;
close $fh;
for my $line (@lines){
 chomp $line;
 my ($name,$status,$ports,$rowproject,$wd,$svc,$oneoff)=split(/\t/,$line,-1);
 next if $service && $service ne $svc;
 open my $pf,'<',"$state/inspect-$name.json" or exit 1;
 my $proof=do{local $/; JSON::PP->new->decode(<$pf>)}->[0];
 close $pf;
 my $labels=$proof->{Config}{Labels};
 my $ident=$proof->{Id};
 my @values=index($args,'{{.Status}}')>=0
  ? ($ident,$status,$labels->{'com.docker.compose.oneoff'} // '',$labels->{'com.docker.compose.project.working_dir'} // '',$labels->{'com.effigy.checkout'} // '',$labels->{'com.effigy.scope'} // '')
  : ($ident,$rowproject,$labels->{'com.docker.compose.project.working_dir'} // '',$labels->{'com.effigy.checkout'} // '',$labels->{'com.effigy.scope'} // '');
 print join("\t",@values),"\n";
}
LABELS
          ;;
        *) cat "$state/ps-$requested.txt" ;;
    esac
  fi
  exit 0
elif [ "${1-}" = inspect ]; then
  if [ -n "${MATRIX_EXEC:-}" ]; then perl "$MATRIX_ADAPTER" inspect "$@"; exit $?; fi
  [ -f "$state/inspect-${2-}.json" ] && cat "$state/inspect-${2-}.json"
  exit 0
elif [ "${1-}" = volume ]; then
  case "${2-}" in
    ls)
      if [ "${3-}" = --quiet ]; then
        for metadata in "$state"/volume-*.json; do
          [ -f "$metadata" ] || continue
          name=${metadata##*/volume-}
          printf '%s\n' "${name%.json}"
        done
      fi
      ;;
    create|inspect)
      shift
      perl - "$state" "$@" <<'VOLUMES'
use JSON::PP;
my ($state, $action, @args) = @ARGV;
if ($action eq 'create') {
  my $name = pop @args;
  my %labels;
  while (@args) {
    die "expected volume label" unless shift(@args) eq '--label';
    my ($key, $value) = split /=/, shift(@args), 2;
    $labels{$key} = $value;
  }
  my $file = "$state/volume-$name.json";
  unless (-e $file) {
    open my $fh, '>', $file or die "cannot create volume $name: $!";
    print {$fh} encode_json({
      Name => $name,
      Labels => \%labels,
      Driver => 'local',
      Mountpoint => "/var/lib/docker/volumes/$name/_data",
      Options => undef,
    });
    close $fh or die "cannot save volume $name: $!";
  }
  print "$name\n";
} else {
  my @rows;
  for my $name (@args) {
    open my $fh, '<', "$state/volume-$name.json" or die "no volume named $name: $!";
    push @rows, decode_json(do { local $/; <$fh> });
  }
  print encode_json(\@rows), "\n";
}
VOLUMES
      ;;
  esac
  exit 0
elif [ "${1-}" = exec ]; then
  shift
  interactive=
  while [ "$#" -gt 0 ]; do
    case "$1" in
      -i) interactive=-i; shift ;;
      -t|--tty=false) shift ;;
      -w|-e|-u|--user|--env|--workdir) shift 2 ;;
      *) break ;;
    esac
  done
  if [ -n "${MATRIX_EXEC:-}" ]; then perl "$MATRIX_ADAPTER" exec "$@"; exit $?; fi
  [ "${1-}" = aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa ] || exit 96
  case "$*" in
    *patch_alias*)
      for arg in "$@"; do
        case "$arg" in
          *patch_alias*)
            printf '%s\n' "$arg" | awk -F"'" '/^[[:space:]]*patch_alias / { printf "written\t%s\t%s\n", $2, $4 }'
            ;;
        esac
      done
      exit 0
      ;;
  esac
  if [ -n "${FAKE_GUEST_ADAPTER:-}" ]; then exec python3 "$FAKE_GUEST_ADAPTER" exec ${interactive:+"$interactive"} "$@"; fi
  exit 0
elif [ "${1-}" = cp ] && [ -n "${FAKE_GUEST_ADAPTER:-}" ]; then
  exec python3 "$FAKE_GUEST_ADAPTER" "$@"
elif [ "${1-}" = compose ]; then
  shift
  project=""
  # The detached bring-up pins the project directory to the rendered Compose
  # directory, so a value-taking long option is two tokens; a bare `--*` shift
  # would strand its value here and never reach the `up` case.
  while [ "$#" -gt 1 ]; do
    case "$1" in
      -f|--file|--project-directory|--env-file|--profile) shift 2 ;;
      -p|--project-name) project="$2"; shift 2 ;;
      --*) shift ;;
      *) break ;;
    esac
  done
  case "${1-}" in
    up)
      : > "$state/active-$project"
      if [ -n "${MATRIX_EXEC:-}" ]; then rm -f "$state/missing-$project" "$state/stopped-$project"; fi
      ;;
    down)
      if [ -n "${MATRIX_EXEC:-}" ]; then perl "$MATRIX_ADAPTER" down "$project"; else rm -f "$state/active-$project"; fi
      ;;
    ps) printf '[]\n' ;;
    exec)
      shift
      # Compose exec tail: `exec -T [-u USER] [-w DIR] [-e VAR] <service>
      # sh -c <script> <marker> [...]`. The workspace permission
      # preparation that `container up` runs answers marker-driven batches
      # (numeric identity, metadata, bounded ownership scan, numeric-user
      # access); everything else stays silent success like the other
      # non-modeled calls.
      args="$*"
      if [ -n "${MATRIX_EXEC:-}" ]; then
        case "$args" in
          *".pgid"*) perl "$MATRIX_ADAPTER" payload "$@"; exit $? ;;
        esac
      fi
      case "$args" in
        *effigy-named-volume-mounts*)
          record=0
          for arg in "$@"; do
            if [ "$arg" = effigy-named-volume-mounts ]; then record=1; continue; fi
            if [ "$record" -eq 1 ]; then printf "1 0 0:1 / %s rw - ext4 /dev/vdb rw\n" "$arg"; fi
          done
          ;;
        *effigy-perm-inspect-batch*)
          record=0
          for arg in "$@"; do
            if [ "$arg" = effigy-perm-inspect-batch ]; then record=1; continue; fi
            if [ "$record" -eq 1 ]; then
              case "$arg" in
                */.cargo-build-lock) printf "file 501 20 644\n" ;;
                *) printf "dir 501 20 755\n" ;;
              esac
            fi
          done
          ;;
        *effigy-perm-find-batch*)
          record=0; skip=2
          for arg in "$@"; do
            if [ "$arg" = effigy-perm-find-batch ]; then record=1; continue; fi
            if [ "$record" -eq 1 ]; then
              if [ "$skip" -gt 0 ]; then skip=$((skip - 1)); else printf "clean\n"; fi
            fi
          done
          ;;
        *effigy-perm-access-batch*)
          record=0; directory=0
          for arg in "$@"; do
            if [ "$arg" = effigy-perm-access-batch ]; then record=1; continue; fi
            if [ "$record" -eq 1 ]; then
              if [ "$directory" -eq 0 ]; then directory=1; else printf "ready\n"; directory=0; fi
            fi
          done
          ;;
        *effigy-workspace-identity*|*"id -u"*)
          printf "501\n20\n"
          ;;
      esac
      ;;
  esac
fi
exit 0
"#,
    )
    .expect("write disposable switch Docker adapter");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .expect("make switch fake Docker executable");
    }
}
