use effigy_ui::steps::ProgressFrame;
use std::ffi::OsString;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::{Command as ProcessCommand, Stdio};
#[cfg(unix)]
use std::time::Duration;

use effigy_cli::{
    GatewayArgs, GatewayPrivateArgs, GatewaySubcommand, InternalGatewayArgs,
    InternalGatewayIdentityArgs,
};
use effigy_gateway::identity::{self, GatewayIdentityProbe, GatewayRecordSnapshot};
use effigy_gateway::routes::RouteTable;
use effigy_gateway::server::{
    self, GatewayConfig, GatewayProcessProbe, GatewayStatus, VerifiedGatewayStatus,
};
use effigy_gateway::tls::TlsConfig;
use effigy_ui::style_text;
use effigy_ui::theme::is_ci_environment;
use effigy_ui::theme::{resolve_color_enabled, Theme};
use effigy_ui::OutputMode;
use serde_json::json;
use std::cell::Cell;
use std::io::IsTerminal;

use super::error::RunnerError;
use super::feedback::live_progress;
use daemon::normalize_gateway_daemon_output;
use daemon::{
    spawn_gateway_daemon, stop_gateway_process, stop_gateway_process_for_replacement,
    stop_private_gateway_process, wait_for_private_gateway_ready,
};
use effigy_gateway::operator::{StartPhase, StopPhase};
use effigy_ui::steps::{live_step, ProgressSource};
use elevation::{gateway_invocation_is_escalated, prepare_gateway_state_for_elevated_run};

mod daemon;
mod elevation;
mod fixture;

pub(super) const GATEWAY_DIR_NAME: &str = ".effigy/gateway";
pub(super) const GATEWAY_ESCALATED_ENV: &str = "EFFIGY_GATEWAY_ESCALATED";
pub(super) const GATEWAY_PRIVATE_STATE_ROOT_ENV: &str =
    effigy_gateway::private_state::PRIVATE_STATE_ROOT_ENV;
#[cfg(unix)]
const MANAGED_GATEWAY_START_TIMEOUT: Duration = Duration::from_secs(35);

/// Why a managed auto-start decided to run the gateway command. Startup text
/// keys off this so an unknown live daemon is never called simply "down".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ManagedStartState {
    /// Records proved the gateway is not running.
    Stopped,
    /// The managed override skips the preflight, so state is unverified.
    Unverified,
}

fn managed_startup_notice(state: ManagedStartState) -> &'static str {
    match state {
        ManagedStartState::Stopped => {
            "gateway is stopped; starting local DNS/proxy. If an administrator prompt appears, approve it in this terminal; startup is bounded to 35 seconds"
        }
        ManagedStartState::Unverified => {
            "starting local DNS/proxy. If an administrator prompt appears, approve it in this terminal; startup is bounded to 35 seconds"
        }
    }
}

#[cfg(test)]
thread_local! {
    static TEST_GATEWAY_HOME: std::cell::RefCell<Option<PathBuf>> = const {
        std::cell::RefCell::new(None)
    };
    static DEFAULT_TEST_GATEWAY_HOME: tempfile::TempDir = tempfile::tempdir().expect("private gateway test home");
}

#[cfg(test)]
pub(in crate::runner) struct TestGatewayHomeGuard {
    previous: Option<PathBuf>,
}

#[cfg(test)]
pub(in crate::runner) fn set_test_gateway_home(path: &std::path::Path) -> TestGatewayHomeGuard {
    let previous = TEST_GATEWAY_HOME.with(|home| home.replace(Some(path.to_path_buf())));
    TestGatewayHomeGuard { previous }
}

#[cfg(test)]
impl Drop for TestGatewayHomeGuard {
    fn drop(&mut self) {
        TEST_GATEWAY_HOME.with(|home| {
            home.replace(self.previous.take());
        });
    }
}

pub(super) fn run_gateway(args: GatewayArgs) -> Result<String, RunnerError> {
    if let GatewaySubcommand::Setup {
        ref suffixes,
        remove,
    } = args.subcommand
    {
        return run_gateway_setup(suffixes, remove, args.output_json);
    }
    let config = gateway_config_with_private(args.private.as_ref())?;
    match args.subcommand {
        GatewaySubcommand::Setup { .. } => unreachable!("setup dispatched before config"),
        GatewaySubcommand::Up => run_gateway_up_with_config(&config, args.output_json),
        GatewaySubcommand::Down => run_gateway_down_with_config(&config, args.output_json),
        GatewaySubcommand::Restart => run_gateway_restart_with_config(&config, args.output_json),
        GatewaySubcommand::Status => run_gateway_status_with_config(&config, args.output_json),
        GatewaySubcommand::SetupTls => run_gateway_setup_tls_with_config(&config, args.output_json),
    }
}

/// `up` starts the gateway when none is running and otherwise uses the one that
/// runs, whichever Effigy build started it. Only the operator commands
/// `effigy gateway down` and `effigy gateway up` stop or replace a gateway.
pub(in crate::runner) fn gateway_up_for_managed_task(command: &str) -> Result<(), RunnerError> {
    let config = gateway_config()?;
    refuse_a_fixtures_operator_gateway_mutation(&config)?;
    managed_gateway_up(
        &config,
        command,
        operator_gateway_up,
        verified_gateway_status_for_up,
    )
}

/// The managed start `container up` runs. A private root or an
/// installed-override build takes the preflight-and-command path. The machine
/// gateway starts through the operator lifecycle, but under the same managed
/// rule: only a positively stopped gateway is started, a running or unverifiable
/// one is never started or replaced, and an unverifiable one is reported as
/// such rather than claimed up (effigy#480). Both starts are injected so tests
/// drive this branch without touching the machine gateway.
pub(in crate::runner) fn managed_gateway_up(
    config: &GatewayConfig,
    command: &str,
    operator_up: impl FnOnce(&GatewayConfig) -> Result<ManagedStartOutcome, RunnerError>,
    preflight: impl FnOnce(&GatewayConfig) -> GatewayUpStatusProbe,
) -> Result<(), RunnerError> {
    if config.is_private() || effigy_core::executable_override::current().is_some() {
        return gateway_up_for_managed_task_with(command, preflight);
    }
    match preflight(config).status {
        Ok(running) => {
            settle_outdated_gateway_for_managed_start(
                config,
                running.status.binary_version.as_deref(),
            );
            Ok(())
        }
        Err(effigy_gateway::GatewayError::NotRunning) => {
            // A task run, not an operator command: name it as what it is.
            emit_gateway_startup_notice(ManagedStartState::Stopped);
            record_managed_gateway_start(config);
            // The operator reports what it observed. Only a verified ready
            // gateway is a start this caller can rely on: `up` reuses whatever
            // it finds, including a gateway it could not verify, so an
            // unchecked status here would become a false running claim.
            operator_up(config)?.require_verified()
        }
        // An ambiguous process state is reported, never claimed up, and no
        // start or replacement is attempted.
        Err(error @ effigy_gateway::GatewayError::ProcessStateUnknown { .. }) => {
            eprintln!("[gateway] cannot verify the running gateway ({error}); proceeding without starting or replacing it");
            Ok(())
        }
        // Every other refusal stays the operator lifecycle's own refusal, as it
        // was before this branch preflighted: a legacy identity, or an
        // unreadable or malformed record. Its observation is checked too, so a
        // start that never verified a ready gateway is never claimed up.
        Err(_) => operator_up(config)?.require_verified(),
    }
}

/// What the operator lifecycle observed when a managed start ran. A start is
/// `ready` only when the gateway's own identity and self-test verified it; an
/// unverified observation keeps its own status so a caller can report it
/// instead of naming the gateway running (effigy#480).
pub(in crate::runner) struct ManagedStartOutcome {
    pub(in crate::runner) status: &'static str,
    pub(in crate::runner) ready: bool,
    pub(in crate::runner) reason: Option<String>,
}

impl ManagedStartOutcome {
    /// Continue only on a verified running gateway. Anything else — an
    /// unverifiable identity, a gateway still starting, or a start that never
    /// became ready — is a refusal naming what was observed.
    fn require_verified(self) -> Result<(), RunnerError> {
        if self.ready {
            return Ok(());
        }
        let reason = self
            .reason
            .map(|reason| format!(": {reason}"))
            .unwrap_or_default();
        Err(RunnerError::task_invocation(format!(
            "the managed gateway start did not verify a running gateway (operator status `{}`{reason}); refusing to continue as if the gateway were up. `effigy gateway status` reports the observation; if it is unverifiable, ask the host administrator to confirm the daemon is stopped, then `effigy gateway down` and `effigy gateway up` replace it",
            self.status,
        )))
    }
}

impl From<effigy_gateway::operator::Status> for ManagedStartOutcome {
    fn from(status: effigy_gateway::operator::Status) -> Self {
        Self {
            status: status.status,
            ready: status.ready,
            reason: status.reason,
        }
    }
}

fn operator_gateway_up(config: &GatewayConfig) -> Result<ManagedStartOutcome, RunnerError> {
    effigy_gateway::operator::up(config)
        .map(ManagedStartOutcome::from)
        .map_err(|e| RunnerError::task_invocation(e.to_string()))
}

/// One bounded event names an operator action at the command boundary, before
/// its first effect. The shared gateway lifecycle helpers write no event, so an
/// internal caller — a `setup` step or a managed task start — can never appear
/// as an explicit gateway command (effigy#450 review).
fn record_operator_action(
    config: &GatewayConfig,
    action: effigy_kernel::run::OperatorAction,
    cause: &str,
) {
    if let Some(directory) = config.pid_file_path.parent() {
        effigy_kernel::run::record_gateway_operator(directory, action, cause);
    }
}

/// `gateway up` from a command line.
fn record_gateway_up_command(config: &GatewayConfig) {
    record_operator_action(
        config,
        effigy_kernel::run::OperatorAction::Up,
        "gateway up command",
    );
}

/// `gateway down` from a command line.
fn record_gateway_down_command(config: &GatewayConfig) {
    record_operator_action(
        config,
        effigy_kernel::run::OperatorAction::Down,
        "gateway down command",
    );
}

/// A task run asking Effigy to start the gateway on its behalf.
fn record_managed_gateway_start(config: &GatewayConfig) {
    record_operator_action(
        config,
        effigy_kernel::run::OperatorAction::Up,
        "managed gateway start",
    );
}

/// `gateway setup`, applied or removed. It is one action, so it is one event.
fn record_gateway_setup(config: &GatewayConfig, remove: bool) {
    record_operator_action(
        config,
        effigy_kernel::run::OperatorAction::Setup,
        if remove {
            "gateway setup remove command"
        } else {
            "gateway setup command"
        },
    );
}

/// A test harness or fixture never starts, stops or replaces the machine
/// gateway: its invocation would run this checkout's build as the operator
/// daemon, or stop the operator's one (papercut 01530b7e, 06d1cd9e). Fixtures
/// own a private gateway root.
fn refuse_a_fixtures_operator_gateway_mutation(config: &GatewayConfig) -> Result<(), RunnerError> {
    refuse_a_fixtures_operator_gateway_mutation_with(
        config,
        gateway_process_is_test_harness(),
        gateway_process_is_fixture(),
    )
}

/// [`refuse_a_fixtures_operator_gateway_mutation`] over explicit process facts,
/// so a test drives the real refusal without pretending to be a fixture.
fn refuse_a_fixtures_operator_gateway_mutation_with(
    config: &GatewayConfig,
    test_harness: bool,
    fixture: bool,
) -> Result<(), RunnerError> {
    if may_drive_the_operator_gateway(config.is_private(), test_harness, fixture) {
        return Ok(());
    }
    Err(RunnerError::task_invocation(format!(
        "this is a fixture process with no private gateway root; refusing to start, stop or replace the machine gateway. Set `{GATEWAY_PRIVATE_STATE_ROOT_ENV}` to an owned directory"
    )))
}

/// Whether this is a unit-test build. A unit-test build reads an isolated
/// standard gateway directory, so it can never reach the machine gateway.
fn gateway_process_is_test_harness() -> bool {
    !cfg!(test)
        && std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|parent| parent.ends_with("deps")))
            .unwrap_or(false)
}

/// Whether this process is a fixture or runs under a test harness.
fn gateway_process_is_fixture() -> bool {
    cfg!(debug_assertions)
        && !cfg!(test)
        && std::env::vars_os()
            .any(|(key, _)| key.to_string_lossy().starts_with("EFFIGY_TEST_") || key == "NEXTEST")
}

/// Only a released binary outside a fixture may start, stop or replace the
/// machine gateway.
fn may_drive_the_operator_gateway(private: bool, test_harness: bool, fixture: bool) -> bool {
    private || !(test_harness || fixture)
}

/// A managed start never acquires replacement authority. Only positive absence
/// starts a daemon; unavailable observations warn and let the caller proceed.
fn gateway_up_for_managed_task_with(
    command: &str,
    preflight: impl FnOnce(&GatewayConfig) -> GatewayUpStatusProbe,
) -> Result<(), RunnerError> {
    let state = if effigy_core::executable_override::current().is_some() {
        ManagedStartState::Unverified
    } else {
        let config = gateway_config()?;
        match preflight(&config).status {
            Ok(running) => {
                settle_outdated_gateway_for_managed_start(
                    &config,
                    running.status.binary_version.as_deref(),
                );
                return Ok(());
            }
            Err(effigy_gateway::GatewayError::NotRunning) => ManagedStartState::Stopped,
            Err(error) => {
                eprintln!("[gateway] cannot verify the running gateway ({error}); proceeding without starting or replacing it");
                return Ok(());
            }
        }
    };
    emit_gateway_startup_notice(state);
    run_managed_gateway_start(command)
}

/// One warning when the gateway is running a different Effigy build: the
/// structured block names both builds, the anomaly and the one command that
/// reloads the gateway. `None` when the gateway already runs this build.
fn gateway_build_mismatch_warning(binary_version: Option<&str>) -> Option<String> {
    let current = effigy_core::build_info::active_version();
    if binary_version == Some(current.as_str()) {
        return None;
    }
    Some(
        effigy_ui::HumanError::new("Gateway is running a different Effigy build")
            .explain(format!(
                "the running gateway serves the build that started it; this binary is {current}"
            ))
            .next_action("Run `effigy gateway restart` to reload the gateway on the current build")
            .detail("running", binary_version.unwrap_or("unknown"))
            .detail("current", current.as_str())
            .render_warning_text(),
    )
}

/// A managed start never replaces the gateway that runs. A gateway on another
/// build is named in one warning, or, on an interactive terminal, offered once
/// as a reload; a fixture or test process never reaches here.
fn settle_outdated_gateway_for_managed_start(config: &GatewayConfig, binary_version: Option<&str>) {
    let Some(warning) = gateway_build_mismatch_warning(binary_version) else {
        return;
    };
    let current = effigy_core::build_info::active_version();
    let running = binary_version.unwrap_or("unknown").to_owned();
    let _ = settle_outdated_gateway(
        &running,
        &current,
        warning,
        // A managed start carries no output flag of its own: only a terminal
        // stdout proves this run is a person's, not an envelope or a pipe.
        managed_gateway_reload_interactive(),
        prompt_gateway_reload,
        || {
            // A managed start that reloads writes the one event this process
            // records for it, before the first replacement effect.
            record_managed_gateway_start(config);
            reload_gateway_now(config)
        },
    );
}

/// What a person answered to the one reload question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GatewayReloadAnswer {
    /// Enter, `y` or `yes`: stop the outdated gateway and start this build.
    Reload,
    /// `n`, `no`, any other word, EOF, or an unreadable stdin: keep it running.
    Keep,
}

/// What became of a running gateway on another build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GatewayReloadOutcome {
    /// The gateway was stopped and started again on this build.
    Reloaded,
    /// The running gateway stays as it is.
    Kept,
    /// A requested reload failed; the warning already names the failure.
    ReloadFailed,
}

/// Process and terminal facts used to decide whether a gateway reload prompt
/// is appropriate.
#[derive(Debug, Clone, Copy, Default)]
struct GatewayReloadPromptFacts {
    output_json: bool,
    stdin_is_terminal: bool,
    stderr_is_terminal: bool,
    ci: bool,
    test_harness: bool,
    fixture: bool,
    in_managed_pane: bool,
}

/// Whether this process may ask a person to reload the gateway. It never
/// prompts in a JSON or CI run, without a terminal on both input and output, or
/// from a test harness or fixture (`#382`: a test never replaces the machine
/// gateway).
fn gateway_reload_may_prompt(facts: GatewayReloadPromptFacts, prompt_allowed: bool) -> bool {
    prompt_allowed
        && !facts.output_json
        && !facts.ci
        && !facts.in_managed_pane
        && facts.stdin_is_terminal
        && facts.stderr_is_terminal
        && may_drive_the_operator_gateway(false, facts.test_harness, facts.fixture)
}

/// [`gateway_reload_may_prompt`] for this process, given the caller's output
/// mode: whether this run may ask a person to reload the gateway.
fn gateway_reload_interactive(output_json: bool) -> bool {
    gateway_reload_may_prompt(
        GatewayReloadPromptFacts {
            output_json,
            stdin_is_terminal: std::io::stdin().is_terminal(),
            stderr_is_terminal: std::io::stderr().is_terminal(),
            ci: is_ci_environment(),
            test_harness: gateway_process_is_test_harness(),
            fixture: gateway_process_is_fixture(),
            in_managed_pane: effigy_ui::steps::in_managed_pane(),
        },
        effigy_ui::steps::interactive_prompt_allowed(),
    )
}

/// [`gateway_reload_interactive`] for a managed start (`dev`, `container up`),
/// which carries no output flag of its own: the CLI entrypoint's process-wide
/// JSON answer is the same `--json` decision the command was dispatched with, so
/// a terminal `--json` run never prompts. A stream's terminal state is never
/// evidence either way.
fn managed_gateway_reload_interactive() -> bool {
    managed_gateway_reload_interactive_with(
        GatewayReloadPromptFacts {
            output_json: effigy_ui::steps::json_output(),
            stdin_is_terminal: std::io::stdin().is_terminal(),
            stderr_is_terminal: std::io::stderr().is_terminal(),
            ci: is_ci_environment(),
            test_harness: gateway_process_is_test_harness(),
            fixture: gateway_process_is_fixture(),
            in_managed_pane: effigy_ui::steps::in_managed_pane(),
        },
        |name| std::env::var_os(name),
    )
}

/// [`managed_gateway_reload_interactive`] over explicit facts, so a test drives
/// every managed-start answer without writing the process-wide step state.
fn managed_gateway_reload_interactive_with(
    facts: GatewayReloadPromptFacts,
    read_env: impl FnMut(&str) -> Option<std::ffi::OsString>,
) -> bool {
    gateway_reload_may_prompt(
        facts,
        effigy_ui::steps::interactive_prompt_allowed_with(read_env),
    )
}

/// The answer a line of input carries. An empty line, `y` or `yes` reloads
/// (the question's default); everything else keeps the gateway.
fn parse_gateway_reload_answer(line: Option<&str>) -> GatewayReloadAnswer {
    match line.map(str::trim).map(str::to_ascii_lowercase) {
        Some(answer) if answer.is_empty() || answer == "y" || answer == "yes" => {
            GatewayReloadAnswer::Reload
        }
        _ => GatewayReloadAnswer::Keep,
    }
}

/// Ask the one reload question on stderr and read one line from stdin. EOF or
/// an unreadable line keeps the gateway, so a closed stdin never reloads it.
fn prompt_gateway_reload(running: &str, current: &str) -> GatewayReloadAnswer {
    use std::io::{BufRead as _, Write as _};
    effigy_ui::steps::prompt_terminal_stderr(|stdin, stderr| {
        let _ = write!(
            stderr,
            "Gateway is running build {running} (current is {current}). Reload gateway now? [Y/n]: "
        );
        let _ = stderr.flush();
        let mut answer = String::new();
        match stdin.read_line(&mut answer) {
            Ok(0) => GatewayReloadAnswer::Keep,
            Ok(_) => parse_gateway_reload_answer(Some(&answer)),
            Err(_) => GatewayReloadAnswer::Keep,
        }
    })
}

/// Settle a running gateway on another build: keep it and explain how to reload
/// it, or ask, and reload when the person agrees. The prompt and the reload are
/// injected, so every branch is testable without a terminal or a real gateway.
fn settle_outdated_gateway(
    running: &str,
    current: &str,
    warning: String,
    interactive: bool,
    prompt: impl FnOnce(&str, &str) -> GatewayReloadAnswer,
    reload: impl FnOnce() -> Result<(), String>,
) -> GatewayReloadOutcome {
    if !interactive {
        effigy_ui::steps::print_line(&warning);
        return GatewayReloadOutcome::Kept;
    }
    match prompt(running, current) {
        GatewayReloadAnswer::Keep => {
            effigy_ui::steps::print_line(&format!(
                "[gateway] keeping running gateway ({running}); run `effigy gateway restart` when ready"
            ));
            GatewayReloadOutcome::Kept
        }
        GatewayReloadAnswer::Reload => match reload() {
            Ok(()) => {
                effigy_ui::steps::print_line(&format!(
                    "[gateway] reloaded gateway ({running} \u{2192} {current})"
                ));
                GatewayReloadOutcome::Reloaded
            }
            Err(error) => {
                effigy_ui::steps::print_line(
                    &effigy_ui::HumanError::new("The gateway could not be reloaded")
                        .explain(format!("reloading it on build {current} failed: {error}"))
                        .next_action("Run `effigy gateway restart` and read its output")
                        .detail("running", running)
                        .detail("current", current)
                        .render_warning_text(),
                );
                GatewayReloadOutcome::ReloadFailed
            }
        },
    }
}

/// Replace the running gateway on this build: the same stop and start the
/// explicit commands run. It writes no event of its own: the command boundary
/// that asked for the reload already recorded its one action.
fn reload_gateway_now(config: &GatewayConfig) -> Result<(), String> {
    stop_gateway_with_config(config, false).map_err(|error| error.to_string())?;
    start_gateway_with_config(config, false).map_err(|error| error.to_string())?;
    Ok(())
}

fn run_managed_gateway_start(command: &str) -> Result<(), RunnerError> {
    // Keep the operator terminal available to sudo/osascript authentication,
    // while bounding the complete managed startup handoff and retaining its
    // output for an actionable failure.
    let _terminal = effigy_ui::steps::suspend_terminal();
    let mut start = ProcessCommand::new("sh");
    start
        .arg("-lc")
        .arg(command)
        .stdin(_terminal.inherit_stdio())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    let output = elevation::run_bounded_gateway_subprocess(
        &mut start,
        "managed gateway auto-start",
        MANAGED_GATEWAY_START_TIMEOUT,
    )?;
    #[cfg(not(unix))]
    let output = start
        .spawn()
        .map_err(RunnerError::Cwd)?
        .wait_with_output()
        .map_err(RunnerError::Cwd)?;
    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let detail = if !stderr.is_empty() {
            normalize_gateway_daemon_output(&stderr)
        } else if !stdout.is_empty() {
            normalize_gateway_daemon_output(&stdout)
        } else {
            "gateway startup failed without diagnostic output".to_owned()
        };
        Err(RunnerError::task_invocation(format!(
            "managed gateway auto-start failed: `{command}` exited with {}: {detail}",
            output.status
        )))
    }
}

pub(super) fn run_internal_gateway(args: InternalGatewayArgs) -> Result<String, RunnerError> {
    let config = gateway_config_with_private(args.private.as_ref())?;
    refuse_a_fixtures_operator_gateway_mutation(&config)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(RunnerError::Cwd)?;
    runtime
        .block_on(server::run_gateway(config))
        .map_err(|error| RunnerError::task_invocation(error.to_string()))?;
    Ok(String::new())
}

pub(super) fn run_internal_gateway_identity(
    args: InternalGatewayIdentityArgs,
) -> Result<String, RunnerError> {
    let operator_uid = std::env::var("EFFIGY_GATEWAY_OPERATOR_UID")
        .ok()
        .and_then(|value| value.parse::<u32>().ok());
    if !gateway_invocation_is_escalated()
        || !nix::unistd::Uid::effective().is_root()
        || operator_uid != Some(args.owner_uid)
    {
        return Ok(render_identity_reader_response(
            &args.digest,
            &args.target_digest,
            GatewayIdentityProbe::Unknown,
        ));
    }
    let config = gateway_config()?;
    if identity::gateway_target_digest(&config.pid_file_path).as_deref()
        != Some(args.target_digest.as_str())
    {
        return Ok(render_identity_reader_response(
            &args.digest,
            &args.target_digest,
            GatewayIdentityProbe::Unknown,
        ));
    }
    let result = identity::read_only_elevated_check(
        &config.pid_file_path,
        &args.digest,
        &args.target_digest,
        args.owner_uid,
    );
    Ok(render_identity_reader_response(
        &args.digest,
        &args.target_digest,
        result,
    ))
}

fn render_identity_reader_response(
    digest: &str,
    target_digest: &str,
    result: GatewayIdentityProbe,
) -> String {
    let result = match result {
        GatewayIdentityProbe::Matched => "matched",
        GatewayIdentityProbe::Mismatch => "mismatch",
        GatewayIdentityProbe::PermissionDenied | GatewayIdentityProbe::Unknown => "unknown",
    };
    json!({
        "schema": "effigy.gateway.identity-reader.v1",
        "digest": digest,
        "target_digest": target_digest,
        "result": result,
    })
    .to_string()
}

fn gateway_identity_probe(
    record: &identity::GatewayIdentityRecord,
    snapshot: &GatewayRecordSnapshot,
) -> GatewayIdentityProbe {
    gateway_identity_probe_with(
        record,
        snapshot,
        identity::probe_live_identity,
        |digest, target_digest, owner_uid| {
            elevation::read_gateway_identity_elevated(digest, target_digest, owner_uid)
        },
    )
}

fn gateway_identity_probe_with(
    record: &identity::GatewayIdentityRecord,
    snapshot: &GatewayRecordSnapshot,
    local_probe: impl FnOnce(&identity::GatewayIdentityRecord) -> GatewayIdentityProbe,
    elevated_reader: impl FnOnce(&str, &str, u32) -> Option<GatewayIdentityProbe>,
) -> GatewayIdentityProbe {
    if snapshot.record() != Some(record) {
        return GatewayIdentityProbe::Unknown;
    }
    match local_probe(record) {
        GatewayIdentityProbe::PermissionDenied => {
            let Some(digest) = snapshot.digest() else {
                return GatewayIdentityProbe::Unknown;
            };
            let Some(target_digest) = snapshot.target_digest() else {
                return GatewayIdentityProbe::Unknown;
            };
            elevated_reader(&digest, &target_digest, snapshot.owner_uid())
                .filter(|result| *result != GatewayIdentityProbe::PermissionDenied)
                .unwrap_or(GatewayIdentityProbe::Unknown)
        }
        result => result,
    }
}

pub(in crate::runner) struct GatewayUpStatusProbe {
    pub(in crate::runner) status: Result<VerifiedGatewayStatus, effigy_gateway::GatewayError>,
    pub(in crate::runner) identity_permission_denied: bool,
}

/// Keep replacement preflight read-only and local. If a live identity is
/// inaccessible, the caller can move the complete locked up lifecycle through
/// the existing elevation path once, where every poll and signal boundary
/// performs a fresh identity read without another administrator handoff.
fn verified_gateway_status_for_up(config: &GatewayConfig) -> GatewayUpStatusProbe {
    let identity_permission_denied = Cell::new(false);
    let status = server::get_verified_gateway_status_with(config, |record, _| {
        let result = identity::probe_live_identity(record);
        if result == GatewayIdentityProbe::PermissionDenied {
            identity_permission_denied.set(true);
        }
        result
    });
    GatewayUpStatusProbe {
        status,
        identity_permission_denied: identity_permission_denied.get(),
    }
}

fn verified_gateway_status(
    config: &GatewayConfig,
) -> Result<VerifiedGatewayStatus, effigy_gateway::GatewayError> {
    if config.is_private() {
        server::get_verified_gateway_status_with(config, |record, _| {
            identity::probe_live_identity(record)
        })
    } else {
        server::get_verified_gateway_status_with(config, gateway_identity_probe)
    }
}

/// Resolve a `get_status` result for a lifecycle command, with a bounded
/// same-field diagnosis hint.
///
/// Returns `Ok(Some(status))` for a confirmed running gateway, `Ok(None)` when
/// the records prove the gateway is stopped, and an error when the process
/// probe was unavailable or ambiguous. Callers must never treat that error as
/// "stopped": the PID records stay in place for reconciliation. The appended
/// `current diagnosis` line only names which gate (record, liveness probe, or
/// local identity read) is currently unproven. It performs read-only probes,
/// never signals, mutates, or elevates, and never marks an unknown gateway
/// running. Labels only; no raw probe output, paths, or secrets.
/// Bounded same-field hint for refusal paths that do not carry a status
/// result of their own. Read-only, labels only, never marks unknown running.
fn gateway_diagnosis_hint(config: &GatewayConfig) -> String {
    server::render_gateway_diagnosis(&server::diagnose_gateway_status(config))
}

fn resolve_gateway_status_for_config(
    config: &GatewayConfig,
    status: Result<VerifiedGatewayStatus, effigy_gateway::GatewayError>,
) -> Result<Option<VerifiedGatewayStatus>, RunnerError> {
    match status {
        Ok(status) => Ok(Some(status)),
        Err(effigy_gateway::GatewayError::NotRunning) => Ok(None),
        Err(error @ effigy_gateway::GatewayError::LegacyIdentityRequired { .. }) => {
            Err(RunnerError::task_invocation(error.to_string()))
        }
        Err(error) => Err(RunnerError::task_invocation(format!(
            "cannot determine gateway state ({error}); current diagnosis: {}; no signal was sent and the gateway PID record is left in place for reconciliation. If the reason is a permission denial for a root-owned gateway, rerun from an interactive admin-capable terminal and approve the bounded identity prompt",
            gateway_diagnosis_hint(config)
        )))
    }
}

#[derive(Debug)]
enum ExistingGateway {
    /// This build is the one running: reuse it and report it as it is.
    Reuse(Box<VerifiedGatewayStatus>),
    /// A gateway this command must replace before it can start its own.
    Running(Box<VerifiedGatewayStatus>),
    Absent,
}

/// Classify an existing gateway without signalling, deleting records, or
/// staging elevated state. Mutation happens only after the transition lock, and
/// the render for a reused gateway is the caller's own step so the route read it
/// needs stays observable.
fn inspect_existing_gateway(
    config: &GatewayConfig,
    status: Result<VerifiedGatewayStatus, effigy_gateway::GatewayError>,
) -> Result<ExistingGateway, RunnerError> {
    let Some(status) = resolve_gateway_status_for_config(config, status)? else {
        return Ok(ExistingGateway::Absent);
    };
    if gateway_status_matches_current_binary(&status) {
        return Ok(ExistingGateway::Reuse(Box::new(status)));
    }
    Ok(ExistingGateway::Running(Box::new(status)))
}

fn stop_existing_gateway(status: &VerifiedGatewayStatus) -> Result<(), RunnerError> {
    stop_existing_gateway_with(status, stop_gateway_process_for_replacement)
}

fn stop_existing_gateway_with(
    status: &VerifiedGatewayStatus,
    stop: impl FnOnce(&GatewayRecordSnapshot) -> Result<(), RunnerError>,
) -> Result<(), RunnerError> {
    stop(&status.snapshot)?;
    if !identity::remove_if_unchanged(&status.snapshot)
        .map_err(|error| RunnerError::task_invocation(error.to_string()))?
    {
        return Err(RunnerError::task_invocation(
            "gateway record changed during stop; refusing replacement",
        ));
    }
    Ok(())
}

#[cfg(test)]
fn run_gateway_down(output_json: bool) -> Result<String, RunnerError> {
    let config = gateway_config()?;
    run_gateway_down_with_config(&config, output_json)
}

#[cfg(test)]
fn run_gateway_status(output_json: bool) -> Result<String, RunnerError> {
    let config = gateway_config()?;
    run_gateway_status_with_config(&config, output_json)
}

fn run_gateway_up_with_config(
    config: &GatewayConfig,
    output_json: bool,
) -> Result<String, RunnerError> {
    refuse_a_fixtures_operator_gateway_mutation(config)?;
    record_gateway_up_command(config);
    start_gateway_with_config(config, output_json)
}

/// The start `gateway up` runs, without the command-boundary refusal and event:
/// `gateway restart` and the reload prompt record their own action.
fn start_gateway_with_config(
    config: &GatewayConfig,
    output_json: bool,
) -> Result<String, RunnerError> {
    if !config.is_private() {
        // `up` never replaces a running gateway, so one on another build is the
        // one case it reports without starting: named once, offered once as a
        // reload, and otherwise reported as it runs.
        if let Some(running) = settle_outdated_gateway_for_up(config, output_json)? {
            return render_gateway_up_status(&running, output_json);
        }
        let result = live_progress(
            "starting the gateway process",
            &format!("the gateway to answer on {}", config.proxy.bind_addr),
            |progress| {
                effigy_gateway::operator::up_observed(config, &|phase| {
                    observe_start(progress, &config.proxy.bind_addr.to_string(), phase)
                })
                .map_err(|e| RunnerError::task_invocation(e.to_string()))
            },
        )?;
        // The gateway answers; read what it will serve from the table already
        // published. This is a read of existing state, never a publication,
        // and its own step reports a read failure without failing the command.
        read_existing_routes_step(config);
        return render_gateway_up_status(&result, output_json);
    }
    run_private_gateway_up(config, output_json)
}

/// `gateway up` never replaces a running gateway, so a gateway on another
/// Effigy build is the one case it settles without starting: the caller gets
/// the status to report when the gateway stays, and `None` when it should take
/// its own start path. An unreadable or not-ready status stays that path's own
/// report.
fn settle_outdated_gateway_for_up(
    config: &GatewayConfig,
    output_json: bool,
) -> Result<Option<effigy_gateway::operator::Status>, RunnerError> {
    let Ok(status) = effigy_gateway::operator::status(config) else {
        return Ok(None);
    };
    let Some(warning) = gateway_build_mismatch_warning(status.binary_version.as_deref()) else {
        return Ok(None);
    };
    if !status.ready {
        return Ok(None);
    }
    let current = effigy_core::build_info::active_version();
    let running = status
        .binary_version
        .clone()
        .unwrap_or_else(|| "unknown".to_owned());
    let outcome = settle_outdated_gateway(
        &running,
        &current,
        warning,
        gateway_reload_interactive(output_json),
        prompt_gateway_reload,
        || reload_gateway_now(config),
    );
    // Whether it was reloaded or kept, this command reports the gateway it now
    // finds. A failed reload already printed its own warning, and the running
    // gateway is reported as it is.
    if outcome == GatewayReloadOutcome::Reloaded {
        return effigy_gateway::operator::status(config)
            .map(Some)
            .map_err(|error| RunnerError::task_invocation(error.to_string()));
    }
    Ok(Some(status))
}

fn render_gateway_up_status(
    status: &effigy_gateway::operator::Status,
    output_json: bool,
) -> Result<String, RunnerError> {
    Ok(if output_json {
        serde_json::to_string(status).map_err(|e| RunnerError::task_invocation(e.to_string()))?
    } else {
        format!(
            "Gateway {}{}",
            status.status,
            status
                .reason
                .as_ref()
                .map(|r| format!(": {r}"))
                .unwrap_or_default()
        )
    })
}

fn run_private_gateway_up(
    config: &GatewayConfig,
    output_json: bool,
) -> Result<String, RunnerError> {
    let _lock =
        effigy_gateway::transition_lock::GatewayTransitionLock::try_acquire(&config.pid_file_path)
            .map_err(|error| RunnerError::task_invocation(error.to_string()))?;
    let existing = live_progress(
        "reading the gateway record and process",
        &format!(
            "the gateway identity record at {}",
            config.pid_file_path.display()
        ),
        |progress| {
            prepare_gateway_state_for_elevated_run(config)?;
            let probe = verified_gateway_status_for_up(config);
            if probe.identity_permission_denied {
                return Err(RunnerError::task_invocation(format!(
                    "private gateway identity is unknown; current diagnosis: {}; refusing startup or replacement",
                    gateway_diagnosis_hint(config)
                )));
            }
            progress
                .update(|_| ProgressFrame::new("checking whether a gateway is already running"));
            inspect_existing_gateway(config, probe.status)
        },
    )?;
    match existing {
        ExistingGateway::Reuse(status) => {
            return report_reused_private_gateway(config, status.status, output_json)
        }
        ExistingGateway::Running(status) => {
            live_progress(
                &format!("stopping the gateway on pid {}", status.pid),
                &format!("gateway process {} to exit", status.pid),
                |progress| {
                    stop_existing_gateway(status.as_ref())?;
                    progress.update(|_| {
                        ProgressFrame::new("removing the private gateway addresses")
                            .waiting_for("the private gateway addresses to be released")
                    });
                    server::remove_private_gateway_addresses_if_unchanged(config, &status.snapshot)
                        .map_err(|error| RunnerError::task_invocation(error.to_string()))
                },
            )?;
        }
        ExistingGateway::Absent => {}
    }
    live_progress(
        "starting the gateway daemon",
        "the gateway daemon process to start",
        |progress| {
            spawn_gateway_daemon(config)?;
            wait_for_private_gateway_ready(config, progress)
        },
    )?;
    let status = verified_gateway_status(config)
        .map_err(|error| RunnerError::task_invocation(error.to_string()))?;
    let routes = read_private_route_facts(config)?;
    let tls = gateway_tls_summary(config, routes);
    render_gateway_up_result(
        config,
        GatewayUpState::Started(status.status),
        &tls,
        &[],
        output_json,
    )
}

/// Report a private gateway this command found already running as this build.
/// The table it serves is read in its own live step first, the same step the
/// started path uses, so reusing a gateway never skips the per-route progress.
fn report_reused_private_gateway(
    config: &GatewayConfig,
    status: GatewayStatus,
    output_json: bool,
) -> Result<String, RunnerError> {
    let routes = read_private_route_facts(config)?;
    let tls = gateway_tls_summary(config, routes);
    render_gateway_up_result(
        config,
        GatewayUpState::AlreadyRunning(status),
        &tls,
        &[],
        output_json,
    )
}

/// Read the private gateway's route table as its own live step: every route
/// becomes the current object with its position and certificate state, whether
/// this command is reusing a running gateway or reporting the one it started.
/// Only the table snapshot and certificate files are read — never a mkcert or
/// trust-store probe — and an unreadable table fails this command, as it always
/// has on this path. The table is read, never published.
fn read_private_route_facts(
    config: &GatewayConfig,
) -> Result<RouteCertificateSummary, RunnerError> {
    live_progress(
        "reading the route table",
        &format!("the route table at {}", config.route_table_path.display()),
        |progress| {
            let route_table = RouteTable::load(&config.route_table_path)
                .map_err(|error| RunnerError::task_invocation(error.to_string()))?;
            let count = route_table.len();
            let routes = summarize_published_routes(config, &route_table, progress);
            progress.update(|_| ProgressFrame::new(route_read_summary(count)));
            Ok(routes)
        },
    )
}

/// What a route read ends with: how many routes the existing table held.
fn route_read_summary(count: usize) -> String {
    match count {
        0 => "the route table has no routes registered yet".to_owned(),
        1 => "read 1 existing route from the route table".to_owned(),
        count => format!("read {count} existing routes from the route table"),
    }
}

fn run_gateway_down_with_config(
    config: &GatewayConfig,
    output_json: bool,
) -> Result<String, RunnerError> {
    refuse_a_fixtures_operator_gateway_mutation(config)?;
    record_gateway_down_command(config);
    stop_gateway_with_config(config, output_json)
}

/// The stop `gateway down` runs, without the command-boundary refusal and
/// event: `gateway restart` and the reload prompt record their own action.
fn stop_gateway_with_config(
    config: &GatewayConfig,
    output_json: bool,
) -> Result<String, RunnerError> {
    if !config.is_private() {
        let result = live_progress(
            "stopping the gateway process",
            &format!(
                "the gateway process to exit and its record at {} to clear",
                config.pid_file_path.display()
            ),
            |progress| {
                effigy_gateway::operator::down_observed(config, &|phase| {
                    observe_stop(progress, phase)
                })
                .map_err(|e| RunnerError::task_invocation(e.to_string()))
            },
        )?;
        return Ok(if output_json {
            serde_json::to_string(&result)
                .map_err(|e| RunnerError::task_invocation(e.to_string()))?
        } else {
            format!(
                "Gateway {}{}",
                result.status,
                result
                    .reason
                    .as_ref()
                    .map(|r| format!(": {r}"))
                    .unwrap_or_default()
            )
        });
    }
    let _lock =
        effigy_gateway::transition_lock::GatewayTransitionLock::try_acquire(&config.pid_file_path)
            .map_err(|error| RunnerError::task_invocation(error.to_string()))?;
    let status = live_progress(
        "reading the gateway record and process",
        &format!(
            "the gateway identity record at {}",
            config.pid_file_path.display()
        ),
        |progress| {
            let probe = verified_gateway_status_for_up(config);
            if probe.identity_permission_denied {
                return Err(RunnerError::task_invocation(format!(
                    "gateway process identity became unreadable while the transition lock was held; current diagnosis: {}; no signal was sent and gateway records are preserved. Rerun `effigy gateway down` from an interactive admin-capable terminal",
                    gateway_diagnosis_hint(config)
                )));
            }
            let status = resolve_gateway_status_for_config(config, probe.status)?;
            progress.update(|_| {
                ProgressFrame::new(match &status {
                    Some(running) => format!("gateway is running on pid {}", running.pid),
                    None => "the gateway is already stopped".to_owned(),
                })
            });
            Ok(status)
        },
    )?;
    let warnings: Vec<String> = Vec::new();

    if let Some(ref running) = status {
        live_progress(
            &format!("stopping the gateway process on pid {}", running.pid),
            &format!("gateway process {} to exit", running.pid),
            |_| {
                if config.is_private() {
                    stop_private_gateway_process(&running.snapshot)
                } else {
                    stop_gateway_process(&running.snapshot)
                }
            },
        )?;
    }
    if let Some(ref running) = status {
        match server::probe_gateway_process(running.pid) {
            GatewayProcessProbe::ConfirmedAbsent => {}
            GatewayProcessProbe::Running => {
                return Err(RunnerError::task_invocation(format!(
                    "gateway process {} is still running after shutdown attempt",
                    running.pid
                )));
            }
            GatewayProcessProbe::Unknown => {
                return Err(RunnerError::task_invocation(format!(
                    "cannot confirm gateway process {} stopped after shutdown attempt; PID record left in place",
                    running.pid
                )));
            }
        }
    }
    if let Some(running) = status.as_ref() {
        live_progress(
            "removing the gateway identity record",
            &format!(
                "the gateway identity record at {} to be removed",
                config.pid_file_path.display()
            ),
            |progress| {
                if !identity::remove_if_unchanged(&running.snapshot)
                    .map_err(|error| RunnerError::task_invocation(error.to_string()))?
                {
                    return Err(RunnerError::task_invocation(
                        "gateway record changed during stop; refusing to report it stopped",
                    ));
                }
                if config.is_private() {
                    progress.update(|_| {
                        ProgressFrame::new("removing the private gateway endpoint receipt")
                            .waiting_for("the private gateway endpoint receipt to be removed")
                    });
                }
                if config.is_private()
                    && !server::remove_private_gateway_addresses_if_unchanged(
                        config,
                        &running.snapshot,
                    )
                    .map_err(|error| RunnerError::task_invocation(error.to_string()))?
                {
                    return Err(RunnerError::task_invocation(
                        "private gateway endpoint receipt changed during shutdown; refusing to remove it",
                    ));
                }
                Ok(())
            },
        )?;
    }

    if output_json {
        return Ok(json!({
            "schema": "effigy.gateway.command.v1",
            "schema_version": 1,
            "ok": true,
            "action": "down",
            "running": false,
            "gateway_dir": config_dir_display(config),
            "pid": status.map(|value| value.pid),
            "warnings": warnings,
        })
        .to_string());
    }

    Ok(match status {
        Some(value) => format!(
            "{}[ok] gateway stopped\npid: {}\nstate: {}",
            render_warning_lines(&warnings),
            value.pid,
            config_dir_display(config)
        ),
        None => format!(
            "{}[info] gateway already stopped\nstate: {}",
            render_warning_lines(&warnings),
            config_dir_display(config)
        ),
    })
}

/// `effigy gateway restart`: stop the gateway when one runs, then start this
/// build. It is the one-command reload an upgraded binary names when the daemon
/// still serves an older build, and it works in text and `--json` alike.
fn run_gateway_restart_with_config(
    config: &GatewayConfig,
    output_json: bool,
) -> Result<String, RunnerError> {
    run_gateway_restart_with(
        config,
        output_json,
        refuse_a_fixtures_operator_gateway_mutation,
        |config| stop_gateway_with_config(config, false).map(|_| ()),
        |config| start_gateway_with_config(config, false).map(|_| ()),
    )
}

/// The restart's whole lifecycle: refuse a fixture before any effect, record the
/// one action, read the build that runs, stop, start, then report both builds.
/// The gate and the two effects are injected so a unit test proves their order,
/// the refusal and both renders without touching a machine gateway.
fn run_gateway_restart_with(
    config: &GatewayConfig,
    output_json: bool,
    gate: impl FnOnce(&GatewayConfig) -> Result<(), RunnerError>,
    stop: impl FnOnce(&GatewayConfig) -> Result<(), RunnerError>,
    start: impl FnOnce(&GatewayConfig) -> Result<(), RunnerError>,
) -> Result<String, RunnerError> {
    gate(config)?;
    // One action is one record: the restart is recorded as the `up` that
    // requested the replacement, with its cause naming the stop it performs.
    record_operator_action(
        config,
        effigy_kernel::run::OperatorAction::Up,
        "gateway restart command",
    );
    // The build that runs now is read before the stop clears its records.
    let previous = effigy_gateway::identity::read_gateway_version(&config.pid_file_path)
        .ok()
        .flatten();
    stop(config)?;
    start(config)?;
    let binary_version = effigy_gateway::identity::read_gateway_version(&config.pid_file_path)
        .ok()
        .flatten();
    render_gateway_restart_result(config, previous.as_deref(), binary_version, output_json)
}

fn render_gateway_restart_result(
    config: &GatewayConfig,
    previous: Option<&str>,
    binary_version: Option<String>,
    output_json: bool,
) -> Result<String, RunnerError> {
    if output_json {
        return Ok(json!({
            "schema": "effigy.gateway.command.v1",
            "schema_version": 1,
            "ok": true,
            "action": "restart",
            "running": true,
            "previous_binary_version": previous,
            "binary_version": binary_version,
            "gateway_dir": config_dir_display(config),
            "warnings": Vec::<String>::new(),
        })
        .to_string());
    }
    Ok(format!(
        "[ok] gateway restarted\nprevious_build: {}\nbinary_version: {}\nstate: {}",
        previous.unwrap_or("none (the gateway was stopped)"),
        binary_version.as_deref().unwrap_or("unknown"),
        config_dir_display(config),
    ))
}

/// Structured refusal for a gateway status this caller cannot prove.
///
/// The truth stays `unknown`: `ok` is false and the command exits non-zero, so
/// no caller can read this as a positive root-owned-gateway gate. What it adds
/// is the supported evidence a headless plan may gate on instead: the record,
/// process and identity labels plus the recorded PID, and the observation
/// precondition spelled out (papercut 0694ef12).
fn gateway_status_refusal_json(
    error: &'static str,
    message: &str,
    diagnosis: &effigy_gateway::server::GatewayStatusDiagnosis,
    recovery: serde_json::Value,
) -> serde_json::Value {
    use effigy_gateway::server::{GatewayProcessProbe, GatewayRecordKind};
    let process = diagnosis
        .process_probe
        .map(GatewayProcessProbe::label)
        .unwrap_or("not-probed");
    json!({
        "schema": "effigy.gateway.status.v1",
        "schema_version": 1,
        "ok": false,
        "exit_code": 1,
        "status": "unknown",
        "error": error,
        "message": message,
        "pid": diagnosis.pid,
        "observations": {
            "record": diagnosis.record.label(),
            "process": process,
            "identity": diagnosis.identity.label(),
        },
        "headless": {
            "precondition": "observations.record=authenticated and observations.process=running with a recorded pid",
            "satisfied": diagnosis.record == GatewayRecordKind::Authenticated
                && diagnosis.process_probe == Some(GatewayProcessProbe::Running)
                && diagnosis.pid.is_some(),
            "requires_exit_zero": false,
            "note": "a headless planner gates on these observations, never on `effigy gateway status` exit 0; identity=permission-denied or identity=unknown keeps the status unknown and the command non-zero"
        },
        "recovery": recovery,
    })
}

/// Build the refusal for one status command, from the same read-only diagnosis
/// the text message carries.
fn gateway_status_refusal(
    config: &GatewayConfig,
    error: &'static str,
    message: &str,
    recovery: serde_json::Value,
) -> RunnerError {
    let diagnosis = effigy_gateway::server::diagnose_gateway_status(config);
    let mut human = effigy_ui::HumanError::new(message);
    if let Some(action) = recovery.as_str().filter(|action| !action.trim().is_empty()) {
        human = human.next_action(action);
    }
    RunnerError::structured_json(
        gateway_status_refusal_json(error, message, &diagnosis, recovery),
        false,
        human,
        None,
    )
}

fn legacy_identity_recovery(pid: u32) -> serde_json::Value {
    json!({
        "pid": pid,
        "action": "Ask the host administrator to verify and stop the pre-0.14 gateway; after confirmed absence, remove only its old PID/version records and run effigy gateway up",
        "reason": "gateway.identity is missing"
    })
}

fn unverified_gateway_recovery() -> serde_json::Value {
    json!({
        "action": "Rerun from an interactive admin-capable terminal to approve the bounded read-only identity check, or migrate the legacy gateway with `effigy gateway setup`",
        "reason": "this caller cannot prove the recorded gateway generation"
    })
}

/// Status resolution for the `status` command only. A refusal is structured
/// when the caller asked for JSON; the text form keeps its diagnosis message.
fn resolve_status_for_status_command(
    config: &GatewayConfig,
    status: Result<VerifiedGatewayStatus, effigy_gateway::GatewayError>,
    output_json: bool,
) -> Result<Option<VerifiedGatewayStatus>, RunnerError> {
    if !output_json {
        return resolve_gateway_status_for_config(config, status);
    }
    match status {
        Ok(status) => Ok(Some(status)),
        Err(effigy_gateway::GatewayError::NotRunning) => Ok(None),
        Err(error @ effigy_gateway::GatewayError::LegacyIdentityRequired { pid }) => {
            Err(gateway_status_refusal(
                config,
                "legacy_identity_required",
                &error.to_string(),
                legacy_identity_recovery(pid),
            ))
        }
        Err(error) => Err(gateway_status_refusal(
            config,
            "gateway_status_unverified",
            &error.to_string(),
            unverified_gateway_recovery(),
        )),
    }
}

/// The plain-text `gateway status` report for the operator gateway: the state,
/// the build the running daemon reports, and the reload warning when that build
/// is not this one. The JSON payload keeps its own fields unchanged.
fn render_gateway_status_text(status: &effigy_gateway::operator::Status) -> String {
    let mut lines = vec![format!(
        "Gateway {}{}",
        status.status,
        status
            .reason
            .as_ref()
            .map(|reason| format!(": {reason}"))
            .unwrap_or_default()
    )];
    if let Some(version) = status.binary_version.as_deref() {
        lines.push(format!("binary_version: {version}"));
    }
    if status.ready {
        if let Some(warning) = gateway_build_mismatch_warning(status.binary_version.as_deref()) {
            lines.push(warning);
        }
    }
    lines.join("\n")
}

fn run_gateway_status_with_config(
    config: &GatewayConfig,
    output_json: bool,
) -> Result<String, RunnerError> {
    if !config.is_private() {
        let result = live_progress(
            "reading the gateway state",
            &format!(
                "the gateway process and its record at {}",
                config.pid_file_path.display()
            ),
            |_| {
                effigy_gateway::operator::status(config)
                    .map_err(|error| RunnerError::task_invocation(error.to_string()))
            },
        );
        let result = match result {
            Ok(result) => result,
            Err(error) if output_json => {
                return Err(gateway_status_refusal(
                    config,
                    "gateway_status_unverified",
                    &error.to_string(),
                    unverified_gateway_recovery(),
                ))
            }
            Err(error) => return Err(RunnerError::task_invocation(error.to_string())),
        };
        return Ok(if output_json {
            serde_json::to_string(&result)
                .map_err(|e| RunnerError::task_invocation(e.to_string()))?
        } else {
            render_gateway_status_text(&result)
        });
    }
    let probed = live_progress(
        "checking the gateway process and its identity record",
        &format!(
            "the gateway identity record at {}",
            config.pid_file_path.display()
        ),
        |_| Ok(verified_gateway_status(config)),
    )?;
    let status = resolve_status_for_status_command(config, probed, output_json)?;
    let route_table = RouteTable::load(&config.route_table_path)
        .map_err(|error| RunnerError::task_invocation(error.to_string()))?;
    let mut tls = gateway_tls_summary(config, route_certificate_summary(config, &route_table));
    if let Some(https_addr) = status.as_ref().and_then(|value| value.https_addr) {
        tls.https_addr = Some(https_addr);
    }
    let routes = gateway_route_dashboard(config, &route_table, &tls);
    let conflicts = gateway_tcp_bind_conflicts(&route_table);
    let unbound_aliases = gateway_tcp_alias_unbound_routes(&route_table);

    if output_json {
        return Ok(json!({
            "schema": "effigy.gateway.status.v1",
            "schema_version": 1,
            "ok": true,
            "running": status.is_some(),
            "pid": status.as_ref().map(|value| value.pid),
            "binary_version": status.as_ref().and_then(|value| value.binary_version.clone()),
            "current_binary_version": effigy_core::build_info::active_version(),
            "dns_addr": status.as_ref().map(|value| value.dns_addr.to_string()).unwrap_or_else(|| config.dns.bind_addr.to_string()),
            "proxy_addr": status.as_ref().map(|value| value.proxy_addr.to_string()).unwrap_or_else(|| config.proxy.bind_addr.to_string()),
            "https_addr": status
                .as_ref()
                .and_then(|value| value.https_addr)
                .or(tls.https_addr)
                .map(|value| value.to_string()),
            "client_ca_file": config
                .tls
                .as_ref()
                .and_then(TlsConfig::private_ca_cert_path)
                .map(|path| path.display().to_string()),
            "private": config.is_private(),
            "gateway_dir": config_dir_display(config),
            "tls": render_tls_json(&tls),
            "route_count": routes.len(),
            "tcp_bind_conflict_count": conflicts.len(),
            "tcp_bind_conflicts": render_gateway_tcp_conflicts_json(&conflicts),
            "tcp_alias_unbound_count": unbound_aliases.len(),
            "tcp_alias_unbound": render_gateway_tcp_alias_unbound_json(&unbound_aliases),
            "routes": render_routes_json(&routes),
        })
        .to_string());
    }

    let mut lines = vec![
        format!(
            "[gateway] {}",
            if status.is_some() {
                "running"
            } else {
                "stopped"
            }
        ),
        format!("state: {}", config_dir_display(config)),
        format!(
            "dns: {}",
            status
                .as_ref()
                .map(|value| value.dns_addr.to_string())
                .unwrap_or_else(|| config.dns.bind_addr.to_string())
        ),
        format!(
            "proxy: {}",
            status
                .as_ref()
                .map(|value| value.proxy_addr.to_string())
                .unwrap_or_else(|| config.proxy.bind_addr.to_string())
        ),
        format!(
            "https: {}",
            status
                .as_ref()
                .and_then(|value| value.https_addr)
                .or(tls.https_addr)
                .map(|value| value.to_string())
                .unwrap_or_else(|| "disabled".to_owned())
        ),
        format!("tls: {}", render_tls_status_line(&tls)),
        format!("route_count: {}", routes.len()),
    ];
    if let Some(ref running) = status {
        lines.push(format!("pid: {}", running.pid));
        if let Some(version) = running.binary_version.as_deref() {
            lines.push(format!("binary_version: {version}"));
        }
        lines.push(format!("live_routes: {}", running.route_count));
        // A running gateway keeps serving the build that started it: name the
        // mismatch and the one command that reloads it.
        if let Some(warning) = gateway_build_mismatch_warning(running.binary_version.as_deref()) {
            lines.push(warning);
        }
    }
    if !conflicts.is_empty() {
        lines.push(format!(
            "[warn] found {} duplicate TCP bind tuple(s)",
            conflicts.len()
        ));
        lines.extend(conflicts.iter().flat_map(render_gateway_tcp_conflict_lines));
    }
    if !unbound_aliases.is_empty() {
        lines.push(format!(
            "[warn] found {} TCP alias route(s) with no working mapped-port fallback",
            unbound_aliases.len()
        ));
        lines.extend(render_gateway_tcp_alias_unbound_lines(&unbound_aliases));
    }
    lines.extend(routes.iter().map(render_route_line));

    Ok(lines.join("\n"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::runner) struct GatewayTcpBindConflict {
    pub bind_ip: std::net::Ipv4Addr,
    pub bind_port: u16,
    pub routes: Vec<GatewayTcpConflictRoute>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::runner) struct GatewayTcpConflictRoute {
    pub domain: String,
    pub project: String,
    pub target: Option<String>,
}

/// A TCP alias route the gateway manager can never serve.
///
/// A missing or unparsable `tcp_target` means no listener ever starts for
/// the bind tuple: the manager skips such routes while it only logs
/// `TCP alias listener failed` / `ignoring conflicting TCP alias route`.
/// The alias then cannot reach its mapped localhost port even though that
/// port is ready — the hang signature from the loopback-divergence incident.
/// `gateway status` and `doctor` surface these because daemon logs are where
/// an operator never looks during a hang.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::runner) struct GatewayTcpAliasUnbound {
    pub domain: String,
    pub project: String,
    pub bind_ip: std::net::Ipv4Addr,
    pub bind_port: u16,
    pub tcp_target: Option<String>,
    pub reason: String,
}

/// Collect every TCP alias route with no working mapped-port fallback.
///
/// Pure route-table analysis: routes without `dns_ip` + `tcp_port` are not
/// TCP aliases, and aliases whose `tcp_target` parses as a socket address
/// get a listener from the manager. Everything else is reported with the
/// alias domain and its (missing or broken) fallback.
pub(in crate::runner) fn gateway_tcp_alias_unbound_routes(
    route_table: &RouteTable,
) -> Vec<GatewayTcpAliasUnbound> {
    let mut unbound = Vec::new();
    for route in route_table.all_routes() {
        let (Some(bind_ip), Some(bind_port)) = (route.dns_ip, route.tcp_port) else {
            continue;
        };
        let reason = match route.tcp_target.as_deref().map(str::trim) {
            None | Some("") => Some("missing mapped-port fallback".to_owned()),
            Some(raw) if raw.parse::<SocketAddr>().is_err() => Some(format!(
                "invalid mapped-port fallback `{raw}`; expected `<127.0.0.1>:<port>`"
            )),
            Some(_) => None,
        };
        if let Some(reason) = reason {
            unbound.push(GatewayTcpAliasUnbound {
                domain: route.domain.clone(),
                project: route.project.clone(),
                bind_ip,
                bind_port,
                tcp_target: route.tcp_target.clone(),
                reason,
            });
        }
    }
    unbound.sort_by(|left, right| left.domain.cmp(&right.domain));
    unbound
}

pub(in crate::runner) fn render_gateway_tcp_alias_unbound_lines(
    unbound: &[GatewayTcpAliasUnbound],
) -> Vec<String> {
    unbound
        .iter()
        .map(|route| {
            format!(
                "[warn] TCP alias `{}` ({}:{}) has no working listener ({}); mapped-port fallback is {}; the alias cannot reach healthy mapped ports",
                route.domain,
                route.bind_ip,
                route.bind_port,
                route.reason,
                route.tcp_target.as_deref().unwrap_or("<missing>"),
            )
        })
        .collect()
}

pub(in crate::runner) fn render_gateway_tcp_alias_unbound_json(
    unbound: &[GatewayTcpAliasUnbound],
) -> Vec<serde_json::Value> {
    unbound
        .iter()
        .map(|route| {
            json!({
                "domain": route.domain,
                "project": route.project,
                "bind_ip": route.bind_ip.to_string(),
                "bind_port": route.bind_port,
                "tcp_target": route.tcp_target,
                "reason": route.reason,
            })
        })
        .collect()
}

pub(in crate::runner) fn gateway_tcp_bind_conflicts(
    route_table: &RouteTable,
) -> Vec<GatewayTcpBindConflict> {
    use std::collections::{BTreeMap, BTreeSet};

    let mut grouped =
        BTreeMap::<(std::net::Ipv4Addr, u16), Vec<&effigy_gateway::routes::Route>>::new();
    for route in route_table.all_routes() {
        let (Some(bind_ip), Some(bind_port)) = (route.dns_ip, route.tcp_port) else {
            continue;
        };
        grouped.entry((bind_ip, bind_port)).or_default().push(route);
    }

    let mut conflicts = Vec::new();
    for ((bind_ip, bind_port), routes) in grouped {
        let distinct_targets = routes
            .iter()
            .map(|route| route.tcp_target.as_deref().unwrap_or(""))
            .collect::<BTreeSet<_>>();
        if distinct_targets.len() <= 1 {
            continue;
        }
        conflicts.push(GatewayTcpBindConflict {
            bind_ip,
            bind_port,
            routes: routes
                .into_iter()
                .map(|route| GatewayTcpConflictRoute {
                    domain: route.domain.clone(),
                    project: route.project.clone(),
                    target: route.tcp_target.clone(),
                })
                .collect(),
        });
    }
    conflicts
}

pub(in crate::runner) fn render_gateway_tcp_conflicts_json(
    conflicts: &[GatewayTcpBindConflict],
) -> Vec<serde_json::Value> {
    conflicts
        .iter()
        .map(|conflict| {
            json!({
                "bind_ip": conflict.bind_ip.to_string(),
                "bind_port": conflict.bind_port,
                "routes": conflict.routes.iter().map(|route| json!({
                    "domain": route.domain,
                    "project": route.project,
                    "tcp_target": route.target,
                })).collect::<Vec<_>>(),
            })
        })
        .collect()
}

pub(in crate::runner) fn render_gateway_tcp_conflict_lines(
    conflict: &GatewayTcpBindConflict,
) -> Vec<String> {
    let mut lines = vec![format!(
        "[warn] duplicate TCP bind {}:{}",
        conflict.bind_ip, conflict.bind_port
    )];
    lines.extend(conflict.routes.iter().map(|route| {
        format!(
            "  - {} -> {}",
            route.domain,
            route.target.as_deref().unwrap_or("<missing>"),
        )
    }));
    lines
}

fn emit_gateway_startup_notice(state: ManagedStartState) {
    if !std::io::stderr().is_terminal() || is_ci_environment() {
        return;
    }
    eprintln!(
        "{} {}",
        style_text(
            resolve_color_enabled(OutputMode::from_env(), std::io::stderr().is_terminal()),
            Theme::default().warning,
            "[gateway]"
        ),
        managed_startup_notice(state)
    );
}

fn run_gateway_setup_tls_with_config(
    config: &GatewayConfig,
    output_json: bool,
) -> Result<String, RunnerError> {
    if !config.is_private() {
        return run_gateway_setup(&[], false, output_json);
    }
    let tls_config = gateway_tls_config(config)?;

    let mkcert_available = if config.is_private() {
        TlsConfig::private_mkcert_available()
    } else {
        TlsConfig::mkcert_available()
    };
    if !mkcert_available {
        return Err(RunnerError::task_invocation(if config.is_private() {
            "private TLS setup requires an executable from absolute `EFFIGY_GATEWAY_MKCERT_BIN` or a trusted install prefix"
        } else {
            "`effigy gateway setup-tls` requires `mkcert` on PATH; install mkcert first, then rerun this command"
        }));
    }

    let already_installed = if config.is_private() {
        prepare_gateway_state_for_elevated_run(config)?;
        let had_ca = tls_config
            .private_ca_cert_path()
            .is_some_and(|path| path.is_file());
        tls_config
            .generate_cert("localhost")
            .map_err(|error| RunnerError::task_invocation(error.to_string()))?;
        let ca_path = tls_config.private_ca_cert_path().ok_or_else(|| {
            RunnerError::task_invocation("private TLS setup is missing its fixture CA path")
        })?;
        if !ca_path.is_file() {
            return Err(RunnerError::task_invocation(format!(
                "private TLS CA was not created at {}",
                ca_path.display()
            )));
        }
        had_ca
    } else {
        ensure_gateway_tls_ca_ready(&tls_config, output_json)?
    };
    let ca_installed = !config.is_private() && TlsConfig::ca_installed();
    let private_ca_path = tls_config.private_ca_cert_path();

    if output_json {
        return Ok(json!({
            "schema": "effigy.gateway.command.v1",
            "schema_version": 1,
            "ok": true,
            "action": "setup-tls",
            "result": if already_installed {
                "already_configured"
            } else if config.is_private() {
                "private_ca_created"
            } else {
                "installed"
            },
            "ca_installed": ca_installed,
            "client_ca_file": private_ca_path.as_ref().map(|path| path.display().to_string()),
            "client_trust": if config.is_private() { "explicit_fixture_ca" } else { "system" },
            "private": config.is_private(),
            "mkcert_available": true,
            "certs_dir": tls_config.certs_dir.display().to_string(),
        })
        .to_string());
    }

    Ok(format!(
        "[ok] TLS {}{}\ncerts: {}",
        if already_installed {
            "already configured"
        } else if config.is_private() {
            "private CA created"
        } else {
            "configured"
        },
        private_ca_path
            .as_ref()
            .map(|path| format!("\nclient CA: {} (not installed)", path.display()))
            .unwrap_or_default(),
        tls_config.certs_dir.display()
    ))
}

fn ensure_gateway_tls_ca_ready(
    tls_config: &TlsConfig,
    output_json: bool,
) -> Result<bool, RunnerError> {
    std::fs::create_dir_all(&tls_config.certs_dir).map_err(RunnerError::Cwd)?;
    if let Some(ca_path) = tls_config.private_ca_cert_path() {
        return Ok(ca_path.is_file());
    }
    let already_installed = TlsConfig::ca_installed();
    if !already_installed {
        return Err(RunnerError::task_invocation(
            "gateway TLS trust is missing; run `effigy gateway setup`",
        ));
    }
    let _ = output_json;
    Ok(already_installed)
}

pub(in crate::runner) fn gateway_config() -> Result<GatewayConfig, RunnerError> {
    gateway_config_with_private(None)
}

fn gateway_config_with_private(
    explicit: Option<&GatewayPrivateArgs>,
) -> Result<GatewayConfig, RunnerError> {
    let environment_root = std::env::var_os(GATEWAY_PRIVATE_STATE_ROOT_ENV).map(PathBuf::from);
    let explicit_root = explicit.map(|private| private.state_root.clone());
    if environment_root
        .as_ref()
        .zip(explicit_root.as_ref())
        .is_some_and(|(environment, requested)| environment != requested)
    {
        return Err(RunnerError::task_invocation(format!(
            "`{GATEWAY_PRIVATE_STATE_ROOT_ENV}` and `--private-state-root` select different paths"
        )));
    }
    let private_root = explicit_root.or(environment_root);
    if private_root.is_none()
        && [
            "EFFIGY_GATEWAY_DNS_ADDR",
            "EFFIGY_GATEWAY_PROXY_ADDR",
            "EFFIGY_GATEWAY_HTTPS_ADDR",
        ]
        .iter()
        .any(|key| std::env::var_os(key).is_some())
    {
        return Err(RunnerError::task_invocation(format!(
            "gateway address overrides require `{GATEWAY_PRIVATE_STATE_ROOT_ENV}`"
        )));
    }
    let mut config = match private_root {
        Some(root) => GatewayConfig::private(root),
        None => GatewayConfig::standard(gateway_dir()?),
    };
    if let Some(addr) = gateway_addr_from_env("EFFIGY_GATEWAY_DNS_ADDR")? {
        config.dns.bind_addr = addr;
    }
    if let Some(addr) = gateway_addr_from_env("EFFIGY_GATEWAY_PROXY_ADDR")? {
        config.proxy.bind_addr = addr;
    }
    if let Some(addr) = gateway_addr_from_env("EFFIGY_GATEWAY_HTTPS_ADDR")? {
        config.proxy.tls_bind_addr = Some(addr);
    }
    if let Some(private) = explicit {
        if let Some(addr) = private.dns_addr {
            config.dns.bind_addr = addr;
        }
        if let Some(addr) = private.proxy_addr {
            config.proxy.bind_addr = addr;
        }
        if let Some(addr) = private.https_addr {
            config.proxy.tls_bind_addr = Some(addr);
        }
    }
    config
        .validate_private_mode()
        .map_err(|error| RunnerError::task_invocation(error.to_string()))?;
    Ok(config)
}

pub(in crate::runner) fn gateway_dir() -> Result<PathBuf, RunnerError> {
    if let Some(root) = std::env::var_os(GATEWAY_PRIVATE_STATE_ROOT_ENV) {
        let root = PathBuf::from(root);
        effigy_gateway::private_state::validate_root(&root)
            .map_err(|error| RunnerError::task_invocation(error.to_string()))?;
        return Ok(root);
    }
    standard_gateway_dir()
}

/// The shared operator gateway directory, ignoring any private root.
pub(in crate::runner) fn standard_gateway_dir() -> Result<PathBuf, RunnerError> {
    #[cfg(test)]
    {
        let home = TEST_GATEWAY_HOME
            .with(|home| home.borrow().clone())
            .unwrap_or_else(|| DEFAULT_TEST_GATEWAY_HOME.with(|home| home.path().to_owned()));
        Ok(home.join(GATEWAY_DIR_NAME))
    }

    #[cfg(not(test))]
    {
        let home = std::env::var_os("HOME").ok_or_else(|| {
            RunnerError::task_invocation(
                "`HOME` is not set; cannot resolve gateway state directory",
            )
        })?;
        Ok(PathBuf::from(home).join(GATEWAY_DIR_NAME))
    }
}

fn render_gateway_up_result(
    config: &GatewayConfig,
    state: GatewayUpState,
    tls: &GatewayTlsSummary,
    warnings: &[String],
    output_json: bool,
) -> Result<String, RunnerError> {
    let (action, status) = match state {
        GatewayUpState::Started(status) => ("started", status),
        GatewayUpState::AlreadyRunning(status) => ("already_running", status),
    };
    let mut tls_status = tls.clone();
    if let Some(https_addr) = status.https_addr {
        tls_status.https_addr = Some(https_addr);
    }

    if output_json {
        return Ok(json!({
            "schema": "effigy.gateway.command.v1",
            "schema_version": 1,
            "ok": true,
            "action": "up",
            "result": action,
            "running": true,
            "pid": status.pid,
            "binary_version": status.binary_version,
            "dns_addr": status.dns_addr.to_string(),
            "proxy_addr": status.proxy_addr.to_string(),
            "https_addr": tls_status.https_addr.map(|value| value.to_string()),
            "client_ca_file": config
                .tls
                .as_ref()
                .and_then(TlsConfig::private_ca_cert_path)
                .map(|path| path.display().to_string()),
            "private": config.is_private(),
            "gateway_dir": config_dir_display(config),
            "route_count": status.route_count,
            "tls": render_tls_json(&tls_status),
            "warnings": warnings,
        })
        .to_string());
    }

    Ok(format!(
        "{}[ok] gateway {}\npid: {}{}\ndns: {}\nproxy: {}\nhttps: {}\ntls: {}\nroutes: {}\nstate: {}",
        render_warning_lines(warnings),
        if action == "started" {
            "started"
        } else {
            "already running"
        },
        status.pid,
        status
            .binary_version
            .as_deref()
            .map(|version| format!("\nbinary_version: {version}"))
            .unwrap_or_default(),
        status.dns_addr,
        status.proxy_addr,
        tls_status
            .https_addr
            .map(|value| value.to_string())
            .unwrap_or_else(|| "disabled".to_owned()),
        render_tls_status_line(&tls_status),
        status.route_count,
        config_dir_display(config),
    ))
}

fn gateway_status_matches_current_binary(status: &GatewayStatus) -> bool {
    status.binary_version.as_deref() == Some(effigy_core::build_info::active_version().as_str())
}

fn render_warning_lines(warnings: &[String]) -> String {
    if warnings.is_empty() {
        String::new()
    } else {
        format!(
            "{}\n",
            warnings
                .iter()
                .map(|warning| format!("[warn] {warning}"))
                .collect::<Vec<_>>()
                .join("\n")
        )
    }
}

fn gateway_addr_from_env(key: &str) -> Result<Option<SocketAddr>, RunnerError> {
    let Some(value) = std::env::var_os(key) else {
        return Ok(None);
    };
    let value = value.to_string_lossy().into_owned();
    value.parse::<SocketAddr>().map(Some).map_err(|error| {
        RunnerError::task_invocation(format!(
            "failed to parse {key}={value:?} as socket address: {error}"
        ))
    })
}

#[derive(Debug, Clone)]
struct GatewayRouteDashboardEntry {
    domain: String,
    target: Option<String>,
    dns_ip: Option<std::net::Ipv4Addr>,
    tcp_port: Option<u16>,
    tcp_target: Option<String>,
    source: String,
    project: String,
    tls: bool,
    cert_ready: bool,
    registered: time::OffsetDateTime,
}

fn render_route_line(route: &GatewayRouteDashboardEntry) -> String {
    let rendered_target = route.target.clone().unwrap_or_else(|| {
        if let (Some(ip), Some(port), Some(upstream)) =
            (route.dns_ip, route.tcp_port, &route.tcp_target)
        {
            format!("tcp {ip}:{port} -> {upstream}")
        } else {
            format!(
                "dns {}",
                route.dns_ip.unwrap_or(std::net::Ipv4Addr::LOCALHOST)
            )
        }
    });
    format!(
        "- {} -> {} [source={}, project={}, tls={}]",
        route.domain,
        rendered_target,
        route.source,
        route.project,
        if !route.tls {
            "off".to_owned()
        } else if route.cert_ready {
            "ready".to_owned()
        } else {
            "missing-cert".to_owned()
        }
    )
}

fn render_routes_json(routes: &[GatewayRouteDashboardEntry]) -> Vec<serde_json::Value> {
    routes
        .iter()
        .map(|route| {
            json!({
                "domain": route.domain,
                "target": route.target,
                "dns_ip": route.dns_ip.map(|value| value.to_string()),
                "tcp_port": route.tcp_port,
                "tcp_target": route.tcp_target,
                "source": route.source,
                "project": route.project,
                "tls": route.tls,
                "cert_ready": route.cert_ready,
                "registered": effigy_gateway::routes::format_rfc3339(route.registered),
            })
        })
        .collect()
}

fn gateway_route_dashboard(
    config: &GatewayConfig,
    route_table: &RouteTable,
    tls: &GatewayTlsSummary,
) -> Vec<GatewayRouteDashboardEntry> {
    let tls_config = config.tls.as_ref();
    route_table
        .all_routes()
        .into_iter()
        .map(|route| {
            let cert_ready = route.tls
                && tls_config.is_some_and(|value| value.load_cert(&route.domain).is_ok())
                && tls.mkcert_available;
            GatewayRouteDashboardEntry {
                domain: route.domain.clone(),
                target: route.target.clone(),
                dns_ip: route.dns_ip,
                tcp_port: route.tcp_port,
                tcp_target: route.tcp_target.clone(),
                source: format!("{:?}", route.source).to_lowercase(),
                project: route.project.clone(),
                tls: route.tls,
                cert_ready,
                registered: route.registered,
            }
        })
        .collect()
}

fn config_dir_display(config: &GatewayConfig) -> String {
    config
        .pid_file_path
        .parent()
        .unwrap_or(config.pid_file_path.as_path())
        .display()
        .to_string()
}

pub(in crate::runner) fn ensure_gateway_tls_cert(domain: &str) -> Result<(), RunnerError> {
    let config = gateway_config()?;
    let tls_config = gateway_tls_config(&config)?;
    let mkcert_available = if config.is_private() {
        TlsConfig::private_mkcert_available()
    } else {
        TlsConfig::mkcert_available()
    };
    if !mkcert_available {
        return Err(RunnerError::task_invocation(format!(
            "container route `{domain}` requires TLS but `mkcert` is not installed; install mkcert and run `effigy gateway setup-tls` first"
        )));
    }
    let _transition_lock = if config.is_private() {
        // OpenSSL's CA serial file is shared by domains in one private root.
        // Serialize independent managed profile startups so concurrent
        // certificate generation cannot consume the same serial or observe a
        // half-written CA update.
        Some(
            effigy_gateway::transition_lock::GatewayTransitionLock::acquire(&config.pid_file_path)
                .map_err(|error| RunnerError::task_invocation(error.to_string()))?,
        )
    } else {
        None
    };
    if config.is_private() {
        prepare_gateway_state_for_elevated_run(&config)?;
    }
    ensure_gateway_tls_ca_ready(&tls_config, false)?;
    tls_config
        .generate_cert(domain)
        .map(|_| ())
        .map_err(|error| RunnerError::task_invocation(error.to_string()))
}

/// The active gateway's HTTPS port, when its TLS listener is configured.
/// Host processes read it through `${gateway.https_port}` (effigy#321).
pub(in crate::runner) fn gateway_https_port() -> Option<u16> {
    gateway_config()
        .ok()?
        .proxy
        .tls_bind_addr
        .map(|address| address.port())
}

/// The CA that signs the active gateway's certificates, for host-side clients
/// (effigy#321). A private gateway keeps its own CA in its state root; the
/// shared operator gateway uses mkcert's root CA.
pub(in crate::runner) fn gateway_ca_file() -> Option<PathBuf> {
    let config = gateway_config().ok()?;
    let tls = config.tls.clone()?;
    if let Some(path) = tls.private_ca_cert_path() {
        return path.is_file().then_some(path);
    }
    effigy_gateway::tls::mkcert_root_ca_pem()
}

/// The verified loopback listener a managed `health_wait` probe connects to
/// when the run selects a private gateway (`GATEWAY_PRIVATE_STATE_ROOT_ENV`).
/// Without that selection the probe keeps ordinary name resolution, so the
/// shared gateway's readiness is unchanged. With it, a missing or unverified
/// listener is an error: the probe never falls back to the operator gateway.
pub(in crate::runner) fn private_route_probe_listener(
    https: bool,
) -> Result<Option<SocketAddr>, String> {
    if std::env::var_os(GATEWAY_PRIVATE_STATE_ROOT_ENV).is_none() {
        return Ok(None);
    }
    let scheme = if https { "HTTPS" } else { "HTTP" };
    let config = gateway_config().map_err(|error| {
        format!(
            "the private gateway selected by `{GATEWAY_PRIVATE_STATE_ROOT_ENV}` is unusable ({error}); the probe cannot reach its {scheme} listener"
        )
    })?;
    let verified = verified_gateway_status(&config).map_err(|error| {
        format!(
            "the private gateway selected by `{GATEWAY_PRIVATE_STATE_ROOT_ENV}` has no verified state ({error}); start it with `effigy gateway up` and rerun"
        )
    })?;
    let listener = if https {
        verified.status.https_addr
    } else {
        Some(verified.status.proxy_addr)
    };
    listener.map(Some).ok_or_else(|| {
        format!(
            "the private gateway selected by `{GATEWAY_PRIVATE_STATE_ROOT_ENV}` published no {scheme} listener; restart it with `effigy gateway restart`"
        )
    })
}

fn gateway_tls_config(config: &GatewayConfig) -> Result<TlsConfig, RunnerError> {
    config.tls.clone().ok_or_else(|| {
        RunnerError::task_invocation("gateway TLS is not configured for this installation")
    })
}

#[derive(Debug, Clone)]
struct GatewayTlsSummary {
    https_addr: Option<SocketAddr>,
    route_count: usize,
    cert_ready_count: usize,
    missing_domains: Vec<String>,
    mkcert_available: bool,
    ca_installed: bool,
}

/// What reading the existing table found: the TLS listener and, per route, its
/// certificate. These are the only facts the live route-read step gathers, so it
/// never runs a status-only probe while its label says it is reading routes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct RouteCertificateSummary {
    https_addr: Option<SocketAddr>,
    route_count: usize,
    cert_ready_count: usize,
    missing_domains: Vec<String>,
}

/// The status render's TLS summary: the route facts just read, plus the
/// operator's mkcert and certificate-authority state. Those two are separate
/// unbounded probes (mkcert is a subprocess, the trust store may prompt), so
/// only a status render asks for them, never a route read.
fn gateway_tls_summary(
    config: &GatewayConfig,
    routes: RouteCertificateSummary,
) -> GatewayTlsSummary {
    GatewayTlsSummary {
        https_addr: routes.https_addr,
        route_count: routes.route_count,
        cert_ready_count: routes.cert_ready_count,
        missing_domains: routes.missing_domains,
        mkcert_available: if config.is_private() {
            TlsConfig::private_mkcert_available()
        } else {
            TlsConfig::mkcert_available()
        },
        ca_installed: !config.is_private() && TlsConfig::ca_installed(),
    }
}

/// Route facts from an already-loaded table, for the status and already-running
/// renders: nothing is shown live there, so no progress frames are produced.
fn route_certificate_summary(
    config: &GatewayConfig,
    route_table: &RouteTable,
) -> RouteCertificateSummary {
    summarize_published_routes(
        config,
        route_table,
        &ProgressSource::waiting_for("the route table"),
    )
}

fn render_tls_status_line(tls: &GatewayTlsSummary) -> String {
    if tls.https_addr.is_none() {
        return "disabled".to_owned();
    }
    if tls.route_count == 0 {
        return "configured; no TLS routes registered".to_owned();
    }
    if !tls.missing_domains.is_empty() {
        if !tls.mkcert_available {
            return format!(
                "setup needed; mkcert missing and {} route cert(s) are missing",
                tls.missing_domains.len()
            );
        }
        return format!(
            "setup needed; missing certs for {}",
            tls.missing_domains.join(", ")
        );
    }
    if !tls.ca_installed {
        return format!(
            "certs present for {} route(s), but mkcert CA is not installed",
            tls.route_count
        );
    }
    format!("ready for {} TLS route(s)", tls.route_count)
}

fn render_tls_json(tls: &GatewayTlsSummary) -> serde_json::Value {
    json!({
        "configured": tls.https_addr.is_some(),
        "https_addr": tls.https_addr.map(|value| value.to_string()),
        "route_count": tls.route_count,
        "cert_ready_count": tls.cert_ready_count,
        "missing_domains": tls.missing_domains,
        "mkcert_available": tls.mkcert_available,
        "ca_installed": tls.ca_installed,
        "ready": tls.https_addr.is_some() && tls.missing_domains.is_empty() && (tls.route_count == 0 || tls.ca_installed),
    })
}

enum GatewayUpState {
    Started(GatewayStatus),
    AlreadyRunning(GatewayStatus),
}

#[cfg(test)]
mod tests;

/// Elevated setup argv. The elevated child must authenticate the operator who
/// owns the gateway directory (identity.rs `authenticated_elevated_operator`):
/// the escalation marker, the operator UID claim, and HOME equal to that
/// operator's passwd home. `sudo` strips the environment and `-H` would
/// replace HOME, so all three are passed through `env`, as the elevated
/// identity reader does.
fn setup_elevation_argv(
    executable: &std::path::Path,
    operator_uid: u32,
    operator_home: &std::path::Path,
    remove: bool,
    suffixes: &[String],
) -> Vec<OsString> {
    let mut home_assignment = OsString::from("HOME=");
    home_assignment.push(operator_home.as_os_str());
    let mut argv: Vec<OsString> = vec![
        "/usr/bin/sudo".into(),
        "--".into(),
        "/usr/bin/env".into(),
        home_assignment,
        format!("{GATEWAY_ESCALATED_ENV}=1").into(),
        format!("EFFIGY_GATEWAY_OPERATOR_UID={operator_uid}").into(),
        executable.into(),
        "gateway".into(),
        "setup".into(),
    ];
    if remove {
        argv.push("--remove".into());
    }
    for suffix in suffixes {
        argv.extend(["--suffix".into(), suffix.into()]);
    }
    argv
}

/// Custody spawns only absolute programs, so resolve mkcert the same way the
/// TLS layer does (explicit override or a trusted install prefix) rather than
/// passing a bare name (#392).
fn mkcert_install_argv() -> std::io::Result<Vec<OsString>> {
    let mkcert = effigy_gateway::tls::resolved_mkcert_program().ok_or_else(|| {
        std::io::Error::other(
            "mkcert was found on PATH but not in a trusted install prefix; set EFFIGY_GATEWAY_MKCERT_BIN to its absolute path, then run `effigy gateway setup`",
        )
    })?;
    Ok(vec![mkcert.into(), "-install".into()])
}

/// Prove the freshly installed capability on the exact endpoints the daemon
/// serves, from a fresh exec of the installed binary. The setup process began
/// before the capability existed, so only a new exec can observe it.
#[cfg(target_os = "linux")]
fn low_port_addresses(config: &GatewayConfig) -> Vec<String> {
    [
        Some(config.dns.bind_addr),
        Some(config.proxy.bind_addr),
        config.proxy.tls_bind_addr,
    ]
    .into_iter()
    .flatten()
    // A port at or above 1024 is not what the capability is for.
    .filter(|address| address.port() < 1024)
    .map(|address| address.to_string())
    .collect()
}

#[cfg(target_os = "linux")]
fn probe_low_ports(
    run: &mut effigy_kernel::run::Run<'_>,
    cx: &effigy_kernel::ctx::EffectContext,
    config: &GatewayConfig,
    progress: &ProgressSource,
) -> std::io::Result<()> {
    let addresses = low_port_addresses(config);
    probe_bind_addresses(&addresses, progress, |address| {
        let argv: Vec<OsString> = vec![
            effigy_gateway::setup::resolve_current_exe()?.into_os_string(),
            effigy_gateway::linux_operator::BIND_PROBE_ENTRY.into(),
            OsString::from(address),
        ];
        // A refused bind exits non-zero; read the child's report rather than
        // letting the adapter error stand in for it.
        let (code, output) = effigy_gateway::setup::command_outcome(run, cx, argv, false)?;
        Ok(BindProbeChildResult { code, output })
    })
}

/// Show one operator start phase: the supervisor admitting the run, then the
/// daemon's own self-test with the status and blocker it reports, or the
/// reason its status could not be read on this pass.
fn observe_start(progress: &ProgressSource, listener: &str, phase: StartPhase) {
    let frame = match phase {
        StartPhase::Admitting => ProgressFrame::new("admitting the gateway run")
            .waiting_for("the supervisor to start the gateway daemon")
            .label("Starting gateway"),
        phase => {
            let event = match phase {
                StartPhase::SelfTest {
                    status,
                    reason: Some(reason),
                } => format!("gateway status is {status}: {reason}"),
                StartPhase::SelfTest {
                    status,
                    reason: None,
                } => format!("gateway status is {status}"),
                StartPhase::Unobserved { reason } => {
                    format!("cannot read the gateway status: {reason}")
                }
                StartPhase::Admitting => unreachable!(),
            };
            ProgressFrame::new(format!("checking the gateway self-test on {listener}"))
                .event(Some(event))
                .waiting_for(format!("the gateway to answer on {listener}"))
                .label(format!("Checking gateway on {listener}"))
        }
    };
    progress.update(|_| frame);
}

/// Show one operator stop phase: the stop request, then the daemon winding
/// down with the status and blocker it reports.
fn observe_stop(progress: &ProgressSource, phase: StopPhase) {
    match phase {
        StopPhase::Requested => {
            progress.update(|_| {
                ProgressFrame::new("requesting the gateway stop")
                    .waiting_for("the supervisor to record the stop")
            });
        }
        StopPhase::Settling { status, reason } => {
            let event = match reason {
                Some(reason) => format!("gateway status is {status}: {reason}"),
                None => format!("gateway status is {status}"),
            };
            progress.update(|_| {
                ProgressFrame::new("waiting for the gateway to stop")
                    .event(Some(event))
                    .waiting_for("the gateway process to exit")
            });
        }
    }
}

/// Read the existing route table one route at a time. Each route becomes the
/// current object with its position before its certificate is looked up, and
/// what that lookup found is the event that follows. Returns the route and
/// certificate facts the render summaries build on.
fn summarize_published_routes(
    config: &GatewayConfig,
    route_table: &RouteTable,
    progress: &ProgressSource,
) -> RouteCertificateSummary {
    summarize_routes(config, route_table, progress, |tls, domain| {
        tls.load_cert(domain).is_ok()
    })
}

/// Read each route in the existing table. `certificate` answers whether a TLS
/// route's certificate is present; production passes `TlsConfig::load_cert`.
/// Only file reads happen here: mkcert and the trust store are asked by
/// [`gateway_tls_summary`], which no live route-read step calls.
fn summarize_routes(
    config: &GatewayConfig,
    route_table: &RouteTable,
    progress: &ProgressSource,
    mut certificate: impl FnMut(&TlsConfig, &str) -> bool,
) -> RouteCertificateSummary {
    let mut summary = RouteCertificateSummary {
        https_addr: config.proxy.tls_bind_addr,
        ..RouteCertificateSummary::default()
    };
    let routes = route_table.all_routes();
    let total = routes.len() as u64;
    for (index, route) in routes.iter().enumerate() {
        let action = format!("reading route {}", route.domain);
        let position = ((index + 1) as u64, total);
        // This route is the current object before its certificate lookup: a
        // slow lookup must never leave the preceding route on screen. The
        // previous route's outcome stays the last event until this one's
        // arrives.
        progress.update(|previous| {
            ProgressFrame::new(action.as_str())
                .count(Some(position))
                .observations_from(previous)
        });
        let outcome = match config.tls.as_ref() {
            None => format!(
                "{} is listed; no certificate store is configured",
                route.domain
            ),
            Some(_) if !route.tls => {
                format!("{} is an HTTP route; no certificate needed", route.domain)
            }
            Some(tls_config) => {
                summary.route_count += 1;
                if certificate(tls_config, &route.domain) {
                    summary.cert_ready_count += 1;
                    format!("{} has its certificate", route.domain)
                } else {
                    summary.missing_domains.push(route.domain.clone());
                    format!("{} has no certificate yet", route.domain)
                }
            }
        };
        progress.update(|_| {
            ProgressFrame::new(action.as_str())
                .count(Some(position))
                .event(Some(outcome))
        });
    }
    summary
}

/// Show the platform phase the adapter is in: the resolver, trust or broker
/// operation happening now, in place of the combined label the whole action
/// started with. The child it waits on stays named as the awaited object.
fn observe_platform_phase(progress: &ProgressSource, phase: &str) {
    progress.update(|_| ProgressFrame::new(phase));
}

/// Read the existing route table, one route at a time, naming each route with
/// its position and certificate state as it is read. Returns how many routes
/// the table held. This reads published state: an unreadable table returns the
/// read error and has no other effect.
fn read_existing_routes(
    config: &GatewayConfig,
    progress: &ProgressSource,
) -> std::io::Result<usize> {
    let path = config.route_table_path.display();
    progress.update(|_| {
        ProgressFrame::new("reading the existing route table")
            .waiting_for(format!("the route table at {path}"))
    });
    let route_table = RouteTable::load(&config.route_table_path)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    let count = route_table.len();
    summarize_published_routes(config, &route_table, progress);
    progress.update(|_| ProgressFrame::new(route_read_summary(count)));
    Ok(count)
}

/// Read the existing table as its own operator step. `gateway up` and `gateway
/// setup` read the published table; they never publish a route, so an
/// unreadable table ends this step with the exact read error and leaves the
/// command's own outcome as it was.
fn read_existing_routes_step(config: &GatewayConfig) {
    let progress = ProgressSource::new(
        ProgressFrame::new("reading the existing route table").waiting_for(format!(
            "the route table at {}",
            config.route_table_path.display()
        )),
    );
    let step = live_step(progress.clone());
    match read_existing_routes(config, &progress) {
        Ok(_) => step.succeed(&progress.summary()),
        Err(error) => step.fail(&format!(
            "cannot read the route table at {}: {error}",
            config.route_table_path.display()
        )),
    }
}

/// The bind-probe child's own result: the code it settled with and the bytes it
/// printed. `probe_entry` prints its report and then, on a refusal, writes its
/// reason and exits non-zero, so the report is only readable from the child's
/// output — an error built from that output would hide it.
#[cfg(any(target_os = "linux", test))]
#[derive(Debug, Clone)]
struct BindProbeChildResult {
    code: i32,
    output: Vec<u8>,
}

#[cfg(any(target_os = "linux", test))]
impl BindProbeChildResult {
    /// The report the child printed. The custody tail keeps both streams in
    /// arrival order, so the report is the line that parses as one.
    fn report(&self) -> std::io::Result<effigy_gateway::linux_operator::BindProbeReport> {
        let text = String::from_utf8_lossy(&self.output);
        let mut unreadable = None;
        for line in text
            .lines()
            .map(str::trim)
            .filter(|line| line.starts_with('{'))
        {
            match effigy_gateway::linux_operator::BindProbeReport::parse(line.as_bytes()) {
                Ok(report) => return Ok(report),
                Err(error) => unreadable = Some(error),
            }
        }
        Err(unreadable.unwrap_or_else(|| {
            std::io::Error::other(format!(
                "the low-port probe printed no report: {}",
                text.trim()
            ))
        }))
    }

    /// The refusal the setup adapter used to report, for a child that exited
    /// non-zero without a readable report of its own.
    fn adapter_failure(&self) -> std::io::Error {
        std::io::Error::other(format!(
            "gateway setup adapter failed (exit {}): {}",
            self.code,
            String::from_utf8_lossy(&self.output)
        ))
    }
}

/// Probe each low-port address with its own child, naming each outcome as its
/// probe returns, so setup shows the address being probed and what it found.
/// The first refusal stops the probe with the report's own reason, unchanged.
#[cfg(any(target_os = "linux", test))]
fn probe_bind_addresses(
    addresses: &[String],
    progress: &ProgressSource,
    mut probe: impl FnMut(&str) -> std::io::Result<BindProbeChildResult>,
) -> std::io::Result<()> {
    let total = addresses.len() as u64;
    for (index, address) in addresses.iter().enumerate() {
        let position = ((index + 1) as u64, total);
        progress.update(|previous| {
            ProgressFrame::new(format!("probing {address}"))
                .count(Some(position))
                .observations_from(previous)
        });
        let child = probe(address)?;
        // A refused bind exits non-zero after printing its report, so the
        // report is read before the exit code decides the outcome: the exact
        // address, its outcome and its count reach the operator either way.
        let report = match child.report() {
            Ok(report) => report,
            Err(unreadable) => {
                return Err(if child.code == 0 {
                    unreadable
                } else {
                    child.adapter_failure()
                });
            }
        };
        if let Some(outcome) = report.addresses.first() {
            progress.update(|_| {
                ProgressFrame::new(format!("probing {address}"))
                    .count(Some(position))
                    .event(Some(format!(
                        "{} {}",
                        outcome.address,
                        bind_outcome_label(&outcome.outcome)
                    )))
            });
        }
        if let Some(reason) = report.refusal() {
            return Err(std::io::Error::other(reason));
        }
        if child.code != 0 {
            return Err(child.adapter_failure());
        }
    }
    Ok(())
}

/// The words an operator reads for one bind outcome.
#[cfg(any(target_os = "linux", test))]
fn bind_outcome_label(outcome: &effigy_gateway::linux_operator::BindOutcome) -> String {
    use effigy_gateway::linux_operator::BindOutcome;
    match outcome {
        BindOutcome::Bound => "bound".to_owned(),
        BindOutcome::InUse => "already in use".to_owned(),
        BindOutcome::Denied => "denied".to_owned(),
        BindOutcome::Failed(reason) => format!("failed: {reason}"),
    }
}

/// Run one setup stage. `action` names what the stage is doing and `awaiting`
/// the exact object or probe it waits on. The stage ends with one line: what
/// now holds, or the failure's own sentence.
fn setup_step<T>(
    action: &str,
    awaiting: &str,
    work: impl FnOnce(&ProgressSource) -> std::io::Result<T>,
) -> std::io::Result<T> {
    let frame = ProgressFrame::new(action).waiting_for(awaiting);
    let progress = ProgressSource::new(if action.starts_with("applying platform setup") {
        frame.label("Applying gateway setup")
    } else {
        frame
    });
    let step = live_step(progress.clone());
    match work(&progress) {
        Ok(value) => {
            step.succeed(&progress.summary());
            Ok(value)
        }
        Err(error) => {
            step.fail(&error.to_string());
            Err(error)
        }
    }
}

/// Run an interactive/foreground setup stage (`mkcert -install`, elevated `sudo`
/// setup) without an animated spinner so administrator/keychain prompts on
/// `/dev/tty` are never overwritten or left with ghost spinner lines.
fn setup_foreground_step<T>(
    action: &str,
    awaiting: &str,
    work: impl FnOnce(&ProgressSource) -> std::io::Result<T>,
) -> std::io::Result<T> {
    let frame = ProgressFrame::new(action).waiting_for(awaiting);
    let progress = ProgressSource::new(if action.starts_with("applying platform setup") {
        frame.label("Applying gateway setup (approve the administrator prompt if it appears)")
    } else if action.starts_with("removing platform setup") {
        frame.label("Removing gateway setup (approve the administrator prompt if it appears)")
    } else {
        frame
    });
    let step = effigy_ui::steps::streaming_step(progress.clone());
    match work(&progress) {
        Ok(value) => {
            step.succeed(&progress.summary());
            Ok(value)
        }
        Err(error) => {
            step.fail(&error.to_string());
            Err(error)
        }
    }
}

fn run_gateway_setup(
    extra: &[String],
    remove: bool,
    output_json: bool,
) -> Result<String, RunnerError> {
    use effigy_gateway::{operator, setup};
    refuse_a_fixtures_operator_gateway_mutation(&GatewayConfig::standard(standard_gateway_dir()?))?;
    // The operator's own invocation records one bounded setup event in the same
    // gateway log, before the platform steps. The escalated child repeats the
    // command as root; it does not write a root-owned record into the
    // operator's log, and the chain already names this process.
    if !nix::unistd::Uid::effective().is_root() {
        record_gateway_setup(&GatewayConfig::standard(standard_gateway_dir()?), remove);
    }
    let execute = || -> std::io::Result<String> {
        if nix::unistd::Uid::effective().is_root() {
            let (uid, home) = setup_step(
                "verifying the operator account",
                "the operator account to authenticate",
                |_| setup::authenticated_operator(),
            )?;
            let config = GatewayConfig::standard(home.join(".effigy/gateway"));
            let root_home = nix::unistd::User::from_uid(nix::unistd::Uid::effective())
                .map_err(std::io::Error::other)?
                .ok_or_else(|| std::io::Error::other("root account missing"))?
                .dir;
            setup::session(&root_home, true, |run, cx| {
                let suffixes = setup::platform_suffixes(cx, uid, &home, extra)?;
                if remove {
                    return setup_step(
                        "removing the platform setup",
                        &format!(
                            "the DNS, trust and broker setup for {}",
                            suffixes.join(", ")
                        ),
                        |_| setup::remove_platform(run, cx, &config, uid, &suffixes),
                    );
                }
                setup_step(
                    "migrating root-owned gateway state",
                    &format!(
                        "root-owned gateway state at {}",
                        config.pid_file_path.display()
                    ),
                    |_| {
                        setup::migrate_root(&config, uid, |snapshot| {
                            stop_gateway_process_for_replacement(snapshot)
                                .map_err(|e| std::io::Error::other(e.to_string()))
                        })
                    },
                )?;
                setup_step(
                    "applying platform setup (DNS, certificate trust, broker)",
                    &format!(
                        "the DNS, certificate trust and broker setup for {}",
                        suffixes.join(", ")
                    ),
                    |progress| {
                        setup::apply_platform(run, cx, &config, &suffixes, uid, &mut |phase| {
                            // The same phase this process shows is the one the
                            // command waiting on it reports: an elevated child
                            // hands each phase back over its captured stdout.
                            observe_platform_phase(progress, phase);
                            if gateway_invocation_is_escalated() {
                                setup::print_platform_phase(phase);
                            }
                        })?;
                        progress.update(|_| {
                            ProgressFrame::new(format!(
                                "applied the platform setup for {}",
                                suffixes.join(", ")
                            ))
                        });
                        Ok(())
                    },
                )
            })?;
            return Ok("Gateway platform setup applied".into());
        }
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| std::io::Error::other("HOME is missing"))?;
        let config = GatewayConfig::standard(home.join(".effigy/gateway"));
        // Reading legacy files may need the administrator; the privileged
        // child derives the same suffixes again after verifying its operator.
        let mut suffixes =
            setup::approved_suffixes(&config, extra).unwrap_or_else(|_| vec!["test".into()]);
        if let Ok(previous) = setup::read_receipt(&home) {
            suffixes.extend(previous.suffixes);
        }
        suffixes.extend(extra.iter().cloned());
        suffixes.sort();
        suffixes.dedup();
        let operator_uid = nix::unistd::Uid::current();
        let operator_home = nix::unistd::User::from_uid(operator_uid)
            .map_err(std::io::Error::other)?
            .ok_or_else(|| std::io::Error::other("operator account is missing"))?
            .dir;
        #[cfg(target_os = "linux")]
        let mut launcher = None;
        setup::session(&home, false, |run, cx| {
            if remove {
                // The login launch unit goes first: nothing may start the
                // gateway at the next login once its capability is gone.
                #[cfg(target_os = "linux")]
                setup_step(
                    "removing the systemd user launch unit",
                    &format!(
                        "the systemd user launch unit for uid {}",
                        operator_uid.as_raw()
                    ),
                    |_| {
                        effigy_gateway::linux_operator::remove(
                            cx,
                            &effigy_gateway::linux_operator::LaunchPaths::standard(&home),
                            operator_uid.as_raw(),
                            &mut effigy_gateway::linux_operator::Systemctl::default(),
                        )
                    },
                )?;
                setup_step(
                    "stopping the gateway",
                    "the gateway process to exit",
                    |progress| {
                        operator::down_observed(&config, &|phase| observe_stop(progress, phase))
                    },
                )?;
            }
            // mkcert uses this operator's preserved CA. It is never run by the daemon.
            if !remove && !TlsConfig::mkcert_available() {
                return Err(std::io::Error::other(
                    "`effigy gateway setup` needs mkcert to issue local certificates; install mkcert with your package manager (for example `brew install mkcert`), then run `effigy gateway setup` again",
                ));
            }
            if !remove {
                setup_foreground_step(
                    "trusting mkcert's local CA (approve any keychain prompt)",
                    "mkcert's local CA in this user's trust store",
                    |_| setup::command(run, cx, mkcert_install_argv()?, true),
                )?;
            }
            let argv = setup_elevation_argv(
                &effigy_gateway::setup::resolve_current_exe()?,
                operator_uid.as_raw(),
                &operator_home,
                remove,
                &suffixes,
            );
            setup_foreground_step(
                if remove {
                    "removing platform setup (approve the administrator prompt if it appears)"
                } else {
                    "applying platform setup (approve the administrator prompt if it appears)"
                },
                &format!(
                    "the administrator-approved setup child to apply DNS, trust and broker for {}",
                    suffixes.join(", ")
                ),
                |progress| {
                    if remove {
                        return setup::command(run, cx, argv, true);
                    }
                    // The child reports each platform phase on its captured
                    // stdout while it runs, so the step names the resolver,
                    // trust or broker operation that is happening now.
                    let output = setup::command_reporting_platform_phases(
                        run,
                        cx,
                        argv,
                        true,
                        &mut |phase| observe_platform_phase(progress, phase),
                    )?;
                    progress.update(|_| {
                        ProgressFrame::new(format!(
                            "applied the platform setup for {}",
                            suffixes.join(", ")
                        ))
                    });
                    Ok(output)
                },
            )?;
            if remove {
                return setup_step(
                    "removing the setup receipt",
                    &format!("the setup receipt in {}", home.display()),
                    |_| setup::remove_receipt(run, cx, &home),
                );
            }
            suffixes.sort();
            suffixes.dedup();
            setup_step(
                "recording the setup receipt",
                &format!("the setup receipt in {}", home.display()),
                |_| setup::save_receipt(run, cx, &home, suffixes),
            )?;
            #[cfg(target_os = "linux")]
            {
                // The unit is written by the operator so systemd owns it as
                // this account's own unit; only the capability needed the
                // administrator step above.
                launcher = Some(setup_step(
                    "installing the systemd user launch unit",
                    &format!(
                        "the systemd user launch unit for uid {}",
                        operator_uid.as_raw()
                    ),
                    |_| {
                        effigy_gateway::linux_operator::install(
                            run,
                            cx,
                            &effigy_gateway::linux_operator::LaunchPaths::standard(&home),
                            operator_uid.as_raw(),
                            &effigy_gateway::setup::resolve_current_exe()?,
                            &mut effigy_gateway::linux_operator::Systemctl::default(),
                        )
                    },
                )?);
                // A fresh exec of the installed binary proves the capability
                // on the exact endpoints the daemon serves. The setup process
                // itself started before the capability existed.
                setup_step(
                    "probing the low-port capability as the operator",
                    &format!(
                        "the bind probe for {}",
                        low_port_addresses(&config).join(", ")
                    ),
                    |progress| probe_low_ports(run, cx, &config, progress),
                )?;
            }
            Ok(())
        })?;
        if remove {
            return Ok("Gateway setup removed; certificates preserved.".into());
        }
        #[cfg(target_os = "linux")]
        if let Some(launcher) = launcher {
            if let Some(reason) = &launcher.reason {
                eprintln!("[gateway] {reason}");
            }
            let prefix = if launcher.enabled {
                "the systemd user launch unit is enabled but the user manager did not confirm it"
            } else {
                "the systemd user launch unit is installed but not enabled for this login"
            };
            for line in &launcher.recovery {
                eprintln!("[gateway] {prefix}: run `{line}`");
            }
        }
        let result = setup_step(
            "starting the gateway as the operator",
            &format!("the gateway to answer on {}", config.proxy.bind_addr),
            |progress| {
                operator::up_observed(&config, &|phase| {
                    observe_start(progress, &config.proxy.bind_addr.to_string(), phase)
                })
            },
        )?;
        // Setting up leaves a gateway that serves the table already published;
        // read it as its own step, which names a read failure without turning
        // the completed setup into a failure.
        read_existing_routes_step(&config);
        Ok(if output_json {
            serde_json::to_string(&result).map_err(std::io::Error::other)?
        } else {
            "Gateway setup complete; gateway running as the operator".into()
        })
    };
    execute().map_err(|e| RunnerError::task_invocation(e.to_string()))
}
