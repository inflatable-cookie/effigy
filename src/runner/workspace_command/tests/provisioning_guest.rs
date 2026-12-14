//! Container-mode Prepare and the guest's version lock, over a fake guest.
//!
//! Each test drives the same publication, verification and local-read code the
//! Compose backend runs; only the container filesystem, the pinned artifact and
//! the mounted checkout are fixtures.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use effigy_containers::EffectiveContainerPolicy;
use effigy_test_support::{process::FixtureCommandExt, Fixture};

use crate::contract_test_support::EnvGuard;
use crate::runner::workspace_client::context::{
    binary_path, context_path, read_published_context, sha256_text, snapshot_path, CheckoutReader,
    ContextRefusalCode, GuestLocalReads, GuestReader, GuestWorkspace, LocalRead, LocalReadError,
    LocalReadOutcome, WorkspaceContainerIdentity, WorkspaceContext, WorkspaceEnvironmentIdentity,
    BINARY_CURRENT_PATH, CHANNEL_PROTOCOL_VERSION, COMPOSED_MANIFEST_KIND, CONTEXT_CURRENT_PATH,
    HOST_REPREPARE_COMMAND,
};
use crate::runner::workspace_client::guest_fake::{hex_sha256, DiskGuest, FakeGuest};
use crate::runner::workspace_command::artifact_plan::EFFIGY_WORKSPACE_ARTIFACT_SOURCE_ENV;
use crate::runner::workspace_command::artifact_receipt::{
    workspace_artifact_receipt_path, workspace_effigy_active_version_file,
};
use crate::runner::workspace_command::guest_io::{
    parse_container_identity, stage_host_bytes, ComposeWorkspaceGuest,
};
use crate::runner::workspace_command::publication::{
    prepare_workspace_guest, publish_workspace_guest, verify_pinned_guest_binary,
    LiveWorkspaceEntry, PreparedWorkspaceGuest, WorkspacePrepareFacts,
};
use crate::runner::workspace_command::sources::{
    environment_generation, manifest_fragment_digest, operator_workspace_for_policy,
    OperatorWorkspace,
};

const ENTRY_PATH: &str = "/usr/local/bin/effigy";

const HOST_CONTAINER_ID: &str = "9d1c0b6a7f5e4d3c2b1a09f8e7d6c5b4a39281706f5e4d3c2b1a09f8e7d6c5b4";

fn fixture(label: &str) -> PathBuf {
    // Allocate under the caller's restored TMPDIR, not another test's temporary
    // HOME. EnvGuard takes this same reentrant lock after fixture creation.
    let _lock = crate::contract_test_support::lock_test();
    let root = Fixture::process_lifetime(&format!("effigy-workspace-guest-{label}-"))
        .expect("fixture directory");
    std::fs::create_dir_all(root.join(".git")).expect("git directory");
    std::fs::write(root.join("effigy.toml"), "[tasks]\n").expect("manifest");
    root
}

#[test]
fn fixture_allocation_waits_for_the_temporary_environment_to_be_restored() {
    let lock = crate::contract_test_support::lock_test();
    let foreign = Fixture::new("provisioning-foreign-tmp-").expect("foreign temporary root");
    let env = EnvGuard::set_many(&[("TMPDIR", Some(foreign.path().display().to_string()))]);
    let worker = std::thread::spawn(|| fixture("restored-temp-root"));
    let waited = crate::contract_test_support::test_lock_waiter_position(
        worker.thread().id(),
        std::time::Duration::from_secs(5),
    )
    .is_some();
    drop(env);
    drop(lock);
    let repo = worker.join().expect("fixture allocator");
    assert!(
        waited,
        "fixture allocation must wait for the environment owner"
    );
    assert!(!repo.starts_with(foreign.path()));
    assert!(repo.join("effigy.toml").is_file());
}

fn policy(repo: &Path, workspace: bool) -> EffectiveContainerPolicy {
    let mut policy = crate::runner::test_support::effective_container_policy(
        "dev",
        "dev",
        "app",
        repo.join("compose.yml"),
    );
    policy.repo_root = repo.to_path_buf();
    if workspace {
        policy.workspace_user = Some("vscode".to_owned());
        policy.workspace_home = Some("/home/vscode".to_owned());
    }
    policy
}

fn operator_workspace() -> OperatorWorkspace {
    OperatorWorkspace {
        user: "vscode".to_owned(),
        home: "/home/vscode".to_owned(),
        guest_checkout: "/workspace".to_owned(),
    }
}

/// The guest's own view of a container with the given id. Publication records
/// the host-verified full id; a hostname or prefix cannot replace it.
fn observed_identity(container_id: &str) -> WorkspaceContainerIdentity {
    WorkspaceContainerIdentity {
        container_id: container_id.to_owned(),
        vm_boot_id: "3f6a1c92-5b7e-4c1d-8a2f-0e9d7c6b5a41".to_owned(),
        platform: "x86_64".to_owned(),
        libc: "gnu".to_owned(),
    }
}

fn container_identity() -> WorkspaceContainerIdentity {
    observed_identity(HOST_CONTAINER_ID)
}

#[test]
fn compose_publication_uses_three_cold_and_two_warm_round_trips() {
    use std::os::unix::fs::PermissionsExt;
    let _lock = crate::contract_test_support::lock_test();
    let repo = fixture("batched-round-trips");
    let backend = repo.join("colima");
    std::fs::write(
        &backend,
        r#"#!/bin/sh
set -eu
[ "$1" = nerdctl ] && [ "$4" = -- ] && [ "$5" = exec ] || exit 10
shift 5
case "$*" in
    *" $PUBLICATION_TARGET sh "*) ;;
    *) exit 11 ;;
esac
case "$*" in
    *'# inspect workspace publication'*)
        printf 'inspect\n' >> "$PUBLICATION_TRACE"
        printf 'boot=%s\nplatform=x86_64\nlibc=gnu\n' "$PUBLICATION_BOOT"
        if [ -e "$PUBLICATION_STATE" ]; then
            printf '%s\n' "$*" | sed -n "s@^observe_digest '/run/effigy/[^/]*/\([a-f0-9]*\)/.*@digest=\1@p"
            printf 'generation=1\noccupied=1\nbody=A\n'
        else
            printf 'digest=-\ndigest=-\ngeneration=0\nbody=A\n'
        fi
        ;;
    *'effigy-stage /run/.effigy-publication-'*)
        [ "$1" = -i ]
        printf 'copy\n' >> "$PUBLICATION_TRACE"
        cat > "$PUBLICATION_STATE"
        ;;
    *'# commit workspace publication')
        [ "$1" = -i ]
        printf 'commit\n' >> "$PUBLICATION_TRACE"
        script=$(cat)
        printf '%s\n' "$script" | sh -n
        case "$script" in *'publish_object '*'/context.json'*) ;; *) exit 12 ;; esac
        printf 'published\n'
        ;;
    *) exit 13 ;;
esac
"#,
    ).unwrap();
    std::fs::set_permissions(&backend, std::fs::Permissions::from_mode(0o755)).unwrap();
    let trace = repo.join("calls");
    let _env = EnvGuard::set_many(&[
        (
            "PATH",
            Some(format!(
                "{}:{}",
                repo.display(),
                std::env::var("PATH").unwrap()
            )),
        ),
        ("EFFIGY_COMPOSE_BACKEND", Some("colima".to_owned())),
        ("PUBLICATION_TARGET", Some(HOST_CONTAINER_ID.to_owned())),
        ("PUBLICATION_BOOT", Some(container_identity().vm_boot_id)),
        ("PUBLICATION_TRACE", Some(trace.display().to_string())),
        (
            "PUBLICATION_STATE",
            Some(repo.join("installed").display().to_string()),
        ),
    ]);
    let policy = policy(&repo, true);
    let mut guest = ComposeWorkspaceGuest::test_target(&repo, &policy, HOST_CONTAINER_ID);
    let artifact = artifact(&repo, "pinned fixture executable");
    let cold = prepare(
        &repo,
        &mut guest,
        &artifact,
        Some(operator_workspace()),
        container_identity(),
    )
    .unwrap();
    assert_eq!(cold.context_generation, 1);
    assert_eq!(
        std::fs::read_to_string(&trace).unwrap(),
        "inspect\ncopy\ncommit\n"
    );
    std::fs::write(&trace, "").unwrap();
    let warm = prepare(
        &repo,
        &mut guest,
        &artifact,
        Some(operator_workspace()),
        container_identity(),
    )
    .unwrap();
    assert_eq!(warm.context_generation, 2);
    assert_eq!(
        std::fs::read_to_string(&trace).unwrap(),
        "inspect\ncommit\n"
    );
    std::fs::remove_dir_all(&repo).unwrap();
}

fn assert_guest_unchanged(guest: &FakeGuest, before: &str, reason: &str) {
    assert_eq!(guest.tree_digest(), before, "{reason}");
}

#[test]
fn guest_identity_exec_uses_the_selected_backend_and_full_id() {
    use std::os::unix::fs::PermissionsExt;
    let _lock = crate::contract_test_support::lock_test();
    let fixture = Fixture::new("pinned-guest-identity-").expect("fixture");
    let bin = fixture.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let docker = bin.join("docker");
    std::fs::write(&docker, "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$EFFIGY_TEST_LOG\"\n[ \"$2\" = pinned-context ] || exit 2\n[ -e \"$EFFIGY_TEST_MISSING\" ] && { printf 'platform=x86_64\\n'; exit 0; }\nprintf 'boot=boot-fixture\\nplatform=x86_64\\nlibc_glibc=/lib/libc.so.6\\n'\n").unwrap();
    std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o700)).unwrap();
    let log = fixture.path().join("calls");
    let missing = fixture.path().join("missing-boot");
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let _env = EnvGuard::set_many(&[
        ("PATH", Some(path)),
        ("EFFIGY_TEST_LOG", Some(log.display().to_string())),
        ("EFFIGY_TEST_MISSING", Some(missing.display().to_string())),
        ("EFFIGY_COMPOSE_BACKEND", Some("colima".into())),
    ]);
    let cx = crate::runner::task_engine::effect_context(effigy_kernel::ctx::OpenReason::DevServer);
    let checkout = fixture.path().join("checkout");
    std::fs::create_dir(&checkout).unwrap();
    let root = effigy_kernel::root::StateRoot::effects(&cx, &checkout).unwrap();
    let selected = effigy_containers::environment::BackendSelection {
        kind: effigy_containers::environment::BackendKind::DockerDesktop,
        engine: effigy_containers::BackendId::docker_compose(),
        context: "pinned-context".into(),
        reason: effigy_containers::environment::BackendReason::EnvironmentVariable("docker".into()),
    };
    let identity = crate::runner::workspace_command::guest_io::observed_identity_on_backend(
        &root,
        &selected,
        HOST_CONTAINER_ID,
        std::time::Instant::now() + std::time::Duration::from_secs(10),
    )
    .unwrap();
    assert_eq!(identity.container_id, HOST_CONTAINER_ID);
    assert_eq!(identity.vm_boot_id, "boot-fixture");
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(calls.starts_with("--context\npinned-context\nexec\n"));
    assert!(calls.contains(HOST_CONTAINER_ID));
    let mut wrong = selected.clone();
    wrong.context = "wrong-context".into();
    assert!(
        crate::runner::workspace_command::guest_io::observed_identity_on_backend(
            &root,
            &wrong,
            HOST_CONTAINER_ID,
            std::time::Instant::now() + std::time::Duration::from_secs(10)
        )
        .is_err()
    );
    std::fs::write(&missing, "").unwrap();
    assert!(
        crate::runner::workspace_command::guest_io::observed_identity_on_backend(
            &root,
            &selected,
            HOST_CONTAINER_ID,
            std::time::Instant::now() + std::time::Duration::from_secs(10)
        )
        .is_err()
    );
    std::fs::remove_file(&log).unwrap();
    assert!(
        crate::runner::workspace_command::guest_io::observed_identity_on_backend(
            &root,
            &selected,
            "short",
            std::time::Instant::now() + std::time::Duration::from_secs(10)
        )
        .is_err()
    );
    assert!(
        crate::runner::workspace_command::guest_io::observed_identity_on_backend(
            &root,
            &selected,
            HOST_CONTAINER_ID,
            std::time::Instant::now() - std::time::Duration::from_millis(1)
        )
        .is_err()
    );
    assert!(
        !log.exists(),
        "invalid or expired observation did not spawn"
    );
    std::fs::rename(&checkout, fixture.path().join("prior-checkout")).unwrap();
    std::fs::create_dir(&checkout).unwrap();
    assert!(
        crate::runner::workspace_command::guest_io::observed_identity_on_backend(
            &root,
            &selected,
            HOST_CONTAINER_ID,
            std::time::Instant::now() + std::time::Duration::from_secs(10)
        )
        .is_err()
    );
    assert!(!log.exists(), "replaced checkout did not spawn");
}

fn local_identity() -> WorkspaceEnvironmentIdentity {
    WorkspaceEnvironmentIdentity {
        resource_id: "env:dev".to_owned(),
        generation: "7".to_owned(),
    }
}

/// An isolated fake activation fence for tests that do not run the engine.
fn local_fence(environment: &str) -> effigy_kernel::run::Fence {
    use effigy_kernel::id::{CheckoutId, CheckoutKind, Generation, ResourceId};
    effigy_kernel::run::Fence {
        resource: ResourceId::environment(
            CheckoutId::new(CheckoutKind::EphemeralClone, [7; 16]),
            environment,
        )
        .unwrap(),
        generation: Generation::new(7),
    }
}

fn guest() -> FakeGuest {
    FakeGuest::new().with_container(container_identity())
}

/// A pinned artifact fixture: the exact bytes, the version receipt and the
/// producer receipt that authenticates them.
fn artifact(repo: &Path, bytes: &str) -> PathBuf {
    artifact_with_receipt(repo, bytes, Some(&sha256_text(bytes.as_bytes())))
}

/// A second pinned artifact at its own path, so a proof can publish different
/// bytes into the same repository.
fn rebuilt_artifact(repo: &Path, bytes: &str) -> PathBuf {
    let path = repo.join("rebuilt/effigy-x86_64-unknown-linux-gnu");
    std::fs::create_dir_all(path.parent().expect("artifact parent")).expect("artifact directory");
    std::fs::write(&path, bytes).expect("artifact bytes");
    std::fs::write(
        workspace_effigy_active_version_file(&path),
        format!("{}\n", effigy_core::build_info::active_version()),
    )
    .expect("active version");
    std::fs::write(
        workspace_artifact_receipt_path(&path),
        format!(
            "release_triple=x86_64-unknown-linux-gnu\nsha256={}\n",
            sha256_text(bytes.as_bytes())
                .strip_prefix("sha256:")
                .unwrap_or_default()
        ),
    )
    .expect("artifact receipt");
    path
}

fn artifact_with_receipt(repo: &Path, bytes: &str, receipt_digest: Option<&str>) -> PathBuf {
    let path = repo.join("artifacts/effigy-x86_64-unknown-linux-gnu");
    std::fs::create_dir_all(path.parent().expect("artifact parent")).expect("artifact directory");
    std::fs::write(&path, bytes).expect("artifact bytes");
    std::fs::write(
        workspace_effigy_active_version_file(&path),
        format!("{}\n", effigy_core::build_info::active_version()),
    )
    .expect("active version");
    let mut receipt = "release_triple=x86_64-unknown-linux-gnu\n".to_string();
    if let Some(digest) = receipt_digest {
        receipt.push_str(&format!(
            "sha256={}\n",
            digest.strip_prefix("sha256:").unwrap_or(digest)
        ));
    }
    std::fs::write(workspace_artifact_receipt_path(&path), receipt).expect("artifact receipt");
    path
}

#[allow(clippy::too_many_arguments)]
fn prepare(
    repo: &Path,
    guest: &mut dyn crate::runner::workspace_client::context::GuestWorkspace,
    artifact: &Path,
    workspace: Option<OperatorWorkspace>,
    container: WorkspaceContainerIdentity,
) -> Option<PreparedWorkspaceGuest> {
    let policy = policy(repo, workspace.is_some());
    prepare_workspace_guest(
        guest,
        artifact,
        crate::runner::workspace_command::artifact_plan::LinuxWorkspaceTarget::X86_64Gnu,
        WorkspacePrepareFacts {
            repo_root: repo,
            policy: &policy,
            operator_workspace: workspace,
            backend: crate::runner::workspace_client::context::WorkspaceBackendDescriptor {
                kind: "Docker Desktop".to_owned(),
                profile: "default".to_owned(),
                runtime: None,
                vm_type: None,
            },
            container: Some(container),
            environment: local_fence("dev"),
            artifact_install_identity: None,
        },
    )
    .expect("prepare")
}

/// Prepare and expect a refusal, returning its message.
fn prepare_refusal(repo: &Path, guest: &mut FakeGuest, artifact: &Path) -> String {
    let policy = policy(repo, true);
    prepare_workspace_guest(
        guest,
        artifact,
        crate::runner::workspace_command::artifact_plan::LinuxWorkspaceTarget::X86_64Gnu,
        WorkspacePrepareFacts {
            repo_root: repo,
            policy: &policy,
            operator_workspace: Some(operator_workspace()),
            backend: crate::runner::workspace_client::context::WorkspaceBackendDescriptor {
                kind: "Docker Desktop".to_owned(),
                profile: "default".to_owned(),
                runtime: None,
                vm_type: None,
            },
            container: Some(container_identity()),
            environment: local_fence("dev"),
            artifact_install_identity: None,
        },
    )
    .err()
    .map(|error| error.to_string())
    .unwrap_or_else(|| panic!("prepare must refuse"))
}

fn published(repo: &Path, guest: &mut FakeGuest) -> PreparedWorkspaceGuest {
    let artifact = artifact(repo, "pinned guest bytes");
    prepare(
        repo,
        guest,
        &artifact,
        Some(operator_workspace()),
        container_identity(),
    )
    .expect("container mode prepares a guest")
}

/// The live facts the entry check compares a context to.
fn entry() -> LiveWorkspaceEntry {
    LiveWorkspaceEntry {
        environment: local_identity(),
    }
}

/// A reader that counts the bytes a bounded caller is charged: everything
/// `read_file` returns plus every digest the probe prints, never the bytes of
/// the file being authenticated.
struct CountingGuest<'a> {
    inner: &'a mut DiskGuest,
    bytes: u64,
}

impl GuestWorkspace for CountingGuest<'_> {
    fn read_link(
        &mut self,
        path: &str,
    ) -> Result<Option<String>, crate::runner::error::RunnerError> {
        let target = self.inner.read_link(path)?;
        self.bytes += target.as_ref().map_or(0, |target| target.len() as u64);
        Ok(target)
    }
    fn ensure_dir(
        &mut self,
        path: &str,
        mode: u32,
    ) -> Result<(), crate::runner::error::RunnerError> {
        self.inner.ensure_dir(path, mode)
    }
    fn write_file(
        &mut self,
        path: &str,
        bytes: &[u8],
        mode: u32,
    ) -> Result<(), crate::runner::error::RunnerError> {
        self.inner.write_file(path, bytes, mode)
    }
    fn set_owner(
        &mut self,
        path: &str,
        owner: &str,
    ) -> Result<(), crate::runner::error::RunnerError> {
        self.inner.set_owner(path, owner)
    }
    fn stage_host_file(
        &mut self,
        host_path: &Path,
        guest_path: &str,
    ) -> Result<(), crate::runner::error::RunnerError> {
        self.inner.stage_host_file(host_path, guest_path)
    }
    fn replace_pointer(
        &mut self,
        path: &str,
        target: &str,
    ) -> Result<(), crate::runner::error::RunnerError> {
        self.inner.replace_pointer(path, target)
    }
    fn replace_link(
        &mut self,
        path: &str,
        target: &str,
    ) -> Result<(), crate::runner::error::RunnerError> {
        self.inner.replace_link(path, target)
    }
    fn probe_container_identity(
        &mut self,
    ) -> Result<WorkspaceContainerIdentity, crate::runner::error::RunnerError> {
        self.inner.probe_container_identity()
    }
}

impl crate::runner::workspace_client::context::GuestReader for CountingGuest<'_> {
    fn read_file(
        &mut self,
        path: &str,
    ) -> Result<Option<Vec<u8>>, crate::runner::error::RunnerError> {
        let bytes = self.inner.read_file(path)?;
        self.bytes += bytes.as_ref().map_or(0, Vec::len) as u64;
        Ok(bytes)
    }
    fn file_sha256(
        &mut self,
        path: &str,
    ) -> Result<Option<String>, crate::runner::error::RunnerError> {
        let digest = self.inner.file_sha256(path)?;
        self.bytes += digest.as_ref().map_or(0, String::len) as u64;
        Ok(digest)
    }
}

/// A mounted checkout over a real directory, refusing anything outside it.
struct FixtureCheckout {
    root: PathBuf,
    reads: Vec<String>,
}

impl FixtureCheckout {
    fn new(root: PathBuf) -> Self {
        Self {
            root,
            reads: Vec::new(),
        }
    }
}

impl CheckoutReader for FixtureCheckout {
    fn read_checkout_file(
        &mut self,
        relative: &str,
    ) -> Result<Option<Vec<u8>>, crate::runner::error::RunnerError> {
        if relative.starts_with('/') || relative.split('/').any(|part| part == "..") {
            return Err(crate::runner::error::RunnerError::task_invocation(format!(
                "`{relative}` is not a checkout-relative path"
            )));
        }
        self.reads.push(relative.to_owned());
        match std::fs::read(self.root.join(relative)) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(crate::runner::error::RunnerError::task_invocation(
                error.to_string(),
            )),
        }
    }
}

fn published_context(guest: &mut FakeGuest) -> WorkspaceContext {
    read_published_context(guest)
        .expect("read")
        .expect("prepared")
        .context
}

// ---------------------------------------------------------------- publication

#[test]
fn prepare_publishes_a_version_locked_binary_and_an_immutable_context() {
    let repo = fixture("publish");
    let _env = EnvGuard::set_many(&[(
        EFFIGY_WORKSPACE_ARTIFACT_SOURCE_ENV,
        Some("download".to_owned()),
    )]);
    let mut guest = guest();
    let prepared = published(&repo, &mut guest);
    assert_eq!(prepared.context_generation, 1);
    assert_eq!(guest.text(CONTEXT_CURRENT_PATH), Some("1".to_owned()));
    let document = context_path(1);
    assert_eq!(
        guest.mode(&document),
        Some(0o444),
        "a generation is read-only"
    );
    assert_eq!(
        guest.mode("/run/effigy/context/1"),
        Some(0o555),
        "a generation directory is sealed"
    );
    let rendered = guest.text(&document).expect("context document");
    assert!(rendered.contains("\"schema\":\"effigy.workspace-context.v1\""));
    assert!(rendered.contains(&format!(
        "\"version\":\"{}\"",
        effigy_core::build_info::active_version()
    )));
    assert!(rendered.contains("\"protocol\":1"));
    // The host-verified full container id, not the container's hostname.
    assert!(rendered.contains(HOST_CONTAINER_ID));
    assert!(rendered.contains("3f6a1c92-5b7e-4c1d-8a2f-0e9d7c6b5a41"));
    assert!(rendered.contains("\"generation\":\"7\""));
    assert!(rendered.contains("\"kind\":\"manifest\""));
    assert!(rendered.contains("\"/workspace/effigy.toml\""));
    let executable = binary_path(&prepared.binary.digest);
    assert_eq!(guest.mode(&executable), Some(0o555));
    assert_eq!(
        guest.text(&executable),
        Some("pinned guest bytes".to_owned())
    );
    assert_eq!(
        guest.file_sha256(&executable).unwrap(),
        Some(hex_sha256(b"pinned guest bytes"))
    );
    assert_eq!(
        guest.text(BINARY_CURRENT_PATH),
        Some(prepared.binary.digest)
    );
    assert_eq!(guest.link_target(ENTRY_PATH), Some(executable));
}

#[test]
fn an_unchanged_publication_reuses_its_generation() {
    let repo = fixture("unchanged");
    let _env = EnvGuard::set_many(&[(
        EFFIGY_WORKSPACE_ARTIFACT_SOURCE_ENV,
        Some("download".to_owned()),
    )]);
    let mut guest = guest();
    let artifact = artifact(&repo, "pinned guest bytes");
    let first = prepare(
        &repo,
        &mut guest,
        &artifact,
        Some(operator_workspace()),
        container_identity(),
    )
    .expect("first prepare");
    let second = prepare(
        &repo,
        &mut guest,
        &artifact,
        Some(operator_workspace()),
        container_identity(),
    )
    .expect("second prepare");
    assert_eq!(first.context_generation, second.context_generation);
    assert_eq!(guest.text(CONTEXT_CURRENT_PATH), Some("1".to_owned()));
    assert!(
        !guest.paths().contains(&"/run/effigy/context/2"),
        "an unchanged publication writes no second generation"
    );
}

#[test]
fn a_changed_fact_publishes_a_new_generation_without_editing_the_old_one() {
    let repo = fixture("regeneration");
    let _env = EnvGuard::set_many(&[(
        EFFIGY_WORKSPACE_ARTIFACT_SOURCE_ENV,
        Some("download".to_owned()),
    )]);
    let mut guest = guest();
    let artifact = artifact(&repo, "pinned guest bytes");
    prepare(
        &repo,
        &mut guest,
        &artifact,
        Some(operator_workspace()),
        container_identity(),
    )
    .expect("first prepare");
    let first_generation = guest.text(&context_path(1)).expect("first document");
    std::fs::write(
        repo.join("effigy.toml"),
        "[tasks]\ndev = { run = \"true\" }\n",
    )
    .expect("manifest change");
    let rebuilt = rebuilt_artifact(&repo, "rebuilt guest bytes");
    let second = prepare(
        &repo,
        &mut guest,
        &rebuilt,
        Some(operator_workspace()),
        container_identity(),
    )
    .expect("second prepare");
    assert_eq!(second.context_generation, 2);
    assert_eq!(guest.text(CONTEXT_CURRENT_PATH), Some("2".to_owned()));
    assert_eq!(
        guest.text(&context_path(1)),
        Some(first_generation),
        "a published generation is never edited"
    );
    assert!(guest
        .text(&context_path(2))
        .expect("second document")
        .contains(&second.binary.digest));
}

#[test]
fn hybrid_preparation_publishes_no_guest_at_all() {
    let repo = fixture("hybrid");
    let mut guest = guest();
    let artifact = artifact(&repo, "pinned guest bytes");
    let prepared = prepare(&repo, &mut guest, &artifact, None, container_identity());
    assert_eq!(prepared, None);
    assert!(
        guest.paths().is_empty(),
        "hybrid mode writes no binary, context, listener or enrolment: {:?}",
        guest.paths()
    );
}

#[test]
fn a_linked_worktree_keeps_its_own_checkout_identity_and_path_map() {
    let repo = fixture("linked-worktree");
    let _env = EnvGuard::set_many(&[(
        EFFIGY_WORKSPACE_ARTIFACT_SOURCE_ENV,
        Some("download".to_owned()),
    )]);
    let primary = repo.join("primary");
    std::fs::create_dir_all(primary.join(".git")).expect("primary git");
    std::fs::write(primary.join("effigy.toml"), "[tasks]\n").expect("manifest");
    let linked = repo.join("linked");
    std::fs::create_dir_all(&linked).expect("linked worktree directory");
    let worktree_git_dir = primary.join(".git/worktrees/linked");
    std::fs::create_dir_all(&worktree_git_dir).expect("worktree git dir");
    std::fs::write(worktree_git_dir.join("commondir"), "../..\n").expect("commondir");
    std::fs::write(
        linked.join(".git"),
        format!("gitdir: {}\n", worktree_git_dir.display()),
    )
    .expect("worktree git file");
    std::fs::write(linked.join("effigy.toml"), "[tasks]\n").expect("manifest");
    let artifact = artifact(&repo, "pinned guest bytes");
    let mut primary_guest = guest();
    let primary_prepared = prepare(
        &primary,
        &mut primary_guest,
        &artifact,
        Some(operator_workspace()),
        container_identity(),
    )
    .expect("primary prepare");
    let mut linked_guest = guest();
    let linked_prepared = prepare(
        &linked,
        &mut linked_guest,
        &artifact,
        Some(operator_workspace()),
        container_identity(),
    )
    .expect("linked prepare");
    assert_ne!(
        primary_prepared.activation.checkout_id, linked_prepared.activation.checkout_id,
        "a linked worktree is its own checkout"
    );
    let canonical = linked.canonicalize().expect("canonical linked root");
    assert_eq!(
        linked_prepared.paths.host_checkout,
        canonical.display().to_string()
    );
    assert!(linked_guest
        .text(&context_path(1))
        .expect("linked context")
        .contains(&canonical.display().to_string()));
}

#[test]
fn a_second_prepare_never_rewrites_an_installed_generation() {
    let repo = fixture("live-executable");
    let _env = EnvGuard::set_many(&[(
        EFFIGY_WORKSPACE_ARTIFACT_SOURCE_ENV,
        Some("download".to_owned()),
    )]);
    let mut guest = guest();
    let first = prepare(
        &repo,
        &mut guest,
        &artifact(&repo, "first pinned bytes"),
        Some(operator_workspace()),
        container_identity(),
    )
    .expect("first prepare");
    let first_executable = binary_path(&first.binary.digest);
    let second = prepare(
        &repo,
        &mut guest,
        &artifact(&repo, "second pinned bytes"),
        Some(operator_workspace()),
        container_identity(),
    )
    .expect("second prepare");
    assert_ne!(first.binary.digest, second.binary.digest);
    assert_eq!(
        guest.text(&first_executable),
        Some("first pinned bytes".to_owned()),
        "the executable a live run started keeps its exact bytes"
    );
    assert_eq!(
        guest.text(BINARY_CURRENT_PATH),
        Some(second.binary.digest.clone())
    );
    assert_eq!(
        guest.link_target(ENTRY_PATH),
        Some(binary_path(&second.binary.digest))
    );
}

// ------------------------------------------------------------- authentication

#[test]
fn an_artifact_without_a_digest_receipt_is_refused() {
    let repo = fixture("no-receipt");
    let mut no_receipt_guest = guest();
    let artifact = artifact_with_receipt(&repo, "pinned guest bytes", None);
    let error = prepare_refusal(&repo, &mut no_receipt_guest, &artifact);
    assert!(error.contains("names no digest"), "{error}");
    assert!(
        no_receipt_guest.paths().is_empty(),
        "nothing is published unauthenticated"
    );
    let repo = fixture("wrong-digest");
    let mut guest = guest();
    let artifact = artifact_with_receipt(&repo, "pinned guest bytes", Some(&"00".repeat(32)));
    let error = prepare_refusal(&repo, &mut guest, &artifact);
    assert!(
        error.contains("receipt records"),
        "mismatched digest: {error}"
    );
    assert!(guest.paths().is_empty(), "wrong bytes are never published");
}

#[test]
fn wrong_installed_bytes_are_refused_at_entry() {
    let repo = fixture("wrong-installed");
    let _env = EnvGuard::set_many(&[(
        EFFIGY_WORKSPACE_ARTIFACT_SOURCE_ENV,
        Some("download".to_owned()),
    )]);
    let mut guest = guest();
    let prepared = published(&repo, &mut guest);
    let executable = binary_path(&prepared.binary.digest);
    guest.put_file(&executable, "tampered bytes", 0o555);
    let before = guest.tree_digest();
    let error = super::task_invocation_detail(
        verify_pinned_guest_binary(&mut guest, &entry()).expect_err("tampered bytes"),
    );
    assert!(error.contains("is sha256:"), "{error}");
    assert!(error.contains(HOST_REPREPARE_COMMAND));
    assert_guest_unchanged(&guest, &before, "tampered binary refusal");
}

#[test]
fn missing_wrong_and_regular_entry_paths_refuse_before_handoff() {
    let repo = fixture("entry-path");
    let _env = EnvGuard::set_many(&[(
        EFFIGY_WORKSPACE_ARTIFACT_SOURCE_ENV,
        Some("download".to_owned()),
    )]);
    let guest_root = Fixture::new("effigy-entry-path-").expect("guest root");
    let mut guest = DiskGuest::new(guest_root.path().to_owned(), container_identity());
    let artifact = artifact_bytes(&repo, b"\x7fELF\x02\x01\x01pinned entry");
    let prepared = prepare_disk(&repo, &mut guest, &artifact, Some(operator_workspace()))
        .expect("prepare entry");
    let executable = binary_path(&prepared.binary.digest);
    verify_pinned_guest_binary(&mut guest, &entry()).expect("intact entry");
    let before = std::fs::read(guest.host_path(&executable).unwrap()).unwrap();
    let entry_path = guest.host_path(ENTRY_PATH).unwrap();
    std::fs::remove_file(&entry_path).unwrap();
    for state in ["missing", "wrong", "regular"] {
        if state == "wrong" {
            // Matching bytes at a different object do not authorize retargeting.
            guest
                .write_file("/run/effigy/other", &before, 0o555)
                .unwrap();
            guest.replace_link(ENTRY_PATH, "/run/effigy/other").unwrap();
        } else if state == "regular" {
            std::fs::remove_file(&entry_path).unwrap();
            guest.write_file(ENTRY_PATH, &before, 0o555).unwrap();
        }
        let error = verify_pinned_guest_binary(&mut guest, &entry())
            .expect_err(state)
            .to_string();
        assert!(error.contains(ENTRY_PATH), "{state}: {error}");
        assert!(error.contains(HOST_REPREPARE_COMMAND), "{error}");
        assert_eq!(
            std::fs::read(guest.host_path(&executable).unwrap()).unwrap(),
            before
        );
    }
}

#[test]
fn an_unprepared_workspace_refusal_names_the_host_reprepare() {
    let mut guest = guest();
    let before = guest.tree_digest();
    let error = super::task_invocation_detail(
        verify_pinned_guest_binary(&mut guest, &entry()).expect_err("unprepared refuses"),
    );
    assert_eq!(error,
        format!(
            "this workspace has no prepared guest context; run `{HOST_REPREPARE_COMMAND}` on the host to prepare it"
        )
    );
    assert_guest_unchanged(&guest, &before, "unprepared verification is read-only");
}

#[test]
fn a_wrong_version_artifact_is_refused() {
    let repo = fixture("wrong-version");
    let _env = EnvGuard::set_many(&[(
        EFFIGY_WORKSPACE_ARTIFACT_SOURCE_ENV,
        Some("download".to_owned()),
    )]);
    let mut guest = guest();
    let artifact = artifact(&repo, "pinned guest bytes");
    std::fs::write(workspace_effigy_active_version_file(&artifact), "9.9.9\n")
        .expect("wrong version");
    let error = prepare_refusal(&repo, &mut guest, &artifact);
    assert!(error.contains("9.9.9"));
    assert!(error.contains(HOST_REPREPARE_COMMAND));
    assert!(
        guest.paths().is_empty(),
        "wrong-version bytes were not published"
    );
}

#[test]
fn a_missing_pinned_executable_refuses_and_names_the_reprepare() {
    let repo = fixture("missing-executable");
    let _env = EnvGuard::set_many(&[(
        EFFIGY_WORKSPACE_ARTIFACT_SOURCE_ENV,
        Some("download".to_owned()),
    )]);
    let mut guest = guest();
    let prepared = published(&repo, &mut guest);
    let executable = binary_path(&prepared.binary.digest);
    let mut replacement = FakeGuest::new().with_container(container_identity());
    let kept = guest
        .paths()
        .into_iter()
        .filter(|path| *path != executable)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let copied = kept
        .into_iter()
        .map(|path| {
            let bytes = guest.read_file(&path).expect("read");
            (path.clone(), bytes, guest.mode(&path).unwrap_or(0o644))
        })
        .collect::<Vec<_>>();
    for (path, bytes, mode) in copied {
        if let Some(bytes) = bytes {
            replacement.put_file(&path, bytes, mode);
        }
    }
    let before_paths = replacement
        .paths()
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let error = super::task_invocation_detail(
        verify_pinned_guest_binary(&mut replacement, &entry()).expect_err("missing executable"),
    );
    assert_eq!(error,
        format!(
            "workspace executable `{executable}` that context generation {} pins is missing; run `{HOST_REPREPARE_COMMAND}` on the host to re-prepare the workspace",
            prepared.context_generation
        )
    );
    assert_eq!(
        replacement.paths(),
        before_paths,
        "verification publishes nothing"
    );
}

// ------------------------------------------------------------------- fences

#[test]
fn a_stale_context_generation_refuses_before_any_read() {
    let repo = fixture("stale");
    let _env = EnvGuard::set_many(&[(
        EFFIGY_WORKSPACE_ARTIFACT_SOURCE_ENV,
        Some("download".to_owned()),
    )]);
    let mut guest = guest();
    published(&repo, &mut guest);
    let published = published_context(&mut guest);
    let mut checkout = FixtureCheckout::new(repo.clone());
    let mut reads = GuestLocalReads {
        context: &published,
        guest: &mut guest,
        checkout: &mut checkout,
    };
    let error = reads.read(&LocalRead::Tasks, published.generation + 1);
    assert!(
        matches!(error, Err(LocalReadError::Refused(ref refusal)) if refusal.code == ContextRefusalCode::StaleContext)
    );
    assert!(
        checkout.reads.is_empty(),
        "a stale generation reads nothing"
    );
}

// --------------------------------------------------------------- local reads

#[test]
fn local_static_and_observe_reads_serve_the_pinned_snapshot_only() {
    let repo = fixture("local-reads");
    let _env = EnvGuard::set_many(&[(
        EFFIGY_WORKSPACE_ARTIFACT_SOURCE_ENV,
        Some("download".to_owned()),
    )]);
    std::fs::write(
        repo.join("effigy.toml"),
        "[tasks]\nzeta = { run = \"true\" }\nalpha = { run = \"true\" }\n",
    )
    .expect("manifest with tasks");
    std::fs::write(repo.join("NOTES.md"), "checkout notes").expect("checkout file");
    let mut guest = guest();
    published(&repo, &mut guest);
    let context = published_context(&mut guest);
    let before = guest.tree_digest();
    let mut checkout = FixtureCheckout::new(repo.clone());
    let mut reads = GuestLocalReads {
        context: &context,
        guest: &mut guest,
        checkout: &mut checkout,
    };
    // Static: version and pinned identity come from the context.
    let version = reads
        .read(&LocalRead::Version, context.generation)
        .expect("version");
    match version {
        LocalReadOutcome::Version {
            guest_version,
            digest,
            protocol,
            ..
        } => {
            assert_eq!(guest_version, effigy_core::build_info::active_version());
            assert_eq!(digest, context.binary.digest);
            assert_eq!(protocol, CHANNEL_PROTOCOL_VERSION);
        }
        other => panic!("unexpected version read: {other:?}"),
    }
    // Static: task names from the digest-verified manifest snapshot.
    let tasks = reads
        .read(&LocalRead::Tasks, context.generation)
        .expect("tasks");
    assert_eq!(
        tasks,
        LocalReadOutcome::Tasks(vec!["alpha".to_owned(), "zeta".to_owned()])
    );
    // Static: the pinned source identities the context carries.
    let sources = reads
        .read(&LocalRead::Sources, context.generation)
        .expect("sources");
    match sources {
        LocalReadOutcome::Sources(pins) => {
            let manifest = pins
                .iter()
                .find(|pin| pin.kind == "manifest")
                .expect("manifest pin");
            assert_eq!(manifest.name, "effigy.toml");
            assert_eq!(manifest.snapshot.as_deref(), Some("/workspace/effigy.toml"));
        }
        other => panic!("unexpected sources read: {other:?}"),
    }
    // Observe: a file inside the mounted checkout.
    let file = reads
        .read(
            &LocalRead::CheckoutFile("NOTES.md".to_owned()),
            context.generation,
        )
        .expect("checkout file");
    assert_eq!(
        file,
        LocalReadOutcome::CheckoutFile(b"checkout notes".to_vec())
    );
    assert_eq!(before, guest.tree_digest(), "a local read writes nothing");
    assert_eq!(
        checkout.reads,
        vec!["effigy.toml".to_owned(), "NOTES.md".to_owned()],
        "Sources come from the context; only the task read and the checkout read touch the mount"
    );
}

#[test]
fn a_manifest_that_changed_since_prepare_is_refused_instead_of_reread() {
    let repo = fixture("changed-manifest");
    let _env = EnvGuard::set_many(&[(
        EFFIGY_WORKSPACE_ARTIFACT_SOURCE_ENV,
        Some("download".to_owned()),
    )]);
    let mut guest = guest();
    published(&repo, &mut guest);
    let context = published_context(&mut guest);
    std::fs::write(repo.join("effigy.toml"), "[tasks]\nchanged = {}\n").expect("edit");
    let mut checkout = FixtureCheckout::new(repo.clone());
    let mut reads = GuestLocalReads {
        context: &context,
        guest: &mut guest,
        checkout: &mut checkout,
    };
    let error = reads.read(&LocalRead::Tasks, context.generation);
    match error {
        Err(LocalReadError::Refused(refusal)) => {
            assert_eq!(refusal.code, ContextRefusalCode::Unavailable);
            assert!(refusal.message.contains(HOST_REPREPARE_COMMAND));
        }
        other => panic!("a changed snapshot must refuse: {other:?}"),
    }
}

#[test]
fn a_checkout_read_cannot_escape_the_mounted_checkout() {
    let repo = fixture("traversal");
    let _env = EnvGuard::set_many(&[(
        EFFIGY_WORKSPACE_ARTIFACT_SOURCE_ENV,
        Some("download".to_owned()),
    )]);
    let mut guest = guest();
    published(&repo, &mut guest);
    let context = published_context(&mut guest);
    let mut checkout = FixtureCheckout::new(repo.clone());
    let mut reads = GuestLocalReads {
        context: &context,
        guest: &mut guest,
        checkout: &mut checkout,
    };
    for path in ["../effigy.toml", "/etc/passwd"] {
        let error = reads.read(
            &LocalRead::CheckoutFile(path.to_owned()),
            context.generation,
        );
        assert!(
            matches!(error, Err(LocalReadError::Guest(_))),
            "`{path}` must be refused: {error:?}"
        );
    }
}

// --------------------------------------------------- environment generation

#[test]
fn a_workspace_without_an_activated_environment_has_no_fence_to_publish() {
    let repo = fixture("no-activation");
    let policy = policy(&repo, true);
    let error = super::task_invocation_detail(
        environment_generation(&policy).expect_err("no activation record"),
    );
    assert_eq!(error,
        format!(
            "environment `dev` has no activation record, so the workspace context has no environment generation to fence; run `{HOST_REPREPARE_COMMAND}` on the host"
        ));
}

#[test]
fn managed_guest_tabs_verify_after_host_exec_on_fresh_and_borrowed_environments() {
    use effigy_containers::environment::{
        activate, activate_with, hold, reconcile, Applied, BackendError, BackendKind,
        BackendReason, BackendSelection, Retention, Session, Up,
    };
    use effigy_containers::policy::render;
    use effigy_kernel::gate::Wait;
    use effigy_kernel::run::{AttachMode, GuestPublicationReceipt};

    let _lock = crate::contract_test_support::lock_test();
    let home = Fixture::new("managed-guest-home-").unwrap();
    let _env = EnvGuard::set_many(&[
        ("HOME", Some(home.path().display().to_string())),
        (
            "EFFIGY_TEST_CONTAINERS_HOME",
            Some(home.path().join(".effigy").display().to_string()),
        ),
    ]);
    for (retention, mode) in [
        (
            Retention::Held,
            AttachMode::Exclusive {
                stop_on_release: true,
            },
        ),
        (Retention::Persistent, AttachMode::Borrow),
    ] {
        let repo = fixture("managed-guest");
        container_mode_manifest(&repo);
        let policy = effigy_containers::load_container_policy(&repo, Some("web")).unwrap();
        let policy = render::prepare_resolved(&policy).unwrap();
        let ctx = crate::runner::environment::context(&repo).unwrap();
        let env = crate::runner::environment::env_ref(&policy).unwrap();
        let backend = BackendSelection {
            kind: BackendKind::DockerEngine,
            engine: effigy_containers::BackendId::docker_compose(),
            context: "fixture".into(),
            reason: BackendReason::ManifestDriver("docker".into()),
        };
        let up = || Up {
            render: policy.render.as_ref().map(|render| &render.closure),
            project: &policy.project_name,
            backend: &backend,
            retention,
            workdir: &repo,
            primary_service: &policy.primary_service,
            compose_files: &policy.compose_files,
        };
        // The borrowed stack already has a live holder, so the managed up
        // skips the backend apply and attaches to it during activation.
        let borrowed = (retention == Retention::Persistent).then(|| {
            reconcile(&ctx, &env, up(), || Ok(())).unwrap();
            let existing = Session::begin(&ctx, &env, "existing session").unwrap();
            activate(&ctx, &env, &[(existing.id(), AttachMode::Borrow)]).unwrap();
            existing
        });
        let managed = Session::begin(&ctx, &env, "dev:container").unwrap();
        let apply = reconcile(&ctx, &env, up(), || {
            assert!(borrowed.is_none(), "a live holder prevents backend apply");
            Ok(())
        })
        .unwrap();
        assert_eq!(
            apply.applied,
            borrowed
                .as_ref()
                .map_or(Applied::Reconciled, |existing| Applied::HeldByRuns(vec![
                    existing.id()
                ]))
        );

        let mut guest = guest();
        let artifact = artifact(&repo, "managed workspace executable");
        activate_with(&ctx, &env, &[(managed.id(), mode)], |run| {
            run.publish_guest_with(|fence| {
                let prepared = prepare_workspace_guest(
                    &mut guest,
                    &artifact,
                    crate::runner::workspace_command::artifact_plan::LinuxWorkspaceTarget::X86_64Gnu,
                    WorkspacePrepareFacts {
                        repo_root: &repo,
                        policy: &policy,
                        operator_workspace: operator_workspace_for_policy(&repo, &policy).unwrap(),
                        backend: crate::runner::workspace_client::context::WorkspaceBackendDescriptor {
                            kind: "fake".into(),
                            profile: "default".into(),
                            runtime: None,
                            vm_type: None,
                        },
                        container: Some(container_identity()),
                        environment: fence.clone(),
                        artifact_install_identity: None,
                    },
                )
                .map_err(|error| BackendError::Uncertain(error.to_string()))?
                .unwrap();
                Ok(GuestPublicationReceipt {
                    environment: fence.clone(),
                    container_id: prepared.activation.container.container_id,
                    vm_boot_id: prepared.activation.container.vm_boot_id,
                    artifact_digest: prepared.binary.digest,
                    context_generation: prepared.context_generation,
                })
            })
        })
        .unwrap();
        let published = read_published_context(&mut guest).unwrap().unwrap();
        let expected = published.context.activation.environment;

        // A host exec prepares its render, attaches and closes before the
        // managed tabs verify their entry against the live journal.
        let exec_policy = effigy_containers::load_container_policy(&repo, Some("web")).unwrap();
        let exec_policy = render::prepare_for_exec(&exec_policy).unwrap();
        let mut exec = Session::begin(&ctx, &env, "exec").unwrap();
        assert_eq!(
            hold(exec.run_mut(), &ctx, &env, Wait::FailFast, true)
                .unwrap()
                .mode,
            mode
        );
        exec.close();
        let environment = environment_generation(&exec_policy).unwrap();
        verify_pinned_guest_binary(&mut guest, &LiveWorkspaceEntry { environment }).unwrap();
        assert_eq!(environment_generation(&policy).unwrap(), expected);

        // The standalone host-process restart holds the same gate as up and
        // down, without changing the fence of the still-running container.
        crate::runner::environment::holding_environment(&policy, || {
            for op in [
                effigy_containers::environment::Operation::Up,
                effigy_containers::environment::Operation::Down,
            ] {
                assert!(
                    effigy_containers::environment::EnvRun::begin(&ctx, &env, op, Wait::FailFast)
                        .is_err(),
                    "a transition cannot enter during restart"
                );
            }
            Ok(())
        })
        .unwrap();
        let environment = environment_generation(&policy).unwrap();
        assert_eq!(environment, expected);
        verify_pinned_guest_binary(&mut guest, &LiveWorkspaceEntry { environment }).unwrap();

        // A subsequent bring-up really advances the environment. Without
        // publication, the old context must refuse even on the same container.
        managed.close();
        drop(borrowed);
        reconcile(&ctx, &env, up(), || Ok(())).unwrap();
        activate(&ctx, &env, &[]).unwrap();
        let environment = environment_generation(&policy).unwrap();
        let error = verify_pinned_guest_binary(
            &mut guest,
            &LiveWorkspaceEntry {
                environment: environment.clone(),
            },
        )
        .unwrap_err();
        assert_eq!(
            super::task_invocation_detail(error),
            format!(
                "workspace context generation {} was prepared for environment `{}` generation `{}`, but `{}` is now at generation `{}`; run `{HOST_REPREPARE_COMMAND}` on the host to re-prepare the workspace",
                published.generation, expected.resource_id, expected.generation,
                environment.resource_id, environment.generation
            )
        );
    }
}

// ------------------------------------------------------- the mode boundary

/// A manifest whose primary service carries a catalog default workspace
/// identity but declares no `[systems.*]` workspace.
fn hybrid_manifest(repo: &Path) {
    std::fs::write(
        repo.join("effigy.toml"),
        r#"[containers]
default = "web"

[containers.web]
primary_service = "app"
working_dir = "/workspace"

[containers.web.services.app]
catalog = "node"
"#,
    )
    .expect("hybrid manifest");
}

/// A policy for the `web` container the boundary fixtures declare.
fn web_policy(repo: &Path, user: &str, home: &str) -> EffectiveContainerPolicy {
    let mut policy = crate::runner::test_support::effective_container_policy(
        "web",
        "demo-web",
        "app",
        repo.join("compose.yml"),
    );
    policy.repo_root = repo.to_path_buf();
    policy.workspace_user = Some(user.to_owned());
    policy.workspace_home = Some(home.to_owned());
    policy
}

fn container_mode_manifest(repo: &Path) {
    std::fs::write(
        repo.join("effigy.toml"),
        r#"[containers]
default = "web"

[containers.web]
primary_service = "app"
working_dir = "/workspace"

[containers.web.services.app]
catalog = "node"

[systems]
default = "dev"

[systems.dev]
default_workspace = "app"

[systems.dev.workspaces.app]
container = "web"
working_dir = "/workspace"
"#,
    )
    .expect("container-mode manifest");
}

#[test]
fn managed_guest_tabs_verify_across_non_bringup_routes_on_held_dev_container() {
    use effigy_containers::environment::{
        activate, activate_with, reconcile, Applied, BackendError, BackendKind, BackendReason,
        BackendSelection, Retention, Session, Up,
    };
    use effigy_containers::policy::render;
    use effigy_kernel::run::{AttachMode, GuestPublicationReceipt};
    use effigy_runtime_plan::RuntimeActivationRoute;
    use std::os::unix::fs::PermissionsExt;

    let _lock = crate::contract_test_support::lock_test();
    let _ambient = crate::contract_test_support::clean_fixture_environment();
    let home = Fixture::new("managed-guest-routes-home-").unwrap();
    let bin = home.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let repo = fixture("managed-guest-routes").canonicalize().unwrap();
    container_mode_manifest(&repo);

    let docker_log = home.path().join("docker-calls");
    let docker = bin.join("docker");
    let initial_policy = effigy_containers::load_container_policy(&repo, Some("web")).unwrap();
    let stub = format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
subcmd=""
for arg in "$@"; do
  case "$arg" in
    up|down|ps|inspect|exec) subcmd="$arg"; break ;;
  esac
done
case "$subcmd" in
  ps)
    case " $* " in
      *' --format '*)
        printf '{project}-app-1\tUp 10 seconds\t\t{project}\t{repo}\tapp\tFalse\n'
        ;;
    esac
    ;;
  inspect)
    printf '[{{"Id":"{id}","Name":"/{project}-app-1","State":{{"Status":"running","Running":true,"ExitCode":0}},"Config":{{"Labels":{{"com.docker.compose.project":"{project}","com.docker.compose.service":"app","com.docker.compose.oneoff":"False","com.docker.compose.project.working_dir":"{repo}","com.effigy.checkout":"{repo}"}}}},"Mounts":[{{"Type":"bind","Source":"{repo}","Destination":"/workspace","RW":true}}],"NetworkSettings":{{"Ports":{{}}}}}}]\n'
    ;;
  exec)
    for arg in "$@"; do
      case "$arg" in
        *effigy-workspace-identity*)
          printf '501\n20\n'
          exit 0
          ;;
        *effigy-named-volume-mounts*)
          printf '1 0 0:1 / /workspace/.effigy/state rw - ext4 /dev/a rw\n2 0 0:2 / /workspace/.effigy/secrets rw - ext4 /dev/b rw\n3 0 0:3 / /workspace/node_modules rw - ext4 /dev/c rw\n4 0 0:4 / /app/.effigy/state rw - ext4 /dev/d rw\n5 0 0:5 / /app/.effigy/secrets rw - ext4 /dev/e rw\n6 0 0:6 / /app/node_modules rw - ext4 /dev/f rw\n7 0 0:7 / /home/dev/.local/share/pnpm/store rw - ext4 /dev/g rw\n'
          exit 0
          ;;
        *effigy-perm-inspect-batch*|*effigy-perm-find-batch*|*effigy-perm-access-batch*)
          marker=""
          for item in "$@"; do
            case "$item" in
              effigy-perm-inspect-batch|effigy-perm-find-batch|effigy-perm-access-batch) marker="$item"; continue ;;
            esac
            case "$marker:$item" in
              effigy-perm-inspect-batch:/*) printf 'dir 501 20 755\n' ;;
              effigy-perm-find-batch:/*) printf 'clean\n' ;;
              effigy-perm-access-batch:/*) printf 'ready\n' ;;
            esac
          done
          exit 0
          ;;
      esac
    done
    ;;
esac
exit 0
"#,
        log = docker_log.display(),
        project = initial_policy.project_name,
        repo = repo.display(),
        id = HOST_CONTAINER_ID,
    );
    std::fs::write(&docker, stub).unwrap();
    let mut perms = std::fs::metadata(&docker).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&docker, perms).unwrap();

    let _env = EnvGuard::set_many(&[
        ("PATH", Some(format!("{}:/bin:/usr/bin", bin.display()))),
        ("HOME", Some(home.path().display().to_string())),
        (
            "EFFIGY_TEST_CONTAINERS_HOME",
            Some(home.path().join(".effigy").display().to_string()),
        ),
        ("EFFIGY_COMPOSE_BACKEND", Some("docker".to_owned())),
    ]);

    let policy = render::prepare_resolved(&initial_policy).unwrap();
    let ctx = crate::runner::environment::context(&repo).unwrap();
    let env = crate::runner::environment::env_ref(&policy).unwrap();
    let backend = BackendSelection {
        kind: BackendKind::DockerEngine,
        engine: effigy_containers::BackendId::docker_compose(),
        context: "fixture".into(),
        reason: BackendReason::ManifestDriver("docker".into()),
    };
    let up = || Up {
        render: policy.render.as_ref().map(|render| &render.closure),
        project: &policy.project_name,
        backend: &backend,
        retention: Retention::Held,
        workdir: &repo,
        primary_service: &policy.primary_service,
        compose_files: &policy.compose_files,
    };

    let managed = Session::begin(&ctx, &env, "dev:container").unwrap();
    let apply = reconcile(&ctx, &env, up(), || Ok(())).unwrap();
    assert_eq!(apply.applied, Applied::Reconciled);

    let mut guest = guest();
    let artifact = artifact(&repo, "managed workspace executable");
    activate_with(
        &ctx,
        &env,
        &[(
            managed.id(),
            AttachMode::Exclusive {
                stop_on_release: true,
            },
        )],
        |run| {
            run.publish_guest_with(|fence| {
                let prepared = prepare_workspace_guest(
                    &mut guest,
                    &artifact,
                    crate::runner::workspace_command::artifact_plan::LinuxWorkspaceTarget::X86_64Gnu,
                    WorkspacePrepareFacts {
                        repo_root: &repo,
                        policy: &policy,
                        operator_workspace: operator_workspace_for_policy(&repo, &policy).unwrap(),
                        backend: crate::runner::workspace_client::context::WorkspaceBackendDescriptor {
                            kind: "fake".into(),
                            profile: "default".into(),
                            runtime: None,
                            vm_type: None,
                        },
                        container: Some(container_identity()),
                        environment: fence.clone(),
                        artifact_install_identity: None,
                    },
                )
                .map_err(|error| BackendError::Uncertain(error.to_string()))?
                .unwrap();
                Ok(GuestPublicationReceipt {
                    environment: fence.clone(),
                    container_id: prepared.activation.container.container_id,
                    vm_boot_id: prepared.activation.container.vm_boot_id,
                    artifact_digest: prepared.binary.digest,
                    context_generation: prepared.context_generation,
                })
            })
        },
    )
    .unwrap();
    let published = read_published_context(&mut guest).unwrap().unwrap();
    let expected = published.context.activation.environment;
    std::fs::write(&docker_log, "").unwrap();

    // Every non-bring-up route exercised through `activate_container_runtime_for_task`
    // must reuse the unchanged render and avoid bumping environment generation under
    // live guest panes.
    for route in [
        RuntimeActivationRoute::Task,
        RuntimeActivationRoute::Exec,
        RuntimeActivationRoute::Rhai,
        RuntimeActivationRoute::Deferral,
        RuntimeActivationRoute::DataSeed,
    ] {
        let observed = effigy_containers::load_container_policy(&repo, Some("web")).unwrap();
        let activation =
            crate::runner::container_runtime_prep::activate_container_runtime_for_task(
                &repo,
                &observed,
                crate::runner::container_runtime_prep::ActivationRequest {
                    container_name: Some("web"),
                    repo_override: Some(repo.clone()),
                    route,
                    session_context:
                        crate::runner::runtime_session_context::RuntimeSessionContext::default(),
                    reconcile_shared_services: true,
                },
            )
            .unwrap_or_else(|error| panic!("{route:?} activation failed: {error}"));
        let environment = environment_generation(&activation.policy).unwrap();
        assert_eq!(environment, expected, "{route:?} bumped active fence");
        verify_pinned_guest_binary(&mut guest, &LiveWorkspaceEntry { environment })
            .expect("guest pane still verifies while non-bringup activation holds env");
        drop(activation);
        let settled_environment = environment_generation(&policy).unwrap();
        assert_eq!(
            settled_environment, expected,
            "{route:?} closeout changed fence"
        );
        verify_pinned_guest_binary(
            &mut guest,
            &LiveWorkspaceEntry {
                environment: settled_environment,
            },
        )
        .expect("guest pane still verifies after non-bringup activation settles");
    }

    let calls = std::fs::read_to_string(&docker_log).unwrap_or_default();
    assert!(
        !calls.lines().any(|line| line.contains(" up ")),
        "reused held non-bring-up activations must not invoke compose up: {calls}"
    );

    // Genuine container replacement still detects and refuses the older guest context.
    let mut replaced_guest = guest
        .clone()
        .with_container(observed_identity(&"e".repeat(64)));
    let error = super::task_invocation_detail(
        verify_pinned_guest_binary(
            &mut replaced_guest,
            &LiveWorkspaceEntry {
                environment: expected.clone(),
            },
        )
        .expect_err("replaced container id must fail verification"),
    );
    assert!(error.contains("prepared for container"), "{error}");
    assert!(error.contains(HOST_REPREPARE_COMMAND), "{error}");

    // Genuine out-of-band reactivation still invalidates the older guest fence.
    managed.close();
    reconcile(&ctx, &env, up(), || Ok(())).unwrap();
    activate(&ctx, &env, &[]).unwrap();
    let environment = environment_generation(&policy).unwrap();
    let error = verify_pinned_guest_binary(
        &mut guest,
        &LiveWorkspaceEntry {
            environment: environment.clone(),
        },
    )
    .unwrap_err();
    assert_eq!(
        super::task_invocation_detail(error),
        format!(
            "workspace context generation {} was prepared for environment `{}` generation `{}`, but `{}` is now at generation `{}`; run `{HOST_REPREPARE_COMMAND}` on the host to re-prepare the workspace",
            published.generation,
            expected.resource_id,
            expected.generation,
            environment.resource_id,
            environment.generation
        )
    );
}

#[test]
fn a_declared_workspace_is_the_container_mode_boundary() {
    let repo = fixture("container-boundary");
    container_mode_manifest(&repo);
    let policy = web_policy(&repo, "dev", "/home/dev");
    let workspace = operator_workspace_for_policy(&repo, &policy)
        .expect("resolve")
        .expect("a declared workspace is container mode");
    assert_eq!(workspace.user, "dev");
    assert_eq!(workspace.home, "/home/dev");
    assert_eq!(workspace.guest_checkout, "/workspace");
}

#[test]
fn conflicting_workspace_bindings_refuse_policy_prepare_and_both_entry_adapters() {
    let _env = EnvGuard::set_many(&[("EFFIGY_TEST_SKIP_WORKSPACE_EFFIGY_HANDOFF", None)]);
    let repo = fixture("conflicting-workspaces");
    container_mode_manifest(&repo);
    let mut manifest = std::fs::read_to_string(repo.join("effigy.toml")).unwrap();
    manifest.push_str(
        "\n[systems.dev.workspaces.alt]\ncontainer = 'web'\nworking_dir = '/alternate'\n",
    );
    std::fs::write(repo.join("effigy.toml"), manifest).unwrap();
    let policy = web_policy(&repo, "dev", "/home/dev");
    let selected = crate::runner::workspace_command::resolve_public_workspace_container(
        &repo,
        Some("dev"),
        Some("alt"),
        "workspace",
    )
    .unwrap();
    assert_eq!(selected.as_deref(), Some("web"));
    let override_config = effigy_manifest::ManifestWorkspaceConfig {
        container: Some(effigy_manifest::ManifestWorkspaceContainerRef::Named(
            "web".to_owned(),
        )),
        working_dir: Some("/alternate".to_owned()),
        ..Default::default()
    };
    for override_config in [None, Some(&override_config)] {
        let error = effigy_containers::load_container_policy_with_workspace(
            &repo,
            Some("web"),
            override_config,
        )
        .expect_err("a selected override must not bypass conflicting declarations")
        .to_string();
        assert!(error.contains("conflicting operator workspaces"), "{error}");
    }
    let prepare = super::super::publish_workspace_guest(&repo, &policy)
        .unwrap_err()
        .to_string();
    let entry = super::super::ensure_workspace_effigy_available_for_policy(&repo, &policy, None)
        .unwrap_err()
        .to_string();
    let origin = std::time::Instant::now();
    let mut budget = crate::runner::exec_command::BoundedCommandBudget::new(
        origin,
        origin + std::time::Duration::from_secs(60),
        4096,
        4096,
    );
    let bounded = super::super::ensure_workspace_effigy_available_for_policy_bounded(
        &repo,
        &policy,
        HOST_CONTAINER_ID,
        &mut budget,
    )
    .unwrap_err()
    .to_string();
    for error in [prepare, entry, bounded] {
        assert!(
            error.contains("dev/app") && error.contains("dev/alt"),
            "{error}"
        );
        assert!(error.contains(HOST_REPREPARE_COMMAND), "{error}");
    }
    assert!(
        !repo.join(".effigy").exists(),
        "a refused selection writes no host state or rendered output"
    );
}

#[test]
fn a_declared_custom_workspace_without_identity_refuses_instead_of_becoming_hybrid() {
    let _env = EnvGuard::set_many(&[("EFFIGY_TEST_SKIP_WORKSPACE_EFFIGY_HANDOFF", None)]);
    let repo = fixture("missing-workspace-identity");
    std::fs::write(
        repo.join("compose.yml"),
        "services:\n  app:\n    image: custom:fixture\n",
    )
    .unwrap();
    std::fs::write(repo.join("effigy.toml"), "[containers]\ndefault = 'web'\n[containers.web]\ncompose_file = 'compose.yml'\nprimary_service = 'app'\nworking_dir = '/workspace'\n[systems]\ndefault = 'dev'\n[systems.dev]\ndefault_workspace = 'app'\n[systems.dev.workspaces.app]\ncontainer = 'web'\nworking_dir = '/workspace'\n").unwrap();
    let mut policy = crate::runner::test_support::load_fixture_policy(&repo, Some("web")).unwrap();
    assert!(policy.workspace_user.is_none() && policy.workspace_home.is_none());
    let rendered = policy.read_compose(&policy.compose_files[0]).unwrap();
    assert!(
        rendered.contains("/workspace/.effigy/state:ro"),
        "{rendered}"
    );
    for (user, home) in [
        (None, None),
        (Some("dev"), None),
        (None, Some("/home/dev")),
        (Some(""), Some("/home/dev")),
        (Some("dev"), Some("")),
        (Some("dev"), Some("relative/home")),
    ] {
        policy.workspace_user = user.map(str::to_owned);
        policy.workspace_home = home.map(str::to_owned);
        let prepare = super::super::publish_workspace_guest(&repo, &policy)
            .unwrap_err()
            .to_string();
        let entry =
            super::super::ensure_workspace_effigy_available_for_policy(&repo, &policy, None)
                .unwrap_err()
                .to_string();
        let origin = std::time::Instant::now();
        let mut budget = crate::runner::exec_command::BoundedCommandBudget::new(
            origin,
            origin + std::time::Duration::from_secs(60),
            4096,
            4096,
        );
        let bounded = super::super::ensure_workspace_effigy_available_for_policy_bounded(
            &repo,
            &policy,
            HOST_CONTAINER_ID,
            &mut budget,
        )
        .unwrap_err()
        .to_string();
        for error in [prepare, entry, bounded] {
            assert!(error.contains("no usable workspace identity"), "{error}");
            assert!(
                error.contains("`user`") && error.contains("`home`"),
                "{error}"
            );
            assert!(error.contains(HOST_REPREPARE_COMMAND), "{error}");
        }
    }
    assert!(
        !repo.join(".effigy").exists(),
        "an identity refusal writes no host state or rendered output"
    );
}

fn host_only_workspace_manifest(repo: &Path, identity: &str, catalog: &str, tasks: &str) {
    let (hybrid_workdir, data_from) = if catalog == "node" {
        ("/app", "")
    } else {
        ("/tmp", "data_from = \"stack\"")
    };
    std::fs::write(
        repo.join("effigy.toml"),
        format!(
            r#"
[systems]
default = "dev"

[systems.dev]
default_workspace = "app"

[systems.dev.workspaces.app]
container = "stack"
working_dir = "/app"
user = "dev"
home = "/home/dev"

[systems.dev.workspaces.hybrid]
container = "hybrid"
working_dir = "{hybrid_workdir}"
{identity}

[containers.stack]
primary_service = "app"

[containers.stack.services.app]
catalog = "node"

[containers.stack.services.cache]
catalog = "redis"

[containers.hybrid]
{data_from}
primary_service = "cache"

[containers.hybrid.services.cache]
catalog = "{catalog}"

{tasks}
"#
        ),
    )
    .unwrap();
}

const HOST_ONLY_DEV: &str = r#"
[tasks.dev]
mode = "tui"
workspace = "hybrid"
container_lifecycle = true
concurrent = [
  { role = "lifecycle" },
  { name = "bootstrap", run = "true", run_in = "host" },
]
"#;

#[test]
fn host_only_operator_workspace_skips_publication_and_entry_beside_a_guest_workspace() {
    let _env = EnvGuard::set_many(&[("EFFIGY_TEST_SKIP_WORKSPACE_EFFIGY_HANDOFF", None)]);
    let repo = fixture("host-only-workspace");
    host_only_workspace_manifest(&repo, "", "redis", HOST_ONLY_DEV);
    let hybrid = crate::runner::test_support::load_fixture_policy(&repo, Some("hybrid")).unwrap();
    assert_eq!(hybrid.data_from.as_deref(), Some("stack"));
    assert_eq!(operator_workspace_for_policy(&repo, &hybrid).unwrap(), None);
    assert!(publish_workspace_guest(&repo, &hybrid).unwrap().is_none());
    super::super::ensure_workspace_effigy_available_for_policy(&repo, &hybrid, None).unwrap();
    let origin = std::time::Instant::now();
    let mut budget = crate::runner::exec_command::BoundedCommandBudget::new(
        origin,
        origin + std::time::Duration::from_secs(60),
        4096,
        4096,
    );
    super::super::ensure_workspace_effigy_available_for_policy_bounded(
        &repo,
        &hybrid,
        HOST_CONTAINER_ID,
        &mut budget,
    )
    .unwrap();
    assert!(!repo.join(".effigy/state").exists());

    let stack = crate::runner::test_support::load_fixture_policy(&repo, Some("stack")).unwrap();
    let workspace = operator_workspace_for_policy(&repo, &stack)
        .unwrap()
        .unwrap();
    assert_eq!((&*workspace.user, &*workspace.home), ("dev", "/home/dev"));
    let artifact = artifact(&repo, "sibling workspace guest");
    let mut guest = guest();
    let prepared = prepare_workspace_guest(
        &mut guest,
        &artifact,
        crate::runner::workspace_command::artifact_plan::LinuxWorkspaceTarget::X86_64Gnu,
        WorkspacePrepareFacts {
            repo_root: &repo,
            policy: &stack,
            operator_workspace: Some(workspace),
            backend: crate::runner::workspace_client::context::WorkspaceBackendDescriptor {
                kind: "fake".to_owned(),
                profile: "default".to_owned(),
                runtime: None,
                vm_type: None,
            },
            container: Some(container_identity()),
            environment: local_fence(&stack.name),
            artifact_install_identity: None,
        },
    )
    .unwrap()
    .expect("the sibling publishes its guest");
    assert_eq!(prepared.paths.guest_checkout, "/app");
    let mut sibling_entry = entry();
    sibling_entry.environment.resource_id = format!("env:{}", stack.name);
    verify_pinned_guest_binary(&mut guest, &sibling_entry).unwrap();
}

#[test]
fn identity_free_operator_workspace_requires_host_placement_across_tasks_and_profiles() {
    let repo = fixture("mixed-workspace");
    for tasks in [
        HOST_ONLY_DEV.replace(", run_in = \"host\"", ""),
        HOST_ONLY_DEV.replace("run_in = \"host\"", "run_in = \"container\""),
        HOST_ONLY_DEV.replace("run_in = \"host\"", "run_in = \"either\""),
        HOST_ONLY_DEV.replace("container_lifecycle = true", "container_lifecycle = false"),
        format!(
            "{HOST_ONLY_DEV}\n[tasks.dev.profiles.guest]\nconcurrent = [{{ role = 'shell' }}]\n"
        ),
        format!("{HOST_ONLY_DEV}\n[tasks.guest]\nworkspace = 'hybrid'\nrun = 'true'\n"),
        r#"
[tasks.dev]
mode = "tui"
workspace = "hybrid"
container_lifecycle = true
run = "true"
"#
        .to_owned(),
    ] {
        host_only_workspace_manifest(&repo, "", "redis", &tasks);
        let policy =
            crate::runner::test_support::load_fixture_policy(&repo, Some("hybrid")).unwrap();
        let error = operator_workspace_for_policy(&repo, &policy)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("no usable workspace identity"),
            "{tasks}: {error}"
        );
        assert!(error.contains(HOST_REPREPARE_COMMAND), "{error}");
    }
}

#[test]
fn host_only_tasks_cannot_hide_malformed_operator_workspace_identity() {
    let repo = fixture("malformed-host-only-workspace");
    for (identity, catalog) in [
        ("user = ''\nhome = ''", "redis"),
        ("user = 'dev'", "redis"),
        ("home = '/home/dev'", "redis"),
        ("user = 'dev'\nhome = 'relative'", "redis"),
        ("user = ''\nhome = '/home/dev'", "node"),
        ("user = 'dev'", "node"),
    ] {
        host_only_workspace_manifest(&repo, identity, catalog, HOST_ONLY_DEV);
        let policy =
            crate::runner::test_support::load_fixture_policy(&repo, Some("hybrid")).unwrap();
        let error = operator_workspace_for_policy(&repo, &policy)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("no usable workspace identity"),
            "{identity}: {error}"
        );
        assert!(error.contains(HOST_REPREPARE_COMMAND), "{error}");
    }

    host_only_workspace_manifest(&repo, "", "node", HOST_ONLY_DEV);
    let policy = crate::runner::test_support::load_fixture_policy(&repo, Some("hybrid")).unwrap();
    let workspace = operator_workspace_for_policy(&repo, &policy)
        .unwrap()
        .unwrap();
    assert_eq!((&*workspace.user, &*workspace.home), ("node", "/home/node"));
}

#[test]
fn explicitly_selected_non_default_workspaces_prepare_and_verify_the_guest() {
    for (system, default_workspace) in [("dev", true), ("audit", true), ("dev", false)] {
        let repo = fixture("selected-workspace");
        container_mode_manifest(&repo);
        let mut manifest = std::fs::read_to_string(repo.join("effigy.toml")).unwrap();
        if !default_workspace {
            manifest = manifest.replace("default_workspace = \"app\"\n", "");
        }
        manifest.push_str("\n[containers.other]\nprimary_service = 'app'\nworking_dir = '/alternate'\n[containers.other.services.app]\ncatalog = 'node'\n[containers.service_only]\nprimary_service = 'app'\nworking_dir = '/service'\n[containers.service_only.services.app]\ncatalog = 'node'\n");
        if system == "audit" {
            manifest.push_str("\n[systems.audit]\ndefault_workspace = 'app'\n[systems.audit.workspaces.app]\ncontainer = 'web'\n");
        }
        manifest.push_str(&format!("\n[systems.{system}.workspaces.alt]\ncontainer = 'other'\nworking_dir = '/alternate'\nuser = 'selected'\nhome = '/home/selected'\n"));
        std::fs::write(repo.join("effigy.toml"), manifest).unwrap();
        let selected = crate::runner::workspace_command::resolve_public_workspace_container(
            &repo,
            Some(system),
            Some("alt"),
            "workspace",
        )
        .unwrap()
        .expect("selected container");
        assert_eq!(selected, "other");
        let mut policy = crate::runner::test_support::load_fixture_policy(&repo, Some(&selected))
            .expect("selected environment resolves its declared workspace policy");
        assert_eq!(policy.workspace_user.as_deref(), Some("selected"));
        assert_eq!(policy.workspace_home.as_deref(), Some("/home/selected"));
        let rendered = policy.read_compose(&policy.compose_files[0]).unwrap();
        assert!(
            rendered.contains("/alternate/.effigy/state:ro"),
            "{rendered}"
        );
        assert!(
            rendered.contains("/alternate/.effigy/secrets:ro"),
            "{rendered}"
        );
        let workspace = operator_workspace_for_policy(&repo, &policy).unwrap();
        assert_eq!(workspace.as_ref().unwrap().guest_checkout, "/alternate");
        // Both entry adapters must reach the activation fence instead of
        // treating this selected container as a hybrid service.
        let error =
            super::super::ensure_workspace_effigy_available_for_policy(&repo, &policy, None)
                .expect_err("an unprepared non-default workspace must refuse")
                .to_string();
        assert!(error.contains("no activation record"), "{system}: {error}");
        let origin = std::time::Instant::now();
        let mut budget = crate::runner::exec_command::BoundedCommandBudget::new(
            origin,
            origin + std::time::Duration::from_secs(60),
            4096,
            4096,
        );
        let error = super::super::ensure_workspace_effigy_available_for_policy_bounded(
            &repo,
            &policy,
            HOST_CONTAINER_ID,
            &mut budget,
        )
        .expect_err("bounded entry also needs a prepared activation")
        .to_string();
        assert!(error.contains("no activation record"), "{system}: {error}");
        let artifact = artifact(&repo, "pinned selected workspace guest");
        let mut guest = guest();
        let prepared = prepare_workspace_guest(
            &mut guest,
            &artifact,
            crate::runner::workspace_command::artifact_plan::LinuxWorkspaceTarget::X86_64Gnu,
            WorkspacePrepareFacts {
                repo_root: &repo,
                policy: &policy,
                operator_workspace: workspace,
                backend: crate::runner::workspace_client::context::WorkspaceBackendDescriptor {
                    kind: "fake".to_owned(),
                    profile: "default".to_owned(),
                    runtime: None,
                    vm_type: None,
                },
                container: Some(container_identity()),
                environment: local_fence(&policy.name),
                artifact_install_identity: None,
            },
        )
        .unwrap()
        .expect("selected workspace prepares a guest and immutable context");
        assert_eq!(prepared.paths.guest_checkout, "/alternate");
        let mut selected_entry = entry();
        selected_entry.environment.resource_id = format!("env:{}", policy.name);
        verify_pinned_guest_binary(&mut guest, &selected_entry)
            .expect("prepared selected workspace verifies");
        guest = guest.with_container(observed_identity(&"a1".repeat(32)));
        let error = verify_pinned_guest_binary(&mut guest, &selected_entry)
            .unwrap_err()
            .to_string();
        assert!(error.contains(HOST_REPREPARE_COMMAND), "{error}");
        policy.name = "service_only".to_owned();
        assert!(
            operator_workspace_for_policy(&repo, &policy)
                .unwrap()
                .is_none(),
            "an unrelated service with a catalog user remains hybrid"
        );
    }
}

#[test]
fn hybrid_entry_needs_no_prepared_guest_and_no_activation() {
    let repo = fixture("hybrid-entry");
    hybrid_manifest(&repo);
    // A catalog service's default identity resolves a user, but no operator
    // workspace is declared: the entry path must not require a guest, a
    // published context or an environment record.
    let policy = web_policy(&repo, "node", "/home/node");
    assert_eq!(
        operator_workspace_for_policy(&repo, &policy).expect("hybrid resolves no guest"),
        None,
        "catalog defaults do not promote hybrid mode to container mode"
    );
    crate::runner::workspace_command::ensure_workspace_effigy_available_for_policy(
        &repo, &policy, None,
    )
    .expect("hybrid entry has nothing to verify");
    assert!(
        !repo.join(".effigy/state").exists(),
        "hybrid entry must not create an environment record"
    );
}

#[test]
fn container_mode_entry_refuses_without_an_activation_before_touching_the_guest() {
    let repo = fixture("entry-no-activation");
    container_mode_manifest(&repo);
    let policy = web_policy(&repo, "dev", "/home/dev");
    let error = super::task_invocation_detail(
        crate::runner::workspace_command::ensure_workspace_effigy_available_for_policy(
            &repo, &policy, None,
        )
        .expect_err("a workspace with no activated environment has no fence"),
    );
    assert_eq!(
        error,
        format!(
            "environment `web` has no activation record, so the workspace context has no environment generation to fence; run `{HOST_REPREPARE_COMMAND}` on the host"
        )
    );
    assert!(
        !repo.join(".effigy/state").exists(),
        "refusal must not create an activation record"
    );
}

// ------------------------------------------------- identity probe parsing

#[test]
fn the_identity_probe_uses_only_the_verified_backend_container_id() {
    // The backend binds this exact exec target even when a cgroup namespace
    // hides its id or a configured hostname claims another container's id.
    let rendered = format!(
        "cgroup=0::/\nboot=boot-a\nhostname={}\ncontainer={}\nplatform=x86_64\nlibc=gnu\n",
        &HOST_CONTAINER_ID[..12],
        HOST_CONTAINER_ID,
    );
    let replacement = "a1".repeat(32);
    let parsed = parse_container_identity(&rendered, &replacement).expect("verified binding");
    assert_eq!(parsed.container_id, replacement);
    assert!(!container_identity().container_matches(&parsed));
    for unverified in ["", &HOST_CONTAINER_ID[..12], "app"] {
        assert!(parse_container_identity(&rendered, unverified).is_err());
    }
}

#[test]
fn a_guest_that_reports_nothing_is_not_a_container_identity() {
    let error = super::task_invocation_detail(
        parse_container_identity("boot=\nhostname=\nplatform=\n", HOST_CONTAINER_ID)
            .expect_err("no identity"),
    );
    assert_eq!(
        error,
        "the container identity probe requires a verified full backend id, boot id and platform"
    );
}

#[test]
fn a_multi_megabyte_executable_is_authenticated_without_reading_its_bytes() {
    let repo = fixture("large-artifact");
    let _env = EnvGuard::set_many(&[(
        EFFIGY_WORKSPACE_ARTIFACT_SOURCE_ENV,
        Some("download".to_owned()),
    )]);
    let guest_root =
        Fixture::process_lifetime("effigy-workspace-guest-large-").expect("guest root");
    let mut guest = DiskGuest::new(guest_root.clone(), container_identity());
    let mut bytes = vec![0u8; 4 * 1024 * 1024];
    bytes[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    let artifact = artifact_bytes(&repo, &bytes);
    let prepared = prepare_disk(&repo, &mut guest, &artifact, Some(operator_workspace()))
        .expect("prepare a multi-megabyte guest");
    assert_eq!(
        guest
            .file_sha256(&binary_path(&prepared.binary.digest))
            .unwrap(),
        Some(hex_sha256(&bytes)),
        "the installed bytes match the pinned digest"
    );
    let mut counting = CountingGuest {
        inner: &mut guest,
        bytes: 0,
    };
    verify_pinned_guest_binary(&mut counting, &entry()).expect("the large guest authenticates");
    assert!(
        counting.bytes < 2048,
        "an ordinary bounded command pays for the context and one digest line, not the \
         executable's {} bytes: it read {}",
        bytes.len(),
        counting.bytes
    );
    let _ = std::fs::remove_dir_all(guest_root);
}

// ------------------------------------------------------ live executable proof

/// The brief's required proof: publishing a new artifact never replaces a live
/// guest executable. This holds a *running* process across publication, on a
/// real filesystem, with no container or VM.
#[test]
fn publishing_a_new_artifact_never_replaces_a_live_guest_executable() {
    let repo = fixture("live-proof");
    let _env = EnvGuard::set_many(&[(
        EFFIGY_WORKSPACE_ARTIFACT_SOURCE_ENV,
        Some("download".to_owned()),
    )]);
    let guest_root =
        Fixture::process_lifetime("effigy-workspace-guest-live-root-").expect("guest root");
    let mut guest = DiskGuest::new(guest_root.clone(), container_identity());
    // Artifact A is a real program: it prints the digest of the bytes it is
    // running from and then waits, so the test can publish while it runs.
    let artifact_a = script_artifact(&repo, "generation-a");
    let first = prepare_disk(&repo, &mut guest, &artifact_a, Some(operator_workspace()))
        .expect("first prepare");
    let first_executable = binary_path(&first.binary.digest);
    let entered = guest.host_path(ENTRY_PATH).expect("entry path");
    let mut running = Command::new(&entered)
        .arg("hold")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn_owned()
        .expect("the published executable starts");
    let mut reported = String::new();
    {
        use std::io::BufRead;
        let stdout = running.stdout.take().expect("child stdout");
        let mut reader = std::io::BufReader::new(stdout);
        reader
            .read_line(&mut reported)
            .expect("child reports itself");
    }
    assert_eq!(
        reported.trim(),
        "running generation-a",
        "the running process started from A's bytes"
    );
    // The live executable's identity before publication: its bytes and the
    // moment they were last written.
    let live_path = guest
        .host_path(&first_executable)
        .expect("live executable path");
    let before_bytes = std::fs::read(&live_path).expect("old bytes");
    let before_digest = sha256_text(&before_bytes);
    let before_modified = std::fs::metadata(&live_path)
        .and_then(|metadata| metadata.modified())
        .expect("live executable mtime");
    let live_pid = running.id();
    eprintln!(
        "live proof: head={} pid={} executable={} sha256={} mtime={:?}",
        std::env::var("EFFIGY_LIVE_PROOF_HEAD").unwrap_or_else(|_| "head-unset".to_owned()),
        live_pid,
        live_path.display(),
        before_digest,
        before_modified
            .duration_since(std::time::UNIX_EPOCH)
            .expect("mtime after epoch"),
    );
    // Publish artifact B while A runs.
    let before = before_bytes.clone();
    let artifact_b = script_artifact(&repo, "generation-b");
    let second = prepare_disk(&repo, &mut guest, &artifact_b, Some(operator_workspace()))
        .expect("second prepare");
    assert_ne!(first.binary.digest, second.binary.digest);
    // The running process is untouched: it is still alive, and the file it
    // resolved is byte-identical.
    assert!(
        running.try_wait().expect("poll").is_none(),
        "publication must not disturb the running executable"
    );
    let after = std::fs::read(&live_path).expect("old bytes");
    assert_eq!(before, after, "the live executable's bytes never change");
    let after_digest = sha256_text(&after);
    let after_modified = std::fs::metadata(&live_path)
        .and_then(|metadata| metadata.modified())
        .expect("live executable mtime");
    assert_eq!(
        (before_digest.as_str(), before_modified),
        (after_digest.as_str(), after_modified),
        "the live executable's digest and mtime never change"
    );
    assert!(
        running
            .try_wait()
            .expect("poll after publication")
            .is_none(),
        "the process that started from those bytes is still running"
    );
    eprintln!(
        "live proof: after publication sha256={} mtime={:?} still-running=true",
        after_digest,
        after_modified
            .duration_since(std::time::UNIX_EPOCH)
            .expect("mtime after epoch"),
    );
    // A new invocation resolves the new generation through the entry path.
    let fresh = Command::new(&entered)
        .arg("report")
        .output_owned()
        .expect("a fresh invocation starts");
    assert!(fresh.status.success());
    assert_eq!(
        String::from_utf8_lossy(&fresh.stdout).trim(),
        "running generation-b",
        "a new invocation runs the newly published generation"
    );
    assert_eq!(
        std::fs::read_link(&entered).expect("entry link"),
        guest
            .host_path(&binary_path(&second.binary.digest))
            .unwrap()
    );
    assert!(
        guest
            .host_path(&first_executable)
            .map(|path| path.is_file())
            .unwrap_or(false),
        "the superseded generation stays on disk for the run that holds it"
    );
    eprintln!(
        "live proof: fresh invocation ran {} and entry link names {}",
        String::from_utf8_lossy(&fresh.stdout).trim(),
        std::fs::read_link(&entered).expect("entry link").display()
    );
    // EOF releases the shell builtin without leaving a sleeping child. The
    // owned group guard also stops this exact fixture on an assertion unwind.
    drop(running.stdin.take());
    let exit = running
        .wait()
        .expect("the live guest exits after stdin EOF");
    assert!(exit.success(), "live guest exit: {exit}");
    assert!(running.group_closed(), "the live guest group is closed");
    eprintln!("live proof: stopped pid={live_pid} exit={exit} group-closed=true");
    let _ = std::fs::remove_dir_all(guest_root);
}

/// A pinned artifact fixture with arbitrary bytes.
fn artifact_bytes(repo: &Path, bytes: &[u8]) -> PathBuf {
    let path = repo.join("artifacts/effigy-x86_64-unknown-linux-gnu");
    std::fs::create_dir_all(path.parent().expect("artifact parent")).expect("artifact directory");
    std::fs::write(&path, bytes).expect("artifact bytes");
    std::fs::write(
        workspace_effigy_active_version_file(&path),
        format!("{}\n", effigy_core::build_info::active_version()),
    )
    .expect("active version");
    std::fs::write(
        workspace_artifact_receipt_path(&path),
        format!(
            "release_triple=x86_64-unknown-linux-gnu\nsha256={}\n",
            sha256_text(bytes)
                .strip_prefix("sha256:")
                .unwrap_or_default()
        ),
    )
    .expect("artifact receipt");
    path
}

/// An executable artifact whose bytes name their generation, so a running
/// process proves which bytes it started from.
fn script_artifact(repo: &Path, label: &str) -> PathBuf {
    let body = format!(
        "#!/bin/sh\n\
         printf 'running {label}\\n'\n\
         if [ \"$1\" = hold ]; then read -r release || :; fi\n"
    );
    let path = repo
        .join("artifacts")
        .join(format!("effigy-x86_64-unknown-linux-gnu-{label}"));
    std::fs::create_dir_all(path.parent().expect("artifact parent")).expect("artifact directory");
    std::fs::write(&path, &body).expect("artifact bytes");
    std::fs::write(
        workspace_effigy_active_version_file(&path),
        format!("{}\n", effigy_core::build_info::active_version()),
    )
    .expect("active version");
    std::fs::write(
        workspace_artifact_receipt_path(&path),
        format!(
            "release_triple=x86_64-unknown-linux-gnu\nsha256={}\n",
            sha256_text(body.as_bytes())
                .strip_prefix("sha256:")
                .unwrap_or_default()
        ),
    )
    .expect("artifact receipt");
    path
}

fn prepare_disk(
    repo: &Path,
    guest: &mut DiskGuest,
    artifact: &Path,
    workspace: Option<OperatorWorkspace>,
) -> Option<PreparedWorkspaceGuest> {
    let policy = policy(repo, workspace.is_some());
    prepare_workspace_guest(
        guest,
        artifact,
        crate::runner::workspace_command::artifact_plan::LinuxWorkspaceTarget::X86_64Gnu,
        WorkspacePrepareFacts {
            repo_root: repo,
            policy: &policy,
            operator_workspace: workspace,
            backend: crate::runner::workspace_client::context::WorkspaceBackendDescriptor {
                kind: "Docker Desktop".to_owned(),
                profile: "default".to_owned(),
                runtime: None,
                vm_type: None,
            },
            container: Some(container_identity()),
            environment: local_fence("dev"),
            artifact_install_identity: None,
        },
    )
    .expect("prepare")
}

// --------------------------------------------------------- entry fences

#[test]
fn entry_refuses_a_replaced_container_a_new_vm_boot_and_a_new_activation() {
    let repo = fixture("entry-fences");
    let _env = EnvGuard::set_many(&[(
        EFFIGY_WORKSPACE_ARTIFACT_SOURCE_ENV,
        Some("download".to_owned()),
    )]);
    let mut guest = guest();
    published(&repo, &mut guest);
    // A prepared workspace on the identity it was prepared for passes.
    verify_pinned_guest_binary(&mut guest, &entry()).expect("same instance verifies");
    // A replacement container: the hostname could be configured identically,
    // so only the id differs.
    let mut replaced = guest
        .clone()
        .with_container(observed_identity(&"a".repeat(64)));
    let before = replaced.tree_digest();
    let error = super::task_invocation_detail(
        verify_pinned_guest_binary(&mut replaced, &entry())
            .expect_err("a replaced container refuses at entry"),
    );
    assert!(error.contains("prepared for container"), "{error}");
    assert!(error.contains(HOST_REPREPARE_COMMAND));
    assert_guest_unchanged(&replaced, &before, "container id refusal");
    let mut musl_image = observed_identity(HOST_CONTAINER_ID);
    musl_image.libc = "musl".to_owned();
    let mut replaced_image = guest.clone().with_container(musl_image);
    let before = replaced_image.tree_digest();
    let error = super::task_invocation_detail(
        verify_pinned_guest_binary(&mut replaced_image, &entry())
            .expect_err("an image whose C library changed refuses at entry"),
    );
    assert!(error.contains("prepared for container"), "{error}");
    assert!(error.contains(HOST_REPREPARE_COMMAND));
    assert_guest_unchanged(&replaced_image, &before, "image mismatch refusal");
    // Another VM boot that retained the container filesystem.
    let mut booted_elsewhere = observed_identity(HOST_CONTAINER_ID);
    booted_elsewhere.vm_boot_id = "boot-after-reboot".to_owned();
    let mut rebooted = guest.clone().with_container(booted_elsewhere);
    let before = rebooted.tree_digest();
    let error = super::task_invocation_detail(
        verify_pinned_guest_binary(&mut rebooted, &entry())
            .expect_err("a new VM boot refuses at entry"),
    );
    assert!(error.contains("VM boot"), "{error}");
    assert!(error.contains(HOST_REPREPARE_COMMAND));
    assert_guest_unchanged(&rebooted, &before, "VM boot refusal");
    // A re-activation with unchanged files still advances the environment
    // generation, so the published context no longer matches.
    let reactivated = LiveWorkspaceEntry {
        environment: WorkspaceEnvironmentIdentity {
            resource_id: "env:dev".to_owned(),
            generation: "8".to_owned(),
        },
    };
    let before = guest.tree_digest();
    let error = super::task_invocation_detail(
        verify_pinned_guest_binary(&mut guest, &reactivated)
            .expect_err("a re-activated environment refuses at entry"),
    );
    assert!(error.contains("generation `7`"), "{error}");
    assert!(error.contains(HOST_REPREPARE_COMMAND));
    assert_guest_unchanged(&guest, &before, "generation refusal");
}

#[test]
fn entry_refuses_a_replacement_that_spoofs_the_old_hostname_and_cgroup() {
    let repo = fixture("spoofed-identity");
    let mut guest = guest();
    published(&repo, &mut guest);
    let rendered = format!(
        "cgroup=0::/docker/{HOST_CONTAINER_ID}\nboot={}\nhostname={}\nplatform=x86_64\nlibc=gnu\n",
        container_identity().vm_boot_id,
        &HOST_CONTAINER_ID[..12],
    );
    let replacement = parse_container_identity(&rendered, &"a1".repeat(32)).unwrap();
    guest = guest.with_container(replacement);
    let before = guest.tree_digest();
    let error = verify_pinned_guest_binary(&mut guest, &entry()).expect_err("replaced backend id");
    assert!(error.to_string().contains(HOST_REPREPARE_COMMAND));
    assert_eq!(before, guest.tree_digest(), "verification is read-only");
}

// ------------------------------------------------------- pinned closure

#[test]
fn the_context_pins_the_composed_task_closure_and_its_sources() {
    let repo = fixture("closure");
    let _env = EnvGuard::set_many(&[(
        EFFIGY_WORKSPACE_ARTIFACT_SOURCE_ENV,
        Some("download".to_owned()),
    )]);
    std::fs::create_dir_all(repo.join("fragments")).expect("fragment directory");
    std::fs::write(
        repo.join("effigy.toml"),
        "[manifest]\ninclude = [\"fragments/extra.toml\"]\n\n[tasks]\nroot = { run = \"true\" }\n",
    )
    .expect("manifest with an include");
    std::fs::write(
        repo.join("fragments/extra.toml"),
        "[tasks]\nincluded = { run = \"true\" }\n",
    )
    .expect("included fragment");
    std::fs::create_dir_all(repo.join(".effigy")).expect(".effigy directory");
    std::fs::write(
        repo.join(".effigy/sources.lock.json"),
        "{\"version\":1,\"sources\":{}}",
    )
    .expect("source lock");
    let mut guest = guest();
    published(&repo, &mut guest);
    let context = published_context(&mut guest);
    let kinds = context
        .sources
        .iter()
        .map(|pin| pin.kind.as_str())
        .collect::<Vec<_>>();
    assert!(kinds.contains(&"manifest"), "{kinds:?}");
    assert!(kinds.contains(&"source-lock"), "{kinds:?}");
    assert!(kinds.contains(&COMPOSED_MANIFEST_KIND), "{kinds:?}");
    let included = context
        .sources
        .iter()
        .find(|pin| pin.name == "fragments/extra.toml")
        .expect("the included fragment is pinned");
    assert_eq!(
        included.snapshot.as_deref(),
        Some("/workspace/fragments/extra.toml")
    );
    let composed = context
        .sources
        .iter()
        .find(|pin| pin.kind == COMPOSED_MANIFEST_KIND)
        .expect("composed manifest pin");
    assert_eq!(
        composed.snapshot.as_deref(),
        Some(snapshot_path(&composed.digest).as_str())
    );
    let rendered = guest
        .text(&snapshot_path(&composed.digest))
        .expect("the rendered snapshot is guest-readable");
    assert!(rendered.contains("included"), "{rendered}");
    assert_eq!(sha256_text(rendered.as_bytes()), composed.digest);
    assert_eq!(
        guest.mode(&snapshot_path(&composed.digest)),
        Some(0o444),
        "a rendered snapshot is read-only"
    );
    // The task list comes from the pinned closure, so a bundle- or
    // catalog-provided task is visible without refreshing a source.
    let before = guest.tree_digest();
    let mut checkout = FixtureCheckout::new(repo.clone());
    let mut reads = GuestLocalReads {
        context: &context,
        guest: &mut guest,
        checkout: &mut checkout,
    };
    assert_eq!(
        reads
            .read(&LocalRead::Tasks, context.generation)
            .expect("tasks"),
        LocalReadOutcome::Tasks(vec!["included".to_owned(), "root".to_owned()])
    );
    assert_eq!(before, guest.tree_digest(), "a local read writes nothing");
}

#[test]
fn a_pinned_source_closure_names_its_fragment_identity() {
    let _lock = crate::contract_test_support::lock_test();
    let root = Fixture::process_lifetime("effigy-workspace-fragment-identity-")
        .expect("fixture directory");
    std::fs::create_dir_all(root.join("manifest")).expect("fragment directory");
    std::fs::write(root.join("bundle.toml"), "[bundle]\nname = \"x\"\n").expect("descriptor");
    std::fs::write(root.join("manifest/tasks.toml"), "[tasks]\na = {}\n").expect("fragment");
    let first = manifest_fragment_digest(&root).expect("digest");
    assert!(first.starts_with("sha256:"));
    std::fs::write(root.join("manifest/tasks.toml"), "[tasks]\nb = {}\n").expect("fragment");
    let second = manifest_fragment_digest(&root).expect("digest");
    assert_ne!(first, second, "fragment bytes are part of the identity");
    let _ = std::fs::remove_dir_all(root);
}

// --------------------------------------------------- private host staging

#[test]
fn staged_host_bytes_are_private_exclusive_and_removed() {
    use std::os::unix::fs::PermissionsExt;
    let _lock = crate::contract_test_support::lock_test();
    let staged = stage_host_bytes(b"enrolment-secret").expect("stage");
    let path = staged.path().to_path_buf();
    let metadata = std::fs::metadata(&path).expect("staged file");
    assert_eq!(
        metadata.permissions().mode() & 0o777,
        0o600,
        "a staged file is owner-only from creation"
    );
    let directory = path.parent().expect("staging directory");
    assert_eq!(
        std::fs::metadata(directory)
            .expect("staging directory")
            .permissions()
            .mode()
            & 0o077,
        0,
        "the staging directory is private to this run"
    );
    assert_eq!(
        std::fs::read(&path).expect("staged bytes"),
        b"enrolment-secret"
    );
    drop(staged);
    assert!(!path.exists(), "the guard removes the staged bytes");
}

// ------------------------------------------------------- image libc family

/// An image that needs a musl artifact refuses Prepare when only the glibc
/// artifact exists: the bytes are authenticated, but for the wrong C library.
#[test]
fn a_musl_only_image_refuses_a_glibc_artifact() {
    let repo = fixture("musl-only");
    let mut guest = guest();
    let artifact = artifact(&repo, "pinned guest bytes");
    let policy = policy(&repo, true);
    let error = prepare_workspace_guest(
        &mut guest,
        &artifact,
        crate::runner::workspace_command::artifact_plan::LinuxWorkspaceTarget::X86_64Musl,
        WorkspacePrepareFacts {
            repo_root: &repo,
            policy: &policy,
            operator_workspace: Some(operator_workspace()),
            backend: crate::runner::workspace_client::context::WorkspaceBackendDescriptor {
                kind: "Docker Desktop".to_owned(),
                profile: "default".to_owned(),
                runtime: None,
                vm_type: None,
            },
            container: Some(container_identity()),
            environment: local_fence("dev"),
            artifact_install_identity: None,
        },
    )
    .expect_err("a glibc artifact cannot be published to a musl image")
    .to_string();
    assert!(error.contains("x86_64-unknown-linux-musl"), "{error}");
    assert!(error.contains("has no receipt naming target"), "{error}");
    assert!(
        guest.paths().is_empty(),
        "nothing is published for the wrong C library"
    );
}

#[test]
fn the_identity_probe_reports_the_image_c_library() {
    let musl = "cgroup=0::/ \nboot=boot-a\nhostname=app\nplatform=x86_64\n\
         libc_musl=/lib/ld-musl-x86_64.so.1\nlibc_glibc=\n";
    assert_eq!(
        parse_container_identity(musl, HOST_CONTAINER_ID)
            .expect("musl identity")
            .libc,
        "musl"
    );
    let glibc = "cgroup=0::/\nboot=boot-a\nhostname=app\nplatform=aarch64\n\
                 libc_musl=\nlibc_glibc=/lib/aarch64-linux-gnu/libc.so.6\n";
    assert_eq!(
        parse_container_identity(glibc, HOST_CONTAINER_ID)
            .expect("glibc identity")
            .libc,
        "gnu"
    );
    // Neither marker: the image's C library is unproven, and Prepare refuses
    // rather than guessing glibc.
    let unknown = "cgroup=0::/\nboot=boot-a\nhostname=app\nplatform=x86_64\n\
                   libc_musl=\nlibc_glibc=\n";
    let identity = parse_container_identity(unknown, HOST_CONTAINER_ID).expect("identity");
    assert_eq!(identity.libc, "");
    let error = crate::runner::workspace_command::artifact_plan::LinuxWorkspaceTarget::from_image(
        &identity.platform,
        &identity.libc,
    )
    .expect_err("an unproven libc refuses")
    .to_string();
    assert!(error.contains("no provable C library"), "{error}");
}

#[test]
fn interrupted_publication_skips_existing_context_documents() {
    let repo = fixture("orphan-context");
    let mut guest = guest();
    let artifact = artifact(&repo, "immutable executable");
    let first = prepare(
        &repo,
        &mut guest,
        &artifact,
        Some(operator_workspace()),
        container_identity(),
    )
    .unwrap();
    let orphan = first.context_generation + 1;
    let orphan_path = crate::runner::workspace_client::context::context_path(orphan);
    use crate::runner::workspace_client::context::GuestWorkspace;
    guest
        .write_file(
            &orphan_path,
            b"retained orphan from interrupted publication",
            0o444,
        )
        .unwrap();
    let rebuilt = rebuilt_artifact(&repo, "rebuilt executable");
    let next = prepare(
        &repo,
        &mut guest,
        &rebuilt,
        Some(operator_workspace()),
        container_identity(),
    )
    .unwrap();
    assert_eq!(next.context_generation, orphan + 1);
    assert_eq!(
        guest.text(&orphan_path).unwrap(),
        "retained orphan from interrupted publication"
    );
}

#[test]
fn prepare_refuses_to_overwrite_a_corrupt_immutable_executable() {
    let repo = fixture("corrupt-immutable");
    let mut guest = guest();
    let artifact = artifact(&repo, "immutable executable");
    let first = prepare(
        &repo,
        &mut guest,
        &artifact,
        Some(operator_workspace()),
        container_identity(),
    )
    .unwrap();
    let path = binary_path(&first.binary.digest);
    use crate::runner::workspace_client::context::GuestWorkspace;
    guest.write_file(&path, b"changed bytes", 0o555).unwrap();
    let error = prepare_refusal(&repo, &mut guest, &artifact);
    assert!(error.contains("immutable workspace executable"), "{error}");
    assert_eq!(guest.text(&path).unwrap(), "changed bytes");
}

#[test]
fn concurrent_activation_publications_pin_distinct_immutable_fake_guest_contexts() {
    use effigy_containers::environment::{activate_with, BackendError, EnvContext};
    use effigy_kernel::ctx::CancelToken;
    use std::sync::{mpsc, Arc, Mutex};
    let _lock = crate::contract_test_support::lock_test();
    let repo = fixture("gated-concurrent-contexts");
    let home = Fixture::new("gated-publication-home-").unwrap();
    let _env = EnvGuard::set_many(&[
        ("HOME", Some(home.path().display().to_string())),
        (
            "EFFIGY_TEST_CONTAINERS_HOME",
            Some(home.path().join(".effigy").display().to_string()),
        ),
    ]);
    let policy = policy(&repo, true);
    let context = crate::runner::environment::context(&repo).unwrap();
    let environment = crate::runner::environment::env_ref(&policy).unwrap();
    let artifact = artifact(&repo, "shared immutable executable");
    let shared_guest = Arc::new(Mutex::new(guest()));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = Mutex::new(release_rx);
    let publish = |ctx: &EnvContext<'_>, first: bool| {
        let mut published = None;
        activate_with(ctx, &environment, &[], |run| {
            run.publish_guest_with(|fence| {
                // Pause before locking the fake: only Gate(Env) serializes Prepare.
                if first {
                    entered_tx.send(()).unwrap();
                    release_rx
                        .lock()
                        .unwrap()
                        .recv_timeout(std::time::Duration::from_secs(10))
                        .unwrap();
                }
                let mut guest = shared_guest.lock().unwrap();
                let prepared = prepare_workspace_guest(
                    &mut *guest,
                    &artifact,
                    crate::runner::workspace_command::artifact_plan::LinuxWorkspaceTarget::X86_64Gnu,
                    WorkspacePrepareFacts {
                        repo_root: &repo,
                        policy: &policy,
                        operator_workspace: Some(operator_workspace()),
                        backend:
                            crate::runner::workspace_client::context::WorkspaceBackendDescriptor {
                                kind: "fake".into(),
                                profile: "test".into(),
                                runtime: None,
                                vm_type: None,
                            },
                        container: Some(container_identity()),
                        environment: fence.clone(),
                        artifact_install_identity: None,
                    },
                )
                .map_err(|error| BackendError::Uncertain(error.to_string()))?
                .unwrap();
                let path = context_path(prepared.context_generation);
                published = Some((
                    path.clone(),
                    guest.text(&path).unwrap(),
                    prepared.context_generation,
                ));
                Ok(effigy_kernel::run::GuestPublicationReceipt {
                    environment: fence.clone(),
                    container_id: prepared.activation.container.container_id,
                    vm_boot_id: prepared.activation.container.vm_boot_id,
                    artifact_digest: prepared.binary.digest,
                    context_generation: prepared.context_generation,
                })
            })
        })
        .unwrap();
        published.unwrap()
    };
    std::thread::scope(|scope| {
        let first = scope.spawn(|| {
            let ctx = EnvContext::new(context.root, CancelToken::default()).unwrap();
            publish(&ctx, true)
        });
        entered_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        let second = scope.spawn(|| {
            let ctx = EnvContext::new(context.root, CancelToken::default()).unwrap();
            publish(&ctx, false)
        });
        release_tx.send(()).unwrap();
        let original = first.join().unwrap();
        let next = second.join().unwrap();
        assert_eq!((original.2, next.2), (1, 2));
        let mut guest = shared_guest.lock().unwrap();
        assert_eq!(
            guest.text(&original.0).unwrap(),
            original.1,
            "the first published document is immutable"
        );
        let current = read_published_context(&mut *guest).unwrap().unwrap();
        assert_eq!(current.generation, next.2);
        assert_eq!(
            current.context.activation.environment.generation,
            environment_generation(&policy).unwrap().generation
        );
    });
}

/// A guest identity for the production-publication proof: the container the
/// host verified is the container this process observes.
struct ObservedGuest(WorkspaceContainerIdentity);

impl crate::runner::workspace_client::identity::GuestIdentity for ObservedGuest {
    fn observe(
        &mut self,
    ) -> Result<
        crate::runner::workspace_client::identity::GuestSelfObservation,
        crate::runner::workspace_client::identity::GuestIdentityRefusal,
    > {
        let observed = &self.0;
        Ok(
            crate::runner::workspace_client::identity::GuestSelfObservation {
                container_id: observed.container_id.clone(),
                vm_boot_id: observed.vm_boot_id.clone(),
                platform: observed.platform.clone(),
                libc: observed.libc.clone(),
            },
        )
    }
}

#[test]
fn production_publication_writes_what_the_legacy_guest_consumes_for_the_same_container() {
    // The ordinary publication and the guest's legacy reader are two halves of
    // one contract: this drives the real `prepare_workspace_guest` into a fake
    // guest (only the container filesystem and the pinned artifact are
    // fixtures), then reads the published generation with the production
    // guest's reader and checks the one refusal that guest applies.
    let _lock = crate::contract_test_support::lock_test();
    let repo = fixture("legacy-production-publication");
    container_mode_manifest(&repo);
    // The task declarations live in an included file, as a real workspace keeps
    // them: the composed definition is the root plus that file.
    let mut manifest = std::fs::read_to_string(repo.join("effigy.toml")).unwrap();
    manifest = manifest.replace(
        "[containers]",
        "[manifest]\ninclude = [\"config/tasks.toml\"]\n\n[containers]",
    );
    std::fs::write(repo.join("effigy.toml"), manifest).unwrap();
    std::fs::create_dir_all(repo.join("config")).unwrap();
    std::fs::write(
        repo.join("config/tasks.toml"),
        "[tasks]\nhello = \"echo hello from the container\"\nhosted = { run = \"echo hosted\", run_in = \"host\" }\n",
    )
    .unwrap();
    let policy = web_policy(&repo, "dev", "/home/dev");
    let artifact = artifact(&repo, "production published guest");
    let mut guest = guest();
    // The production publisher, over the declared workspace's own policy: only
    // the container filesystem and the pinned artifact are fixtures.
    let prepared = prepare_workspace_guest(
        &mut guest,
        &artifact,
        crate::runner::workspace_command::artifact_plan::LinuxWorkspaceTarget::X86_64Gnu,
        WorkspacePrepareFacts {
            repo_root: &repo,
            policy: &policy,
            operator_workspace: Some(operator_workspace()),
            backend: crate::runner::workspace_client::context::WorkspaceBackendDescriptor {
                kind: "fake".to_owned(),
                profile: "default".to_owned(),
                runtime: None,
                vm_type: None,
            },
            container: Some(container_identity()),
            environment: local_fence(&policy.name),
            artifact_install_identity: None,
        },
    )
    .expect("the declared workspace publishes a guest")
    .expect("a production guest");
    let mut identity = ObservedGuest(container_identity());
    // The guest's own entry routes on the declared schema; this proof reads the
    // published bytes with that check and then the legacy reader, with the
    // published artifact standing in for the running executable (a test process
    // is not that artifact).
    let body = crate::runner::workspace_client::context::read_published_body(&mut guest)
        .expect("the published generation reads")
        .expect("a generation is published");
    assert_eq!(
        crate::runner::workspace_client::context::declared_schema(&body.bytes).unwrap(),
        crate::runner::workspace_client::context::CONTEXT_SCHEMA,
        "the ordinary publication publishes the legacy document"
    );
    let published = crate::runner::workspace_client::legacy::published_legacy_at(
        &body.bytes,
        body.generation,
        &mut identity,
        &crate::runner::workspace_client::RunningBinary {
            version: prepared.binary.version.clone(),
            digest: prepared.binary.digest.clone(),
        },
    )
    .expect("the published generation reads as the production guest's context");
    assert_eq!(published.generation, prepared.context_generation);
    // The checkout manifest the dispatch reads is the one the publication
    // pinned, so the guest's ordinary dispatch resolves the same declarations
    // the publisher approved.
    let checkout_pin = published
        .context
        .sources
        .iter()
        .find(|pin| pin.kind == "manifest")
        .expect("the publication pins the checkout manifest");
    assert_eq!(
        checkout_pin.digest,
        sha256_text(&std::fs::read(repo.join("effigy.toml")).unwrap())
    );
    // The definition the publication pinned is the one the runner resolves: the
    // task declarations of the published composed snapshot and of the checkout
    // catalog are equal, so binding the run to them binds it to the published
    // definition.
    let composed_pin = published
        .context
        .sources
        .iter()
        .find(|pin| pin.kind == COMPOSED_MANIFEST_KIND)
        .expect("the publication pins the composed manifest");
    let pinned_bytes = guest
        .read_file(
            composed_pin
                .snapshot
                .as_deref()
                .expect("the composed pin names its snapshot"),
        )
        .expect("the composed snapshot reads")
        .expect("the composed snapshot is published");
    assert_eq!(
        sha256_text(&pinned_bytes),
        composed_pin.digest,
        "the snapshot is the document the pin names"
    );
    let pinned: effigy_manifest::TaskManifest =
        toml::from_str(std::str::from_utf8(&pinned_bytes).expect("utf-8"))
            .expect("the pinned composed manifest parses");
    let catalogs =
        effigy_routing::load_effective_catalogs_allow_missing(&repo).expect("catalogs load");
    let workspace = |catalogs: Vec<effigy_manifest::LoadedCatalog>| {
        catalogs
            .into_iter()
            .find(|catalog| catalog.catalog_root == repo)
            .expect("the workspace catalog")
    };
    let resolved = workspace(catalogs);
    for name in ["hello", "hosted"] {
        assert_eq!(
            resolved.manifest.tasks.get(name),
            pinned.tasks.get(name),
            "the runner resolves the `{name}` declaration the publisher pinned"
        );
    }
    // A changed included file changes the declaration the run would resolve, so
    // the execution-entry check refuses instead of running it.
    std::fs::write(
        repo.join("config/tasks.toml"),
        "[tasks]\nhello = \"echo swapped\"\nhosted = { run = \"echo hosted\", run_in = \"host\" }\n",
    )
    .expect("the included file changes");
    let changed = workspace(
        effigy_routing::load_effective_catalogs_allow_missing(&repo).expect("catalogs load"),
    );
    assert_ne!(
        changed.manifest.tasks.get("hello"),
        pinned.tasks.get("hello"),
        "a changed included file changes the resolved declaration"
    );
    // A workspace guest runs the checkout's declarations here like the host;
    // only a task the checkout binds to the host refuses (Tom, 2026-11-19).
    let tasks = &pinned.tasks;
    crate::runner::workspace_client::legacy::remember_guest_host_checkout(&published);
    let refusal = crate::runner::workspace_client::legacy::refuse_host_bound_task(
        "hosted",
        tasks
            .get("hosted")
            .expect("the pinned host-bound declaration"),
    )
    .expect_err("a host-bound task refuses in a workspace guest");
    assert_eq!(
        refusal.to_string(),
        format!(
            "`hosted` runs on the host (`run_in = \"host\"`); run it in `{}`",
            published.context.paths.host_checkout
        )
    );
    crate::runner::workspace_client::legacy::refuse_host_bound_task(
        "hello",
        tasks
            .get("hello")
            .expect("the pinned container-bound declaration"),
    )
    .expect("an ordinary declaration runs here");
    crate::runner::workspace_client::legacy::forget_guest_host_checkout();
}
