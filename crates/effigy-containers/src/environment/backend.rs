//! The backend seam: "reconcile this environment from its render" (Q-004).
//!
//! One selection names the exact engine and context an environment runs on,
//! and why it was chosen. Prepare records the engine and context on the
//! environment's kernel resource row, and every transition targets that
//! backend instead of re-guessing from a profile name. Colima
//! and Docker (Desktop on macOS, Engine on Linux) implement the seam today; a
//! future Apple Containers adapter implements the same trait.

use std::ffi::OsString;
use std::path::Path;

use effigy_kernel::observe::{Observed, UnknownReason};
use effigy_kernel::store::BackendMetadata;
use effigy_manifest::ManifestContainerDriver;
use serde::{Deserialize, Serialize};

use crate::{BackendId, ContainerPolicyError, EffectiveContainerPolicy};

/// The engine family an environment runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BackendKind {
    /// One Lima VM per profile; containerd through `colima nerdctl`.
    Colima,
    /// Docker Desktop's LinuxKit VM through the host `docker` CLI.
    DockerDesktop,
    /// A Linux Docker Engine through the host `docker` CLI.
    DockerEngine,
}

impl BackendKind {
    pub(crate) fn docker() -> Self {
        if cfg!(target_os = "macos") {
            Self::DockerDesktop
        } else {
            Self::DockerEngine
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Colima => "Colima",
            Self::DockerDesktop => "Docker Desktop",
            Self::DockerEngine => "Docker Engine",
        }
    }
}

/// Why this backend was selected, highest precedence first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "source", content = "detail")]
pub enum BackendReason {
    /// `EFFIGY_COMPOSE_BACKEND` named it for this invocation.
    EnvironmentVariable(String),
    /// The environment record holds the backend Prepare recorded, with the
    /// label of the source that chose it then.
    Recorded(String),
    /// `~/.effigy/config.toml` prefers this backend.
    UserPreference,
    /// The manifest's container driver defaults to it.
    ManifestDriver(String),
}

impl BackendReason {
    pub fn describe(&self) -> String {
        match self {
            Self::EnvironmentVariable(value) => {
                format!("EFFIGY_COMPOSE_BACKEND={value} selects it for this invocation")
            }
            Self::Recorded(source) => format!(
                "the environment record keeps the backend its generation was prepared on (chosen by: {source})"
            ),
            Self::UserPreference => "the user preference in ~/.effigy/config.toml".to_owned(),
            Self::ManifestDriver(driver) => format!("the manifest driver `{driver}` default"),
        }
    }

    /// The source label the kernel record carries (`resources.backend`).
    pub fn source_label(&self) -> String {
        match self {
            Self::EnvironmentVariable(_) => "environment".to_owned(),
            Self::Recorded(source) => source.clone(),
            Self::UserPreference => "user-preference".to_owned(),
            Self::ManifestDriver(_) => "driver-default".to_owned(),
        }
    }
}

/// The exact engine, context and reason for one environment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendSelection {
    pub kind: BackendKind,
    pub engine: BackendId,
    /// The Colima profile, or the Docker context the CLI resolves.
    pub context: String,
    pub reason: BackendReason,
    /// Unreadable backend metadata. Lifecycle may fall through to policy;
    /// destructive volume and data operations must refuse.
    #[serde(skip)]
    pub unknown: Option<String>,
}

impl BackendSelection {
    /// The preference for commands that have no checkout policy.
    pub(crate) fn preferred_engine() -> Option<BackendId> {
        crate::backend::backend_override_from_env().or_else(crate::user_global_backend_preference)
    }

    /// Invocation override, then recorded engine, then user preference,
    /// then manifest driver. Keep unreadable evidence for data/volume callers.
    pub(crate) fn resolve(
        repo_root: &Path,
        name: &str,
        driver: ManifestContainerDriver,
        profile: &str,
    ) -> Self {
        if let Some(engine) = crate::compose::environment_backend_override() {
            let value = std::env::var("EFFIGY_COMPOSE_BACKEND").unwrap_or_default();
            return selection_for(engine, profile, BackendReason::EnvironmentVariable(value));
        }
        let unknown = match crate::policy::render::recorded_backend(repo_root, name) {
            Observed::Verified(Some(record), _) => {
                let engine = BackendId::new(record.engine);
                if engine == BackendId::docker_compose() || engine == BackendId::colima_nerdctl() {
                    return selection_for(engine, profile, BackendReason::Recorded(record.source));
                }
                Some(format!("recorded backend `{engine}` is not a known engine"))
            }
            Observed::Unknown(reason) => Some(reason.to_string()),
            Observed::Verified(None, _) | Observed::Absent(_) => None,
        };
        let (engine, reason) = match crate::user_global_backend_preference() {
            Some(engine) => (engine, BackendReason::UserPreference),
            None => match driver {
                ManifestContainerDriver::Colima => (
                    BackendId::colima_nerdctl(),
                    BackendReason::ManifestDriver(crate::driver_label(driver).to_owned()),
                ),
            },
        };
        let mut selection = selection_for(engine, profile, reason);
        selection.unknown = unknown;
        selection
    }

    pub(crate) fn require(&self, environment: &str) -> Result<&BackendId, ContainerPolicyError> {
        match &self.unknown {
            None => Ok(&self.engine),
            Some(reason) => Err(ContainerPolicyError::TaskInvocation(format!(
                "container `{environment}` has an unknown recorded backend ({reason}); volume and data actions refuse until it is named, for example `EFFIGY_COMPOSE_BACKEND=docker` or `EFFIGY_COMPOSE_BACKEND=colima`"
            ))),
        }
    }

    /// The kernel record of this selection (`resources.backend`), in the
    /// shape Prepare writes.
    pub fn metadata(&self) -> BackendMetadata {
        BackendMetadata {
            engine: self.engine.as_str().to_owned(),
            context: self.context.clone(),
            source: self.reason.source_label(),
        }
    }

    /// Reads a recorded selection. An unknown engine or an empty source is
    /// `Unknown`, never a default: destructive actions refuse until the
    /// backend is named (M4).
    pub fn from_metadata(metadata: &BackendMetadata) -> Observed<Self> {
        let engine = BackendId::new(metadata.engine.clone());
        let kind = if engine == BackendId::colima_nerdctl() {
            Some(BackendKind::Colima)
        } else if engine == BackendId::docker_compose() {
            Some(BackendKind::docker())
        } else {
            None
        };
        match kind {
            Some(kind) if !metadata.source.trim().is_empty() => Observed::Verified(
                Self {
                    kind,
                    engine,
                    context: metadata.context.clone(),
                    reason: BackendReason::Recorded(metadata.source.clone()),
                    unknown: None,
                },
                effigy_kernel::observe::Evidence::new("environment backend record".into(), None)
                    .expect("fixed evidence"),
            ),
            _ => Observed::Unknown(UnknownReason::Inconsistent(format!(
                "recorded backend `{}` is not a known engine",
                metadata.engine
            ))),
        }
    }

    /// `Colima (profile `effigy`)`, `Docker Desktop (context `default`)`.
    pub fn label(&self) -> String {
        match self.kind {
            BackendKind::Colima => format!("Colima (profile `{}`)", self.context),
            BackendKind::DockerDesktop | BackendKind::DockerEngine => {
                format!("{} (context `{}`)", self.kind.label(), self.context)
            }
        }
    }

    pub fn describe(&self) -> String {
        format!("{}: {}", self.label(), self.reason.describe())
    }

    pub fn is_colima(&self) -> bool {
        self.kind == BackendKind::Colima
    }

    /// The policy's CLI invocation inherits the ambient Docker endpoint.
    /// Calls with an already verified context use `compose_invocation` instead.
    pub fn cli_invocation(
        &self,
        docker_program: impl Into<OsString>,
        args: &[OsString],
    ) -> (OsString, Vec<OsString>) {
        match self.kind {
            BackendKind::Colima => nerdctl_invocation(&self.context, args),
            BackendKind::DockerDesktop | BackendKind::DockerEngine => {
                (docker_program.into(), args.to_vec())
            }
        }
    }

    /// Build a command for inventory and maintenance that already named its
    /// engine/profile, without re-selecting it from a checkout's policy.
    pub fn invocation_for_engine(
        engine: &BackendId,
        profile: &str,
        docker_program: impl Into<OsString>,
        args: &[OsString],
    ) -> Result<(OsString, Vec<OsString>), BackendError> {
        if *engine == BackendId::docker_compose() {
            Ok((docker_program.into(), args.to_vec()))
        } else if *engine == BackendId::colima_nerdctl() {
            Ok(nerdctl_invocation(profile, args))
        } else {
            Err(BackendError::Refused(format!(
                "unknown container backend `{engine}`"
            )))
        }
    }

    /// The program and arguments for one Compose invocation on this backend.
    pub fn compose_invocation(
        &self,
        compose_args: &[OsString],
    ) -> Result<(OsString, Vec<OsString>), BackendError> {
        if self.context.trim().is_empty() {
            return Err(BackendError::Refused(
                "the selected backend context is unreadable".into(),
            ));
        }
        Ok(runtime_invocation(self, compose_args))
    }
}

/// Read the selection without writing state. Legacy command lines use the
/// policy profile and ambient Docker context. Exact reconciler work calls
/// `effective` to retain a recorded context.
pub fn select(repo_root: &Path, policy: &EffectiveContainerPolicy) -> BackendSelection {
    BackendSelection::resolve(repo_root, &policy.name, policy.driver, &policy.profile)
}

fn selection_for(engine: BackendId, profile: &str, reason: BackendReason) -> BackendSelection {
    if engine == BackendId::docker_compose() {
        let context = std::env::var("DOCKER_CONTEXT")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .or_else(|| {
                std::env::var("DOCKER_HOST")
                    .ok()
                    .filter(|value| !value.trim().is_empty())
            })
            .or_else(crate::exec::docker_config_current_context)
            .unwrap_or_default();
        BackendSelection {
            kind: BackendKind::docker(),
            engine,
            context,
            reason,
            unknown: None,
        }
    } else {
        BackendSelection {
            kind: BackendKind::Colima,
            engine: BackendId::colima_nerdctl(),
            context: profile.to_owned(),
            reason,
            unknown: None,
        }
    }
}

/// [`select`], with the recorded context when the record is what chose it:
/// an explicit backend for this invocation outranks the record, and the
/// record outranks every other policy source (exact targeting).
pub fn effective(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    recorded: Option<&BackendSelection>,
) -> BackendSelection {
    let selected = select(repo_root, policy);
    match (recorded, &selected.reason) {
        (Some(recorded), BackendReason::Recorded(_)) if recorded.engine == selected.engine => {
            recorded.clone()
        }
        _ => selected,
    }
}

/// The adapter outcome. `Uncertain` means the engine may have acted: the
/// journal records it `Unknown`, never `Failed` (R3, R5).
#[derive(Debug)]
pub enum BackendError {
    NotStarted(String),
    /// A local preflight refused before contacting the engine.
    Refused(String),
    /// A deadline expired after the effect may have started.
    TimedOut(String),
    /// The engine reported failure after the effect may have started.
    Failed(String),
    Uncertain(String),
}

impl std::fmt::Display for BackendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotStarted(message)
            | Self::Refused(message)
            | Self::TimedOut(message)
            | Self::Failed(message)
            | Self::Uncertain(message) => f.write_str(message),
        }
    }
}

impl BackendError {
    pub fn never_started(&self) -> bool {
        matches!(self, Self::NotStarted(_) | Self::Refused(_))
    }
}

impl std::error::Error for BackendError {}

/// One workload the backend observes, with the labels that prove ownership.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workload {
    pub id: String,
    pub name: String,
    pub running: bool,
    pub labels: std::collections::BTreeMap<String, String>,
    /// Host sources of bind mounts: ownership evidence for pre-label stacks.
    #[serde(default)]
    pub binds: Vec<String>,
}

/// A small constructor for the one evidence line every exact backend read
/// carries, so a caller can tell which reads produced a value.
struct Verified;

impl Verified {
    fn value<T>(value: T, source: &str) -> Observed<T> {
        Observed::Verified(
            value,
            effigy_kernel::observe::Evidence::new(source.into(), None).expect("fixed evidence"),
        )
    }
    fn rows(value: Vec<Workload>, source: &str) -> Observed<Vec<Workload>> {
        Self::value(value, source)
    }
}

/// An exact listing contains distinct full IDs.
fn unique_ids(ids: &[String]) -> Result<(), String> {
    let mut seen = std::collections::BTreeSet::new();
    for id in ids {
        if !full_container_id(id) {
            return Err(format!(
                "the requested ID set named `{id}`, which is not a full container id"
            ));
        }
        if !seen.insert(id.to_ascii_lowercase()) {
            return Err(format!("the requested ID set named container `{id}` twice"));
        }
    }
    Ok(())
}

/// The inspect answered exactly the requested IDs, once each.
fn exact_id_rows(ids: &[String], rows: Vec<Workload>) -> Result<Vec<Workload>, String> {
    if rows.len() != ids.len() {
        return Err(format!(
            "the requested ID set named {} containers and the engine answered {} for them",
            ids.len(),
            rows.len()
        ));
    }
    let requested: std::collections::BTreeSet<String> =
        ids.iter().map(|id| id.to_ascii_lowercase()).collect();
    let mut seen = std::collections::BTreeSet::new();
    for row in &rows {
        if !full_container_id(&row.id) {
            return Err(format!(
                "the engine reported `{}`, which is not a full container id",
                row.id
            ));
        }
        let id = row.id.to_ascii_lowercase();
        if !requested.contains(&id) {
            return Err(format!(
                "the engine answered container `{}`, which the requested ID set did not name",
                row.id
            ));
        }
        if !seen.insert(id) {
            return Err(format!("the engine answered container `{}` twice", row.id));
        }
    }
    Ok(rows)
}

/// A full container id: sixty-four hexadecimal digits.
pub(crate) fn full_container_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(super) fn inventory(
    selection: &BackendSelection,
    workdir: &Path,
    project: &str,
) -> Observed<Vec<Workload>> {
    let ps = project_container_list_args(project);
    let (program, args) = runtime_invocation(selection, &ps);
    let ids = match capture(workdir, &program, &args, "list project") {
        Ok(output) => String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>(),
        Err(error) => return Observed::Unknown(read_reason("list project", error)),
    };
    // An inventory is exact or it is nothing: every listed id is a full
    // container id, listed once.
    if let Err(reason) = unique_ids(&ids) {
        return Observed::Unknown(UnknownReason::Inconsistent(reason));
    }
    if ids.is_empty() {
        return Observed::Verified(
            Vec::new(),
            effigy_kernel::observe::Evidence::new("backend inventory".into(), None)
                .expect("fixed evidence"),
        );
    }
    let mut inspect = vec![OsString::from("inspect")];
    inspect.extend(ids.iter().map(OsString::from));
    let (program, args) = runtime_invocation(selection, &inspect);
    match capture(workdir, &program, &args, "inspect project") {
        Ok(output) => {
            match parse_inspect(&output.stdout).and_then(|rows| exact_id_rows(&ids, rows)) {
                Ok(rows) => {
                    let (program, args) = runtime_invocation(selection, &ps);
                    let closing =
                        match capture(workdir, &program, &args, "recheck project membership") {
                            Ok(output) => String::from_utf8_lossy(&output.stdout)
                                .lines()
                                .map(str::trim)
                                .filter(|line| !line.is_empty())
                                .map(str::to_owned)
                                .collect::<Vec<_>>(),
                            Err(error) => {
                                return Observed::Unknown(read_reason(
                                    "recheck project membership",
                                    error,
                                ))
                            }
                        };
                    if unique_ids(&closing).is_err()
                        || ids
                            .iter()
                            .map(|id| id.to_ascii_lowercase())
                            .collect::<std::collections::BTreeSet<_>>()
                            != closing.iter().map(|id| id.to_ascii_lowercase()).collect()
                    {
                        return Observed::Unknown(UnknownReason::Inconsistent(
                            "project membership changed during inspection".into(),
                        ));
                    }
                    Verified::rows(rows, "backend stable project inventory")
                }
                Err(reason) => Observed::Unknown(UnknownReason::Inconsistent(reason)),
            }
        }
        Err(error) => Observed::Unknown(read_reason("inspect project", error)),
    }
}

fn project_container_list_args(project: &str) -> [OsString; 7] {
    let filter = format!("label={COMPOSE_PROJECT_LABEL}={project}");
    [
        "ps",
        "--all",
        "--no-trunc",
        "--filter",
        &filter,
        "--format",
        "{{.ID}}",
    ]
    .map(OsString::from)
}

fn capture(
    workdir: &Path,
    program: &std::ffi::OsStr,
    args: &[OsString],
    label: &str,
) -> Result<std::process::Output, crate::exec::ContainerExecError> {
    if args.windows(2).any(|pair| {
        (pair[0] == "--context" || pair[0] == "--profile" || pair[0] == "--host")
            && pair[1].is_empty()
    }) {
        return Err(crate::exec::ContainerExecError::Launch {
            command: label.into(),
            error: std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "the selected backend context is unreadable",
            ),
        });
    }
    crate::exec::run_backend_invocation(workdir, program, args, label, &[])
}

/// Why a backend read could not be taken. A read that timed out says so and
/// stays retryable; anything else is an engine answer this seam cannot use.
fn read_reason(label: &str, error: crate::exec::ContainerExecError) -> UnknownReason {
    if crate::exec::error_is_timeout(&error) {
        UnknownReason::TimedOut {
            phase: label.to_owned(),
        }
    } else {
        UnknownReason::Inconsistent(error.to_string())
    }
}

/// Compose labels every container, network and volume it creates with its
/// project name.
const COMPOSE_PROJECT_LABEL: &str = "com.docker.compose.project";
/// Effigy labels the volumes it creates for one project with its own name.
const EFFIGY_PROJECT_LABEL: &str = "com.effigy.project";

/// What one Compose project owns on one backend, observed before any effect.
/// A stop asks this before rendering: an environment this checkout never
/// prepared has nothing to stop, and its never-assigned ports must not reach
/// Compose at all (effigy#286).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProjectResources {
    pub containers: usize,
    pub networks: usize,
    /// Compose-created and Effigy-managed volumes that name the project.
    pub volumes: usize,
}

impl ProjectResources {
    /// Proven to own nothing: no container, network or volume names the
    /// project. Only `Observed::Verified` emptiness is proof; an unavailable
    /// backend never is.
    pub fn empty(&self) -> bool {
        self.containers == 0 && self.networks == 0 && self.volumes == 0
    }
}

/// What `project` owns on `selection`. Every listing runs through the selected
/// backend, and any listing that cannot be read makes the whole answer
/// `Unknown`: a stop treats only proven emptiness as nothing to tear down.
pub fn project_resources(
    selection: &BackendSelection,
    workdir: &Path,
    project: &str,
) -> Observed<ProjectResources> {
    let containers = match inventory(selection, workdir, project) {
        Observed::Verified(rows, _) => rows.len(),
        Observed::Absent(proof) => return Observed::Absent(proof),
        Observed::Unknown(reason) => return Observed::Unknown(reason),
    };
    let count = |kind: &str, label: &str| {
        count_project_rows(selection, workdir, kind, label, project)
            .map_err(|error| UnknownReason::Inconsistent(error.to_string()))
    };
    let networks = match count("network", COMPOSE_PROJECT_LABEL) {
        Ok(count) => count,
        Err(reason) => return Observed::Unknown(reason),
    };
    let compose_volumes = match count("volume", COMPOSE_PROJECT_LABEL) {
        Ok(count) => count,
        Err(reason) => return Observed::Unknown(reason),
    };
    let managed_volumes = match count("volume", EFFIGY_PROJECT_LABEL) {
        Ok(count) => count,
        Err(reason) => return Observed::Unknown(reason),
    };
    Observed::Verified(
        ProjectResources {
            containers,
            networks,
            // A volume may carry both labels; only emptiness matters here.
            volumes: compose_volumes.max(managed_volumes),
        },
        effigy_kernel::observe::Evidence::new("backend project resources".into(), None)
            .expect("fixed evidence"),
    )
}

/// A down no-op only needs proof that the project owns nothing. A non-empty
/// or failed listing requires the normal teardown, so there's no need to
/// inspect container identities or continue listing other resources then.
pub(super) fn project_has_no_resources(
    selection: &BackendSelection,
    workdir: &Path,
    project: &str,
) -> bool {
    let (program, args) = runtime_invocation(selection, &project_container_list_args(project));
    capture(workdir, &program, &args, "list project")
        .is_ok_and(|output| non_empty_lines(&output.stdout) == 0)
        && [
            ("network", COMPOSE_PROJECT_LABEL),
            ("volume", COMPOSE_PROJECT_LABEL),
            ("volume", EFFIGY_PROJECT_LABEL),
        ]
        .into_iter()
        .all(|(kind, label)| {
            count_project_rows(selection, workdir, kind, label, project)
                .is_ok_and(|count| count == 0)
        })
}

/// How many rows of one backend listing carry the project label.
fn count_project_rows(
    selection: &BackendSelection,
    workdir: &Path,
    kind: &str,
    label: &str,
    project: &str,
) -> Result<usize, crate::exec::ContainerExecError> {
    let filter = format!("label={label}={project}");
    let args = [
        kind,
        "ls",
        "--filter",
        filter.as_str(),
        "--format",
        "{{.Name}}",
    ]
    .map(OsString::from);
    let (program, args) = runtime_invocation(selection, &args);
    let output = capture(workdir, &program, &args, "list project rows")?;
    Ok(non_empty_lines(&output.stdout))
}

fn non_empty_lines(bytes: &[u8]) -> usize {
    String::from_utf8_lossy(bytes)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count()
}

/// A Docker CLI target, decoded at the adapter boundary. Recorded pins remain
/// strings so existing environment and workspace records keep their wire shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockerTarget<'a> {
    Context(&'a str),
    Endpoint(&'a str),
}

impl<'a> DockerTarget<'a> {
    pub fn resolve(target: &'a str) -> Self {
        if target.contains("://") || target.starts_with('/') {
            Self::Endpoint(target)
        } else {
            Self::Context(target)
        }
    }

    fn arguments(self, tail: &[OsString]) -> Vec<OsString> {
        let (flag, value) = match self {
            Self::Context(value) => ("--context", value),
            Self::Endpoint(value) => ("--host", value),
        };
        let mut args = vec![flag.into(), value.into()];
        args.extend_from_slice(tail);
        args
    }

    pub fn environment(self) -> Vec<(OsString, OsString)> {
        match self {
            Self::Context(value) => vec![("DOCKER_CONTEXT".into(), value.into())],
            // A context overrides DOCKER_HOST, so clear it for a pinned endpoint.
            Self::Endpoint(value) => vec![
                ("DOCKER_CONTEXT".into(), "".into()),
                ("DOCKER_HOST".into(), value.into()),
            ],
        }
    }
}

fn runtime_invocation(
    selection: &BackendSelection,
    tail: &[OsString],
) -> (OsString, Vec<OsString>) {
    match selection.kind {
        BackendKind::Colima => nerdctl_invocation(&selection.context, tail),
        BackendKind::DockerDesktop | BackendKind::DockerEngine => (
            OsString::from("docker"),
            DockerTarget::resolve(&selection.context).arguments(tail),
        ),
    }
}

fn nerdctl_invocation(profile: &str, args: &[OsString]) -> (OsString, Vec<OsString>) {
    let mut resolved = ["nerdctl", "--profile", profile, "--"]
        .map(OsString::from)
        .to_vec();
    resolved.extend_from_slice(args);
    (OsString::from("colima"), resolved)
}

/// Parses `docker inspect` / `nerdctl inspect` JSON into workloads. Fields
/// the seam does not use (environment, volumes, networks) are never retained.
pub fn parse_inspect(bytes: &[u8]) -> Result<Vec<Workload>, String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Row {
        id: String,
        name: String,
        state: State,
        config: Config,
        #[serde(default)]
        mounts: Vec<Mount>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Mount {
        #[serde(default, rename = "Type")]
        kind: String,
        #[serde(default)]
        source: String,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct State {
        running: bool,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Config {
        #[serde(default)]
        labels: Option<std::collections::BTreeMap<String, String>>,
    }
    let rows: Vec<Row> =
        serde_json::from_slice(bytes).map_err(|error| format!("unparsable inspect: {error}"))?;
    Ok(rows
        .into_iter()
        .map(|row| Workload {
            id: row.id,
            name: row.name.trim_start_matches('/').to_owned(),
            running: row.state.running,
            labels: row.config.labels.unwrap_or_default(),
            binds: row
                .mounts
                .into_iter()
                .filter(|mount| mount.kind == "bind" && !mount.source.is_empty())
                .map(|mount| mount.source)
                .collect(),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::{exact_id_rows, non_empty_lines, unique_ids, ProjectResources, Workload};

    fn row(name: &str, id: &str, project: &str) -> Workload {
        Workload {
            id: id.to_owned(),
            name: name.to_owned(),
            running: true,
            labels: [(super::COMPOSE_PROJECT_LABEL.to_owned(), project.to_owned())]
                .into_iter()
                .collect(),
            binds: Vec::new(),
        }
    }

    /// Requested IDs are distinct full IDs, and the engine answers
    /// exactly them, once each: a missing, extra, repeated or short answer is
    /// never a partial success.
    #[test]
    fn an_id_read_is_exact_or_refused() {
        let id = "a".repeat(64);
        let other = "b".repeat(64);
        let ids = vec![id.clone()];
        assert!(unique_ids(&ids).is_ok());
        assert!(unique_ids(&[id.clone(), id.clone()]).is_err());
        assert!(unique_ids(&["abc".to_owned()]).is_err());

        let rows = vec![row("demo-app-1", &id, "demo")];
        assert!(exact_id_rows(&ids, rows).is_ok());
        for (label, rows) in [
            ("no row", Vec::new()),
            ("another id", vec![row("demo-app-1", &other, "demo")]),
            ("a short id", vec![row("demo-app-1", "abc", "demo")]),
        ] {
            assert!(exact_id_rows(&ids, rows).is_err(), "{label} was accepted");
        }
    }

    /// A listing that names nothing is an empty listing; a listing the backend
    /// could not answer is never counted as one (`project_resources` refuses
    /// with `Unknown` before this point).
    #[test]
    fn only_a_listing_with_a_row_names_a_resource() {
        assert_eq!(non_empty_lines(b""), 0);
        assert_eq!(non_empty_lines(b"\n  \n\n"), 0);
        assert_eq!(non_empty_lines(b"demo-web-dev_default\n"), 1);
        assert_eq!(non_empty_lines(b"a\nb\n"), 2);
    }

    /// effigy#286: only a project proven to own no container, network or
    /// volume may be called empty.
    #[test]
    fn a_project_is_empty_only_with_no_container_network_or_volume() {
        assert!(ProjectResources::default().empty());
        for resources in [
            ProjectResources {
                containers: 1,
                ..ProjectResources::default()
            },
            ProjectResources {
                networks: 1,
                ..ProjectResources::default()
            },
            ProjectResources {
                volumes: 1,
                ..ProjectResources::default()
            },
        ] {
            assert!(!resources.empty(), "{resources:?}");
        }
    }
}
