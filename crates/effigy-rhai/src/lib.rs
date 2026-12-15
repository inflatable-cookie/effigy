use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command as ProcessCommand;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anstyle::Style;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use effigy_context::EffigyRuntimeContext;
use effigy_core::path_error_text::failed_to_read_path;
use effigy_manifest::ManifestSecretTarget;
use effigy_secrets::SecretValue;
use effigy_ui::theme::{resolve_color_enabled, Theme};
use effigy_ui::OutputMode;
use rhai::module_resolvers::FileModuleResolver;
#[cfg(test)]
use rhai::CallFnOptions;
use rhai::{Array, Dynamic, Engine, EvalAltResult, ImmutableString, Map, Scope};
use ring::rand::SecureRandom;
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair};
use serde_json::{json, Value};
#[cfg(unix)]
use signal_hook::consts::signal::{SIGINT, SIGTERM};
#[cfg(unix)]
use signal_hook::flag as signal_flag;

pub const EFFIGY_RHAI_ARGS_JSON: &str = "EFFIGY_RHAI_ARGS_JSON";
pub const EFFIGY_RHAI_TASK_NAME: &str = "EFFIGY_RHAI_TASK_NAME";
pub const EFFIGY_RHAI_REPO_ROOT: &str = "EFFIGY_RHAI_REPO_ROOT";
pub const EFFIGY_RHAI_CATALOG_ROOT: &str = "EFFIGY_RHAI_CATALOG_ROOT";
pub const EFFIGY_RHAI_INVOCATION_CWD: &str = "EFFIGY_RHAI_INVOCATION_CWD";

/// Global expression-depth limit for every Effigy Rhai host.
///
/// Matches Rhai's release default so debug and release builds parse the same
/// scripts. Must stay finite (`0` would disable the guard).
pub const RHAI_MAX_EXPR_DEPTH: usize = 64;

/// Function-body expression-depth limit for every Effigy Rhai host.
///
/// Matches Rhai's release default. Stock debug Rhai uses `16`; Effigy sets
/// this explicitly so `cargo run --bin effigy` and an installed release binary
/// share one envelope.
pub const RHAI_MAX_FUNCTION_EXPR_DEPTH: usize = 32;

static RHAI_TEMP_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static ACTIVE_RUNTIME_CONTEXT: RefCell<Option<EffigyRuntimeContext>> = const { RefCell::new(None) };
    static ACTIVE_RHAI_SECRETS: RefCell<Option<RhaiSecretStore>> = const { RefCell::new(None) };
}

thread_local! {
    /// In-process overrides for host env keys normally supplied by a parent
    /// process (deploy provider hooks and task-run context). Thread-local so
    /// one script run's overrides are never visible to another run or thread.
    static ACTIVE_HOST_ENV_OVERRIDES: RefCell<BTreeMap<String, String>> =
        const { RefCell::new(BTreeMap::new()) };
}

type TaskRunner = Arc<dyn Fn(&Path, &str, &[String]) -> Result<String, String> + Send + Sync>;
type EffigyRunner =
    Arc<dyn Fn(&Path, &[String], bool) -> Result<String, EffigyCommandError> + Send + Sync>;
type FeatureRunner =
    Arc<dyn Fn(&Path, &str, Value) -> Result<String, EffigyCommandError> + Send + Sync>;
type ContainerUpRunner = Arc<dyn Fn(&Path, &str, bool) -> Result<String, String> + Send + Sync>;
type ContainerDownRunner = Arc<dyn Fn(&Path, &str, bool) -> Result<String, String> + Send + Sync>;
type ContainerShellRunner =
    Arc<dyn Fn(&Path, &str, Option<&str>, &str) -> Result<String, String> + Send + Sync>;
type ContainerExecRunner = Arc<
    dyn Fn(&Path, &str, Option<&str>, &[String]) -> Result<HostCommandOutput, String> + Send + Sync,
>;
type ContainerExecWithOptionsRunner = Arc<
    dyn Fn(&Path, &str, Option<&str>, &[String], Value) -> Result<HostCommandOutput, String>
        + Send
        + Sync,
>;
type ContainerExecStreamRunner = Arc<
    dyn Fn(&Path, &str, Option<&str>, &[String]) -> Result<HostCommandOutput, String> + Send + Sync,
>;

#[derive(Debug, Clone)]
pub struct RhaiHostError {
    message: String,
}

impl RhaiHostError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for RhaiHostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for RhaiHostError {}

#[derive(Debug, Clone)]
pub struct ScriptContext {
    /// Working directory used by relative filesystem helpers.
    pub cwd: PathBuf,
    /// Repository root used by Effigy helper callbacks.
    pub repo_root: PathBuf,
    /// Logical task name exposed to the script.
    pub task_name: String,
    /// Shared cancellation flag checked by long-running script helpers.
    pub stop_requested: Arc<std::sync::atomic::AtomicBool>,
}

/// Host paths a task receives.
///
/// Effigy pushes these into the script scope as `cwd`, `repo_root`,
/// `catalog_root`, `skill_root` and `invocation_cwd`, and exposes the same
/// values to script functions through `runtime::paths()`. Scope constants do
/// not cross a function boundary, so reusable helpers read the host API.
#[derive(Debug, Clone)]
pub(crate) struct RhaiHostPaths {
    pub cwd: String,
    pub repo_root: String,
    pub catalog_root: String,
    pub invocation_cwd: String,
}

impl RhaiHostPaths {
    fn new(context: &ScriptContext, catalog_root: &Path, invocation_cwd: &Path) -> Self {
        Self {
            cwd: context.cwd.display().to_string(),
            repo_root: context.repo_root.display().to_string(),
            catalog_root: catalog_root.display().to_string(),
            invocation_cwd: invocation_cwd.display().to_string(),
        }
    }

    /// The `runtime::paths()` map. `skill_root` stays an alias of
    /// `catalog_root` so both documented scope names keep working.
    pub(crate) fn to_rhai_map(&self) -> Map {
        let mut value = Map::new();
        value.insert("cwd".into(), self.cwd.clone().into());
        value.insert("repo_root".into(), self.repo_root.clone().into());
        value.insert("catalog_root".into(), self.catalog_root.clone().into());
        value.insert("skill_root".into(), self.catalog_root.clone().into());
        value.insert("invocation_cwd".into(), self.invocation_cwd.clone().into());
        value
    }
}

#[derive(Clone)]
pub struct HostCallbacks {
    pub run_task: TaskRunner,
    pub run_effigy: EffigyRunner,
    pub run_feature: FeatureRunner,
    pub container_up: ContainerUpRunner,
    pub container_down: ContainerDownRunner,
    pub container_shell: ContainerShellRunner,
    pub container_exec: ContainerExecRunner,
    pub container_exec_with_options: ContainerExecWithOptionsRunner,
    pub container_exec_stream: ContainerExecStreamRunner,
}

#[derive(Debug, Clone)]
pub struct EffigyCommandError {
    pub message: String,
    pub rendered_output: String,
}

#[derive(Debug, Clone)]
pub struct HostCommandOutput {
    pub status: i64,
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RhaiSecretTarget {
    /// General repo-owned Rhai scripts.
    Rhai,
    /// Deployment provider package scripts.
    Deploy,
    /// Artifact workflow scripts.
    Artifacts,
}

impl RhaiSecretTarget {
    fn manifest_target(self) -> ManifestSecretTarget {
        match self {
            Self::Rhai => ManifestSecretTarget::Rhai,
            Self::Deploy => ManifestSecretTarget::Deploy,
            Self::Artifacts => ManifestSecretTarget::Artifacts,
        }
    }
}

/// How one script run may read secrets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RhaiSecretPolicy<'a> {
    /// Resolve the secrets declared for these manifest targets.
    Targets(&'a [RhaiSecretTarget]),
    /// Refuse every secret operation, naming the secret and this reason.
    /// The manifest and vault are never read; plan-mode previews use this.
    Refuse(&'a str),
}

pub(crate) struct ProcessExecutionOptions {
    cwd: PathBuf,
    env: Vec<(String, String)>,
    stdin_file: Option<PathBuf>,
}

#[derive(Clone, Default)]
pub(crate) struct RhaiSecretStore {
    declared_rhai: BTreeSet<String>,
    declared_other_target: BTreeSet<String>,
    values: BTreeMap<String, String>,
    unlocked_passphrase: Option<SecretValue>,
    vault_loaded: bool,
    /// Set when an isolated external task source owns this script. The store
    /// stays empty and every `secrets::*` helper is refused instead of
    /// resolving against the consumer vault.
    isolated: bool,
    /// Set when the caller's policy refuses all secret access (for example a
    /// deploy provider plan phase). Every refusal names the requested secret
    /// and this reason, and the store never reads the manifest or vault.
    refusal: Option<String>,
}

pub fn load_script(path: &Path, cwd: &Path) -> Result<String, RhaiHostError> {
    let resolved = resolve_script_path(cwd, path);
    std::fs::read_to_string(&resolved)
        .map_err(|error| RhaiHostError::new(failed_to_read_path(&resolved, error)))
}

pub fn load_script_args_from_env() -> Result<Vec<String>, RhaiHostError> {
    let raw = required_env(EFFIGY_RHAI_ARGS_JSON)?;
    serde_json::from_str(&raw).map_err(|error| RhaiHostError::new(error.to_string()))
}

pub fn required_env(key: &str) -> Result<String, RhaiHostError> {
    std::env::var(key).map_err(|_| {
        RhaiHostError::new(format!(
            "missing internal Rhai environment variable `{key}`"
        ))
    })
}

pub fn resolve_script_path(cwd: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    }
}

pub fn install_stop_requested_flag() -> Result<Arc<std::sync::atomic::AtomicBool>, RhaiHostError> {
    let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    #[cfg(unix)]
    {
        signal_flag::register(SIGTERM, Arc::clone(&flag))
            .map_err(|error| RhaiHostError::new(error.to_string()))?;
        signal_flag::register(SIGINT, Arc::clone(&flag))
            .map_err(|error| RhaiHostError::new(error.to_string()))?;
    }
    Ok(flag)
}

pub fn execute_rhai_script(
    context: &ScriptContext,
    script: &str,
    script_args: &[String],
    callbacks: &HostCallbacks,
) -> Result<(), RhaiHostError> {
    execute_rhai_script_with_runtime_context(context, None, script, script_args, callbacks)
}

pub fn execute_rhai_script_with_runtime_context(
    context: &ScriptContext,
    runtime_context: Option<&EffigyRuntimeContext>,
    script: &str,
    script_args: &[String],
    callbacks: &HostCallbacks,
) -> Result<(), RhaiHostError> {
    execute_rhai_script_with_runtime_context_and_secret_targets(
        context,
        runtime_context,
        script,
        script_args,
        callbacks,
        &[RhaiSecretTarget::Rhai],
    )
}

pub fn execute_rhai_script_with_runtime_context_and_secret_targets(
    context: &ScriptContext,
    runtime_context: Option<&EffigyRuntimeContext>,
    script: &str,
    script_args: &[String],
    callbacks: &HostCallbacks,
    secret_targets: &[RhaiSecretTarget],
) -> Result<(), RhaiHostError> {
    execute_rhai_script_with_runtime_context_and_secret_policy(
        context,
        runtime_context,
        script,
        script_args,
        callbacks,
        RhaiSecretPolicy::Targets(secret_targets),
    )
}

/// Execute one script under an explicit secret policy. `Refuse` runs the script
/// with no secret access at all: every `secrets::*` call fails, naming the
/// secret and the caller's reason, before the manifest or vault is read.
pub fn execute_rhai_script_with_runtime_context_and_secret_policy(
    context: &ScriptContext,
    runtime_context: Option<&EffigyRuntimeContext>,
    script: &str,
    script_args: &[String],
    callbacks: &HostCallbacks,
    policy: RhaiSecretPolicy<'_>,
) -> Result<(), RhaiHostError> {
    with_rhai_runtime_context(runtime_context, || {
        execute_rhai_script_inner(context, script, script_args, callbacks, policy)
    })
}

/// Execute one script under an explicit secret policy with additional
/// host-env overrides visible only to this run's host callbacks.
///
/// Overrides live in thread-local storage scoped to the call: the process
/// environment is never mutated, so concurrent runs on other threads cannot
/// observe (or be poisoned by) another run's values.
pub fn execute_rhai_script_with_runtime_context_and_secret_policy_and_host_env(
    context: &ScriptContext,
    runtime_context: Option<&EffigyRuntimeContext>,
    script: &str,
    script_args: &[String],
    callbacks: &HostCallbacks,
    policy: RhaiSecretPolicy<'_>,
    host_env: &[(String, String)],
) -> Result<(), RhaiHostError> {
    let owned: Vec<(&str, String)> = host_env
        .iter()
        .map(|(key, value)| (key.as_str(), value.clone()))
        .collect();
    let _overrides = ScopedHostEnvOverrides::set_many(&owned);
    execute_rhai_script_with_runtime_context_and_secret_policy(
        context,
        runtime_context,
        script,
        script_args,
        callbacks,
        policy,
    )
}

/// Build the shared Rhai engine with Effigy-owned, profile-independent parser
/// limits. Every production script execution path must use this seam.
pub(crate) fn configured_rhai_engine() -> Engine {
    let mut engine = Engine::new();
    engine.set_max_expr_depths(RHAI_MAX_EXPR_DEPTH, RHAI_MAX_FUNCTION_EXPR_DEPTH);
    engine
}

fn execute_rhai_script_inner(
    context: &ScriptContext,
    script: &str,
    script_args: &[String],
    callbacks: &HostCallbacks,
    policy: RhaiSecretPolicy<'_>,
) -> Result<(), RhaiHostError> {
    let secret_store = match policy {
        RhaiSecretPolicy::Targets(secret_targets) => resolve_rhai_secret_store(
            &context.repo_root,
            secret_targets,
            rhai_secrets::rhai_script_consumes_secrets(script),
        )?,
        RhaiSecretPolicy::Refuse(reason) => rhai_secrets::refused_rhai_secret_store(reason),
    };
    let context = Arc::new(context.clone());
    let callbacks = callbacks.clone();
    let mut engine = configured_rhai_engine();
    let task_source_root = ACTIVE_RUNTIME_CONTEXT.with(|active| {
        active
            .borrow()
            .as_ref()
            .and_then(EffigyRuntimeContext::task_source)
            .map(|source| source.source_root.clone())
    });
    let catalog_root = task_source_root
        .unwrap_or_else(|| resolve_context_path(EFFIGY_RHAI_CATALOG_ROOT, &context.cwd));
    let invocation_cwd = resolve_invocation_cwd(&context);
    engine.set_module_resolver(FileModuleResolver::new_with_path(&catalog_root));
    let host_paths = RhaiHostPaths::new(&context, &catalog_root, &invocation_cwd);
    register_host_api(&mut engine, context.clone(), callbacks, host_paths);

    let mut scope = Scope::new();
    scope.push_constant(
        "args",
        script_args
            .iter()
            .cloned()
            .map(Into::into)
            .collect::<Array>(),
    );
    scope.push_constant("cwd", context.cwd.display().to_string());
    scope.push_constant("repo_root", context.repo_root.display().to_string());
    scope.push_constant("catalog_root", catalog_root.display().to_string());
    scope.push_constant("skill_root", catalog_root.display().to_string());
    scope.push_constant("invocation_cwd", invocation_cwd.display().to_string());
    scope.push("task_name", context.task_name.clone());

    with_rhai_secret_store(secret_store, || {
        engine.run_with_scope(&mut scope, script).map_err(|error| {
            RhaiHostError::new(redact_active_rhai_secrets(
                &explain_expression_complexity_error(&error.to_string()),
            ))
        })
    })
}

/// Name Effigy's configured Rhai expression limits and point at decomposition.
///
/// Rhai's bare `Expression exceeds maximum complexity` names no figure and no
/// next step, so authors discover the envelope by trial and error. The limits
/// come from the same constants [`configured_rhai_engine`] applies.
pub fn explain_expression_complexity_error(message: &str) -> String {
    const MARKER: &str = "Expression exceeds maximum complexity";
    if !message.contains(MARKER) {
        return message.to_owned();
    }
    format!(
        "{message}\nhint: Effigy's Rhai host allows expression depth {RHAI_MAX_EXPR_DEPTH} and \
         function-body expression depth {RHAI_MAX_FUNCTION_EXPR_DEPTH}; split the expression into \
         smaller functions or statements and pass intermediate values through variables"
    )
}

/// Compile `script` and call `function` without evaluating top-level statements.
/// Installer proofs use this to exercise production staging functions without
/// the script's cargo-build prologue.
#[cfg(test)]
pub(crate) fn call_rhai_function(
    context: &ScriptContext,
    script: &str,
    function: &str,
    args: impl rhai::FuncArgs,
    callbacks: &HostCallbacks,
) -> Result<(), RhaiHostError> {
    let secret_store = resolve_rhai_secret_store(
        &context.repo_root,
        &[RhaiSecretTarget::Rhai],
        rhai_secrets::rhai_script_consumes_secrets(script),
    )?;
    let context = Arc::new(context.clone());
    let callbacks = callbacks.clone();
    let mut engine = configured_rhai_engine();
    let catalog_root = resolve_context_path(EFFIGY_RHAI_CATALOG_ROOT, &context.cwd);
    let invocation_cwd = resolve_invocation_cwd(&context);
    engine.set_module_resolver(FileModuleResolver::new_with_path(&catalog_root));
    let host_paths = RhaiHostPaths::new(&context, &catalog_root, &invocation_cwd);
    register_host_api(&mut engine, context.clone(), callbacks, host_paths);

    let mut scope = Scope::new();
    scope.push_constant("args", Array::new());
    scope.push_constant("cwd", context.cwd.display().to_string());
    scope.push_constant("repo_root", context.repo_root.display().to_string());
    scope.push_constant("catalog_root", catalog_root.display().to_string());
    scope.push_constant("skill_root", catalog_root.display().to_string());
    scope.push_constant("invocation_cwd", invocation_cwd.display().to_string());
    scope.push("task_name", context.task_name.clone());

    with_rhai_secret_store(secret_store, || {
        let ast = engine.compile(script).map_err(|error| {
            RhaiHostError::new(explain_expression_complexity_error(&error.to_string()))
        })?;
        engine
            .call_fn_with_options::<()>(
                CallFnOptions::new().eval_ast(false),
                &mut scope,
                &ast,
                function,
                args,
            )
            .map_err(|error| RhaiHostError::new(redact_active_rhai_secrets(&error.to_string())))
    })
}

fn resolve_context_path(key: &str, fallback: &Path) -> PathBuf {
    std::env::var(key)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| fallback.to_path_buf())
}

fn resolve_invocation_cwd(script_context: &ScriptContext) -> PathBuf {
    if let Some(path) = std::env::var(EFFIGY_RHAI_INVOCATION_CWD)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .map(PathBuf::from)
    {
        return path;
    }
    if let Some(context) = ACTIVE_RUNTIME_CONTEXT.with(|active| active.borrow().clone()) {
        return context.invocation_cwd().to_path_buf();
    }
    script_context.cwd.clone()
}

fn with_rhai_runtime_context<T>(
    context: Option<&EffigyRuntimeContext>,
    run: impl FnOnce() -> T,
) -> T {
    ACTIVE_RUNTIME_CONTEXT.with(|active| {
        let previous = active.replace(context.cloned());
        let output = run();
        active.replace(previous);
        output
    })
}

pub(crate) fn lookup_host_env(name: &str) -> Result<String, std::env::VarError> {
    if let Some(value) =
        ACTIVE_HOST_ENV_OVERRIDES.with(|overrides| overrides.borrow().get(name).cloned())
    {
        return Ok(value);
    }
    std::env::var(name)
}

/// Thread-local host-env overrides scoped to one script execution.
///
/// Deploy provider phases pass their context/report paths this way instead
/// of mutating the process environment, which other threads could observe.
#[derive(Debug)]
pub(crate) struct ScopedHostEnvOverrides {
    previous: BTreeMap<String, String>,
}

impl ScopedHostEnvOverrides {
    pub(crate) fn set_many(values: &[(&str, String)]) -> Self {
        ACTIVE_HOST_ENV_OVERRIDES.with(|overrides| {
            let previous = overrides.borrow().clone();
            {
                let mut map = overrides.borrow_mut();
                for (key, value) in values {
                    map.insert((*key).to_owned(), value.clone());
                }
            }
            Self { previous }
        })
    }
}

impl Drop for ScopedHostEnvOverrides {
    fn drop(&mut self) {
        ACTIVE_HOST_ENV_OVERRIDES.with(|overrides| {
            *overrides.borrow_mut() = std::mem::take(&mut self.previous);
        });
    }
}

fn with_rhai_secret_store<T>(store: RhaiSecretStore, run: impl FnOnce() -> T) -> T {
    rhai_secrets::with_rhai_secret_store(store, run)
}

fn resolve_rhai_secret_store(
    repo_root: &Path,
    secret_targets: &[RhaiSecretTarget],
    consume_secrets: bool,
) -> Result<RhaiSecretStore, RhaiHostError> {
    rhai_secrets::resolve_rhai_secret_store(repo_root, secret_targets, consume_secrets)
}

fn active_rhai_secret(repo_root: &Path, name: &str) -> Result<String, Box<EvalAltResult>> {
    rhai_secrets::active_rhai_secret(repo_root, name)
}

fn active_rhai_has_secret(repo_root: &Path, name: &str) -> Result<bool, Box<EvalAltResult>> {
    rhai_secrets::active_rhai_has_secret(repo_root, name)
}

fn active_rhai_set_secret(
    repo_root: &Path,
    name: &str,
    value: &str,
) -> Result<(), Box<EvalAltResult>> {
    rhai_secrets::active_rhai_set_secret(repo_root, name, value)
}

fn active_rhai_set_secrets(repo_root: &Path, values: Map) -> Result<(), Box<EvalAltResult>> {
    rhai_secrets::active_rhai_set_secrets(repo_root, values)
}

fn redact_active_rhai_secrets(input: &str) -> String {
    rhai_secrets::redact_active_rhai_secrets(input)
}

pub(crate) fn active_runtime_context_for_script(
    script_context: &ScriptContext,
) -> Result<EffigyRuntimeContext, RhaiHostError> {
    if let Some(context) = ACTIVE_RUNTIME_CONTEXT.with(|active| active.borrow().clone()) {
        return Ok(context);
    }
    EffigyRuntimeContext::capture_lossy(
        Some(script_context.cwd.clone()),
        Some(script_context.repo_root.clone()),
    )
    .map_err(|error| RhaiHostError::new(error.to_string()))
}

mod host_api;
mod network_support;
mod process_support;
mod rhai_secrets;
pub mod surface;
use host_api::register_host_api;
pub use rhai_secrets::install_session_access_provider;
pub use surface::{rhai_surface_functions, rhai_surface_json};

fn generate_jwt_env_keys_dynamic() -> Result<Dynamic, Box<EvalAltResult>> {
    let rng = SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng)
        .map_err(|_| rhai_runtime_error("failed to generate Ed25519 PKCS#8 keypair"))?;
    let keypair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref())
        .map_err(|_| rhai_runtime_error("failed to parse generated Ed25519 PKCS#8 keypair"))?;

    let mut map = Map::new();
    map.insert("private_key".into(), STANDARD.encode(pkcs8.as_ref()).into());
    map.insert(
        "public_key".into(),
        URL_SAFE_NO_PAD.encode(keypair.public_key().as_ref()).into(),
    );
    Ok(Dynamic::from_map(map))
}

fn generate_random_base64(size: i64) -> Result<String, Box<EvalAltResult>> {
    if size <= 0 {
        return Err(rhai_runtime_error(
            "generate_random_base64 size must be greater than zero",
        ));
    }
    let mut bytes = vec![0_u8; size as usize];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| rhai_runtime_error("failed to generate secure random bytes"))?;
    Ok(STANDARD.encode(bytes))
}

fn emit_host_log(message: &str, stderr: bool) -> std::io::Result<()> {
    use std::io::{self, IsTerminal, Write};

    let color_enabled = if stderr {
        resolve_color_enabled(OutputMode::from_env(), io::stderr().is_terminal())
    } else {
        resolve_color_enabled(OutputMode::from_env(), io::stdout().is_terminal())
    };
    let message = redact_active_rhai_secrets(message);
    let rendered = render_host_log_message(&message, color_enabled);
    if stderr {
        let mut handle = io::stderr().lock();
        handle.write_all(rendered.as_bytes())?;
        if !message.ends_with('\n') {
            handle.write_all(b"\n")?;
        }
        handle.flush()
    } else {
        let mut handle = io::stdout().lock();
        handle.write_all(rendered.as_bytes())?;
        if !message.ends_with('\n') {
            handle.write_all(b"\n")?;
        }
        handle.flush()
    }
}

fn render_host_log_message(message: &str, color_enabled: bool) -> String {
    message
        .split_inclusive('\n')
        .map(|line| render_host_log_line(line, color_enabled))
        .collect()
}

fn render_host_log_line(line: &str, color_enabled: bool) -> String {
    type StatusPrefix = (&'static str, fn(&Theme) -> Style);
    const STATUS_PREFIXES: [StatusPrefix; 10] = [
        ("[ok]", |theme| theme.success),
        ("[check]", |theme| theme.warning),
        ("[error]", |theme| theme.error),
        ("[warning]", |theme| theme.warning),
        ("[warn]", |theme| theme.warning),
        ("[info]", |theme| theme.label),
        ("[gateway]", |theme| theme.label),
        ("[bootstrap]", |theme| theme.label),
        ("[next]", |theme| theme.accent),
        ("[note]", |theme| theme.accent_soft),
    ];

    for (prefix, style) in STATUS_PREFIXES {
        if let Some(rest) = line.strip_prefix(prefix) {
            return format!(
                "{}{}",
                style_prefix(prefix, color_enabled, style(&Theme::default())),
                rest
            );
        }
    }
    line.to_owned()
}

fn style_prefix(prefix: &str, color_enabled: bool, style: Style) -> String {
    if !color_enabled {
        return prefix.to_owned();
    }
    format!("{}{}{}", style.render(), prefix, style.render_reset())
}

fn process_result_map(output: std::process::Output) -> Map {
    process_support::process_result_map(output)
}

fn reject_recursive_effigy_process(program: &str) -> Result<(), Box<EvalAltResult>> {
    process_support::reject_recursive_effigy_process(program)
}

fn configure_process_command(
    process: &mut ProcessCommand,
    base_cwd: &Path,
    options: Option<Map>,
) -> Result<PathBuf, Box<EvalAltResult>> {
    process_support::configure_process_command(process, base_cwd, options)
}

fn host_command_output_map(output: HostCommandOutput) -> Map {
    process_support::host_command_output_map(output)
}

// Module-based registration helpers

fn module_feature_no_args(
    module: &mut rhai::Module,
    function: &'static str,
    feature: &'static str,
    context: Arc<ScriptContext>,
    callbacks: HostCallbacks,
) {
    module.set_native_fn(function, move || -> Result<Dynamic, Box<EvalAltResult>> {
        run_feature_dynamic(&context, &callbacks, feature, json!({}))
    });
}

fn module_feature_options(
    module: &mut rhai::Module,
    function: &'static str,
    feature: &'static str,
    context: Arc<ScriptContext>,
    callbacks: HostCallbacks,
) {
    module.set_native_fn(
        function,
        move |options: Map| -> Result<Dynamic, Box<EvalAltResult>> {
            run_feature_dynamic(&context, &callbacks, feature, map_to_json(options)?)
        },
    );
}

fn module_feature_string(
    module: &mut rhai::Module,
    function: &'static str,
    feature: &'static str,
    key: &'static str,
    context: Arc<ScriptContext>,
    callbacks: HostCallbacks,
) {
    module.set_native_fn(
        function,
        move |value: ImmutableString| -> Result<Dynamic, Box<EvalAltResult>> {
            run_feature_dynamic(
                &context,
                &callbacks,
                feature,
                json!({ key: value.as_str() }),
            )
        },
    );
}

fn module_feature_get_value(
    module: &mut rhai::Module,
    function: &'static str,
    feature: &'static str,
    key: &'static str,
    context: Arc<ScriptContext>,
    callbacks: HostCallbacks,
) {
    module.set_native_fn(
        function,
        move |value: ImmutableString| -> Result<Dynamic, Box<EvalAltResult>> {
            let output = (callbacks.run_feature)(
                &context.repo_root,
                feature,
                json!({ key: value.as_str() }),
            )
            .map_err(|error| rhai_runtime_error(error.message))?;
            let value: serde_json::Value = serde_json::from_str(&output)
                .map_err(|error| rhai_runtime_error(error.to_string()))?;
            let Some(value) = value.get("value") else {
                return Ok(Dynamic::UNIT);
            };
            if value.is_null() {
                return Ok(Dynamic::UNIT);
            }
            rhai::serde::to_dynamic(value.clone())
                .map_err(|error| rhai_runtime_error(error.to_string()))
        },
    );
}

fn module_feature_string_options(
    module: &mut rhai::Module,
    function: &'static str,
    feature: &'static str,
    key: &'static str,
    context: Arc<ScriptContext>,
    callbacks: HostCallbacks,
) {
    let no_options_context = context.clone();
    let no_options_callbacks = callbacks.clone();
    module.set_native_fn(
        function,
        move |value: ImmutableString| -> Result<Dynamic, Box<EvalAltResult>> {
            run_feature_dynamic(
                &no_options_context,
                &no_options_callbacks,
                feature,
                json!({ key: value.as_str() }),
            )
        },
    );
    module.set_native_fn(
        function,
        move |value: ImmutableString, options: Map| -> Result<Dynamic, Box<EvalAltResult>> {
            let mut options = map_to_json_object(options)?;
            options.insert(key.to_owned(), json!(value.as_str()));
            run_feature_dynamic(&context, &callbacks, feature, Value::Object(options))
        },
    );
}

fn module_feature_two_strings(
    module: &mut rhai::Module,
    function: &'static str,
    feature: &'static str,
    keys: [&'static str; 2],
    context: Arc<ScriptContext>,
    callbacks: HostCallbacks,
) {
    module.set_native_fn(
        function,
        move |first: ImmutableString,
              second: ImmutableString|
              -> Result<Dynamic, Box<EvalAltResult>> {
            run_feature_dynamic(
                &context,
                &callbacks,
                feature,
                json!({ keys[0]: first.as_str(), keys[1]: second.as_str() }),
            )
        },
    );
}

fn run_feature_dynamic(
    context: &ScriptContext,
    callbacks: &HostCallbacks,
    feature: &str,
    options: Value,
) -> Result<Dynamic, Box<EvalAltResult>> {
    let output = (callbacks.run_feature)(&context.repo_root, feature, options)
        .map_err(|error| rhai_runtime_error(error.message))?;
    if output.trim().is_empty() {
        return rhai::serde::to_dynamic(json!({ "ok": true }))
            .map_err(|error| rhai_runtime_error(error.to_string()));
    }
    let value: serde_json::Value =
        serde_json::from_str(&output).map_err(|error| rhai_runtime_error(error.to_string()))?;
    rhai::serde::to_dynamic(value).map_err(|error| rhai_runtime_error(error.to_string()))
}

fn map_to_json(options: Map) -> Result<Value, Box<EvalAltResult>> {
    Ok(Value::Object(map_to_json_object(options)?))
}

fn map_to_json_object(options: Map) -> Result<serde_json::Map<String, Value>, Box<EvalAltResult>> {
    let dynamic = Dynamic::from_map(options);
    let value: serde_json::Value = rhai::serde::from_dynamic(&dynamic)
        .map_err(|error| rhai_runtime_error(error.to_string()))?;
    match value {
        Value::Object(map) => Ok(map),
        _ => Err(rhai_runtime_error("feature options must be a map")),
    }
}

fn json_object_bool_option(
    options: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<bool>, Box<EvalAltResult>> {
    match options.get(key) {
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(Value::Null) | None => Ok(None),
        Some(_) => Err(rhai_runtime_error(format!("`{key}` must be a bool"))),
    }
}

fn json_object_string_option(
    options: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<String>, Box<EvalAltResult>> {
    match options.get(key) {
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(Value::Null) | None => Ok(None),
        Some(_) => Err(rhai_runtime_error(format!("`{key}` must be a string"))),
    }
}

fn json_object_usize_option(
    options: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<usize>, Box<EvalAltResult>> {
    match options.get(key) {
        Some(Value::Number(value)) => value
            .as_u64()
            .map(|value| Some(value as usize))
            .ok_or_else(|| rhai_runtime_error(format!("`{key}` must be a usize"))),
        Some(Value::Null) | None => Ok(None),
        Some(_) => Err(rhai_runtime_error(format!("`{key}` must be a usize"))),
    }
}

fn dynamic_array_to_strings(args: &Array) -> Result<Vec<String>, Box<EvalAltResult>> {
    args.iter()
        .map(|value| {
            if value.is_string() {
                Ok(value.clone_cast::<String>())
            } else {
                Ok(value.to_string())
            }
        })
        .collect()
}

fn effigy_result_map(result: Result<String, EffigyCommandError>) -> Map {
    let mut map = Map::new();
    match result {
        Ok(output) => {
            map.insert("status".into(), Dynamic::from_int(0));
            map.insert("success".into(), Dynamic::from_bool(true));
            map.insert("output".into(), redact_active_rhai_secrets(&output).into());
            map.insert("error".into(), "".into());
            map.insert("rendered_output".into(), "".into());
        }
        Err(error) => {
            map.insert("status".into(), Dynamic::from_int(1));
            map.insert("success".into(), Dynamic::from_bool(false));
            map.insert("output".into(), String::new().into());
            map.insert(
                "error".into(),
                redact_active_rhai_secrets(&error.message).into(),
            );
            map.insert(
                "rendered_output".into(),
                redact_active_rhai_secrets(&error.rendered_output).into(),
            );
        }
    }
    map
}

fn resolve_runtime_path(cwd: &Path, raw: &str) -> PathBuf {
    let path = Path::new(raw);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    }
}

fn allocate_temp_dir(prefix: &str) -> Result<PathBuf, RhaiHostError> {
    let sanitized = if prefix.is_empty() {
        "effigy-rhai"
    } else {
        prefix
    };
    let base = std::env::temp_dir();
    let pid = std::process::id();
    for _ in 0..256 {
        let nonce = RHAI_TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| RhaiHostError::new(error.to_string()))?
            .as_millis();
        let candidate = base.join(format!("{sanitized}-{pid}-{millis}-{nonce}"));
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err(RhaiHostError::new(format!(
        "failed to allocate unique temp dir for {sanitized}"
    )))
}

fn with_local_node_bin_path(process: &mut ProcessCommand, cwd: &Path) {
    process_support::with_local_node_bin_path(process, cwd)
}

fn run_process_streaming(
    program: &str,
    args: &[String],
    cwd: &Path,
) -> Result<Map, Box<EvalAltResult>> {
    process_support::run_process_streaming(program, args, cwd)
}

fn run_process_streaming_with_options(
    program: &str,
    args: &[String],
    base_cwd: &Path,
    options: Option<Map>,
) -> Result<Map, Box<EvalAltResult>> {
    process_support::run_process_streaming_with_options(program, args, base_cwd, options)
}

fn run_process_teeing(
    program: &str,
    args: &[String],
    cwd: &Path,
) -> Result<Map, Box<EvalAltResult>> {
    process_support::run_process_teeing(program, args, cwd)
}

fn run_process_teeing_with_options(
    program: &str,
    args: &[String],
    base_cwd: &Path,
    options: Option<Map>,
) -> Result<Map, Box<EvalAltResult>> {
    process_support::run_process_teeing_with_options(program, args, base_cwd, options)
}

fn rhai_runtime_error(message: impl Into<String>) -> Box<EvalAltResult> {
    process_support::rhai_runtime_error(message)
}

#[cfg(test)]
mod tests;
