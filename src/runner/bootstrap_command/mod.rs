use effigy_ui::steps::ProgressFrame;
use std::cell::RefCell;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};

use effigy_bootstrap::{
    execute_bootstrap_request_with_progress as crate_execute_bootstrap,
    plan_bootstrap_request as crate_plan_bootstrap,
    render_bootstrap_plan as crate_render_bootstrap_plan,
    render_bootstrap_result as crate_render_bootstrap_result,
    resolve_bootstrap_request as crate_resolve_bootstrap, BootstrapError, BootstrapProgressEvent,
};
use effigy_cli::{BootstrapArgs, Command, GlobalCliOptions, TaskInvocation};
use effigy_context::EffigyRuntimeContext;
use effigy_execution::ExecutionSurface;
use effigy_ui::steps::{ProgressSource, Step};

use crate::runner::execute::api::run_manifest_task_with_surface;
use crate::runner::manifest::load_task_manifest;
use crate::runner::runtime_session_context::{
    with_runtime_session_context, LeaseRefreshPolicy, PublicWorkspaceCleanupOverride,
    RuntimeSessionContext,
};

use super::error::RunnerError;

mod collision;
mod prerequisites;

pub(in crate::runner) fn run_bootstrap_with_cwd(
    args: BootstrapArgs,
    cwd: PathBuf,
) -> Result<String, RunnerError> {
    let interactive = effigy_ui::steps::interactive_prompt_allowed()
        && std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal();
    let (seed_requested, start_requested, start_skip_reason) = phase_selection(
        args.repo_url.is_some(),
        interactive,
        args.seed,
        args.no_seed,
        args.no_start,
    );
    let mut request = crate_resolve_bootstrap(
        &cwd,
        args.repo_url.as_deref(),
        args.path.as_deref(),
        args.branch.as_deref(),
        start_requested,
    )
    .map_err(map_bootstrap_error)?;
    request.ephemeral = args.ephemeral;
    request.runtime_scope = scope_label(&request.destination, args.ephemeral)?;
    request.seed_requested = seed_requested;
    request.start_skip_reason = start_skip_reason;

    if args.plan {
        let plan = crate_plan_bootstrap(&request).map_err(map_bootstrap_error)?;
        return Ok(crate_render_bootstrap_plan(&plan, args.output_json));
    }

    // Fail once, early, with the whole list (Q-009 item 6). Never sets up the
    // gateway, starts a runtime, installs a toolchain or impersonates a login.
    let missing = prerequisites::collect_machine();
    if !missing.is_empty() {
        return Err(RunnerError::task_invocation(prerequisites::render(
            &missing,
        )));
    }

    let progress = RefCell::new(BootstrapProgressReporter::new(args.output_json));
    let mut result = crate_execute_bootstrap(
        &request,
        |manifest_path| {
            // Bundle and catalog sources first: the composed manifest needs
            // them. The engine acquires the extra pinned sources after this
            // returns, so a missing prerequisite fails before anything is cloned.
            crate::runner::bundle_command::prepare_bundle_sources_for_manifest(manifest_path)
                .map_err(|error| BootstrapError::task_invocation(error.to_string()))?;
            let manifest = load_task_manifest(manifest_path)
                .map_err(|error| BootstrapError::task_invocation(error.to_string()))?;
            let checkout = manifest_path.parent().unwrap_or(manifest_path);
            let missing = prerequisites::collect_checkout(checkout, &manifest);
            if !missing.is_empty() {
                return Err(BootstrapError::task_invocation(prerequisites::render(
                    &missing,
                )));
            }
            collision::decide(
                checkout,
                args.ephemeral,
                interactive && !args.output_json,
                || collision::collisions(checkout, &manifest),
                collision::prompt,
            )?;
            Ok::<_, BootstrapError>(manifest.bootstrap)
        },
        |repo_root, selector, phase| {
            run_bootstrap_selector(repo_root, selector, phase).map_err(|error| {
                let mut message = error.to_string();
                if matches!(phase, "bootstrap setup" | "bootstrap seed") {
                    let label = if phase == "bootstrap seed" {
                        "seed"
                    } else {
                        "setup"
                    };
                    for status in seed_container_status(repo_root, label) {
                        message.push('\n');
                        message.push_str(&status);
                    }
                }
                BootstrapError::task_invocation(message)
            })
        },
        |event| {
            if args.ephemeral {
                if let BootstrapProgressEvent::RootCheckoutFinished { destination, .. } = &event {
                    effigy_core::worktree_scope::mark_ephemeral_clone(destination).map_err(
                        |error| {
                            BootstrapError::task_invocation(format!(
                                "cannot enable ephemeral scope: {error}"
                            ))
                        },
                    )?;
                }
            }
            progress.borrow_mut().handle(event);
            Ok::<(), BootstrapError>(())
        },
    )
    .map_err(map_bootstrap_error)?;

    result.request.runtime_scope = scope_label(&result.request.destination, false)?;
    result.request.ephemeral = result.request.runtime_scope == "ephemeral";

    if !result.start_ran && (!result.seed_ran.is_empty() || !result.setup_ran.is_empty()) {
        let phase = if result.seed_ran.is_empty() {
            "setup"
        } else {
            "seed"
        };
        result
            .warnings
            .extend(seed_container_status(&result.request.destination, phase));
    }

    Ok(with_source_update_notes(
        crate_render_bootstrap_result(&result, args.output_json),
        args.output_json,
    ))
}

fn scope_label(checkout: &Path, requested: bool) -> Result<String, RunnerError> {
    use effigy_core::worktree_scope::{resolve, ScopeKind};
    if !checkout.exists() {
        return Ok(if requested { "ephemeral" } else { "primary" }.to_owned());
    }
    let scope =
        resolve(checkout).map_err(|error| RunnerError::task_invocation(error.to_string()))?;
    Ok(match scope.map(|scope| scope.kind) {
        Some(ScopeKind::LinkedWorktree) => "linked-worktree",
        Some(ScopeKind::EphemeralClone) => "ephemeral",
        None if requested => "ephemeral",
        None => "primary",
    }
    .to_owned())
}

/// Inventory the checkout's declared environments rather than stopping a
/// stack that may also be in use by another session.
fn seed_container_status(repo_root: &Path, phase: &str) -> Vec<String> {
    use effigy_containers::exec::list_compose_containers_for_policy_including_stopped_with_timeout;
    use std::time::Duration;

    let manifest = match load_task_manifest(&repo_root.join(effigy_manifest::TASK_MANIFEST_FILE)) {
        Ok(manifest) => manifest,
        Err(error) => {
            return vec![format!(
                "bootstrap environment state unknown: cannot read manifest: {error}"
            )]
        }
    };
    let Some(containers) = manifest.containers else {
        return if manifest.systems.is_some() {
            vec![
                "bootstrap environment state unknown: no named container inventory is declared"
                    .to_owned(),
            ]
        } else {
            Vec::new()
        };
    };
    if containers.environments.is_empty() && manifest.systems.is_some() {
        return vec![
            "bootstrap environment state unknown: no named container inventory is declared"
                .to_owned(),
        ];
    }
    containers
        .environments
        .keys()
        .map(|name| {
            let detail = match effigy_containers::load_container_policy_for_inspection(
                repo_root,
                Some(name),
            ) {
                Ok(policy) => {
                    match list_compose_containers_for_policy_including_stopped_with_timeout(
                        repo_root,
                        &policy,
                        Duration::from_secs(5),
                    ) {
                        Ok(rows) if rows.is_empty() => "no containers found".to_owned(),
                        Ok(rows) => rows
                            .iter()
                            .map(|row| format!("{}: {}", row.container_name, row.status))
                            .collect::<Vec<_>>()
                            .join(", "),
                        Err(error) => format!("inventory unknown: {error}"),
                    }
                }
                Err(error) => format!("inventory unknown: {error}"),
            };
            format!(
                "bootstrap environment `{name}` after {phase}: {detail}; data contents were not verified"
            )
        })
        .collect()
}

fn phase_selection(
    has_url: bool,
    interactive: bool,
    seed: bool,
    no_seed: bool,
    no_start: bool,
) -> (bool, bool, Option<&'static str>) {
    let seed_requested = !no_seed && (seed || (has_url && interactive));
    let reason = if no_start {
        Some("--no-start")
    } else if !has_url && !interactive {
        Some("non-interactive existing checkout")
    } else {
        None
    };
    (seed_requested, reason.is_none(), reason)
}

/// Bundle or catalog sources this Prepare refreshed, in the JSON envelope's
/// `notes` (contract 020). The one line per source is already on stderr.
fn with_source_update_notes(rendered: String, output_json: bool) -> String {
    if !output_json {
        return rendered;
    }
    let notes = effigy_manifest::bundle_update_notes();
    if notes.is_empty() {
        return rendered;
    }
    let Ok(mut value) = serde_json::from_str::<serde_json::Value>(&rendered) else {
        return rendered;
    };
    if let Some(object) = value.as_object_mut() {
        object.insert("notes".to_owned(), serde_json::json!(notes));
    }
    value.to_string()
}

/// What one `setup` or `start` entry dispatches to, after the parse that
/// `effigy <entry>` gets at the checkout.
#[derive(Debug)]
enum BootstrapEntry {
    /// A manifest task, run on the bootstrap surface.
    Task(TaskInvocation),
    /// A built-in command such as `secrets init`; `words` is the argv it parsed from.
    Builtin {
        command: Command,
        words: Vec<String>,
    },
}

/// Split and parse one entry with the same rules as the command line, so
/// quoted arguments survive and a built-in name resolves the way it does when
/// typed after `effigy`.
fn parse_bootstrap_entry(repo_root: &Path, selector: &str) -> Result<BootstrapEntry, RunnerError> {
    let words =
        effigy_tasks::split_task_reference_words(selector).map_err(RunnerError::task_invocation)?;
    if words.is_empty() {
        return Err(RunnerError::task_invocation(
            "the entry names no task or command".to_owned(),
        ));
    }
    let command = crate::cli::entrypoint::parse_command_with_builtin_deferral(
        words.clone(),
        repo_root,
        &GlobalCliOptions::default(),
    )
    .map_err(|error| RunnerError::task_invocation(error.to_string()))?;
    Ok(match command {
        Command::Task(task) => BootstrapEntry::Task(task),
        command => BootstrapEntry::Builtin { command, words },
    })
}

/// Run one parsed entry against `repo_root`. A manifest task stays on the
/// bootstrap surface; a built-in runs in a context rooted at the checkout, not
/// at wherever bootstrap was invoked.
fn dispatch_bootstrap_entry(repo_root: &Path, selector: &str) -> Result<(), RunnerError> {
    match parse_bootstrap_entry(repo_root, selector)? {
        BootstrapEntry::Task(task) => run_manifest_task_with_surface(
            &task,
            repo_root.to_path_buf(),
            ExecutionSurface::Bootstrap,
        )
        .map(|_| ()),
        BootstrapEntry::Builtin { command, words } => {
            let context = EffigyRuntimeContext::capture_lossy(Some(repo_root.to_path_buf()), None)
                .map_err(|error| RunnerError::task_invocation(error.to_string()))?;
            crate::runner::run_command_with_context_and_args(command, &context, &words).map(|_| ())
        }
    }
}

/// Dispatch one `setup` or `start` entry through the same pipeline as
/// `effigy <entry>`: environment, gateway, readiness, secrets and cleanup
/// are the runner's, not bootstrap's.
pub(in crate::runner) fn run_bootstrap_selector(
    repo_root: &Path,
    selector: &str,
    phase: &str,
) -> Result<(), RunnerError> {
    with_runtime_session_context(bootstrap_runtime_session_context(phase), || {
        dispatch_bootstrap_entry(repo_root, selector).map_err(|err| {
            // The wrapper names the phase and the selector, quotes the child's
            // own failure (its exit code and the tail of its output) and says
            // what to run next. A person should not have to guess which of
            // several setup selectors failed or why.
            let text = crate::runner::error::child_failure_text(
                &format!("{phase} task `{selector}` failed"),
                &err.human_error(),
                &format!("run `effigy {selector}` on its own to see it fail"),
            );
            RunnerError::task_invocation(text)
        })
    })
}

pub(in crate::runner) fn bootstrap_runtime_session_context(phase: &str) -> RuntimeSessionContext {
    RuntimeSessionContext {
        lease_refresh_policy: if phase == "bootstrap seed" {
            LeaseRefreshPolicy::RefreshOnActivation
        } else {
            LeaseRefreshPolicy::SkipRefresh
        },
        public_workspace_cleanup: if phase == "bootstrap start" {
            PublicWorkspaceCleanupOverride::ForceStopOnExit
        } else {
            PublicWorkspaceCleanupOverride::Default
        },
        data_seed_session: false,
    }
}

/// The spinner label while a `setup` selector runs: present tense, and it
/// names the selector so a multi-selector `setup` list is never a mystery.
pub(in crate::runner) fn running_setup_label(selector: &str) -> String {
    format!("running setup {selector}")
}

/// The spinner label while the `start` selector runs.
pub(in crate::runner) fn starting_label(selector: &str) -> String {
    format!("starting {selector}")
}

/// What a `setup` or `start` phase waits on: its selector's own run, which
/// draws its own steps and ends when the selector finishes.
pub(in crate::runner) fn task_awaiting(selector: &str) -> String {
    format!("`{selector}` to finish")
}

/// What a root checkout waits on: the checkout at its destination.
pub(in crate::runner) fn checkout_awaiting(destination: &Path) -> String {
    format!("the checkout at {}", destination.display())
}

/// The live state of one phase: its current action, then what it waits on.
pub(in crate::runner) fn phase_progress(label: &str, awaiting: String) -> ProgressSource {
    let frame = ProgressFrame::new(label).waiting_for(awaiting);
    ProgressSource::new(if label.starts_with("pulling ") {
        frame.label("Updating checkout")
    } else {
        frame
    })
}

/// A running phase keeps its label even when interactive work has no spinner.
/// An unfinished phase ends as `✗ <label> failed`.
struct RunningPhase {
    step: Option<Step>,
    label: String,
}

/// Draws live steps for checkout and setup; interactive phases use no spinner.
/// `--json`, pipes and CI draw nothing, as decided by the step sink.
struct BootstrapProgressReporter {
    running: Option<RunningPhase>,
    enabled: bool,
}

impl BootstrapProgressReporter {
    fn new(output_json: bool) -> Self {
        Self {
            running: None,
            enabled: !output_json,
        }
    }

    fn handle(&mut self, event: BootstrapProgressEvent) {
        if !self.enabled {
            return;
        }
        match event {
            BootstrapProgressEvent::RootCheckoutStarted {
                repo_url,
                destination,
            } => {
                let repo_url = repo_url.unwrap_or_else(|| "(existing checkout)".to_owned());
                self.start(
                    format!("pulling {repo_url} into {}", destination.display()),
                    checkout_awaiting(&destination),
                );
            }
            BootstrapProgressEvent::RootCheckoutFinished {
                repo_state,
                destination,
            } => {
                self.finish(format!("root repo {repo_state}: {}", destination.display()));
            }
            BootstrapProgressEvent::SourcesPrepared {
                destination,
                cloned,
                drift,
            } => {
                self.note(format!(
                    "pinned sources prepared for {} ({cloned} cloned, {drift} drift)",
                    destination.display()
                ));
            }
            BootstrapProgressEvent::SubmodulesPrepared {
                destination,
                applied,
                drift,
            } => {
                let suffix = if applied { "applied" } else { "nothing to do" };
                self.note(format!(
                    "submodules {suffix} for {} ({drift} drift)",
                    destination.display()
                ));
            }
            BootstrapProgressEvent::SetupTaskStarted { selector, .. } => {
                self.start(running_setup_label(&selector), task_awaiting(&selector));
            }
            BootstrapProgressEvent::SetupTaskFinished { selector, .. } => {
                self.finish(format!("setup complete ({selector})"));
            }
            BootstrapProgressEvent::SeedTaskStarted { selector, .. } => {
                self.start_interactive(format!("running seed {selector}"));
            }
            BootstrapProgressEvent::SeedTaskFinished { selector, .. } => {
                self.finish(format!("seed complete ({selector})"));
            }
            BootstrapProgressEvent::StartTaskStarted { selector, .. } => {
                self.start_interactive(starting_label(&selector));
            }
            BootstrapProgressEvent::StartTaskFinished { selector, .. } => {
                self.finish(format!("start task complete ({selector})"));
            }
        }
    }

    /// Start a phase whose current action is `label` and which is waiting on
    /// `awaiting`. The step shows both, and the elapsed wait, until it ends.
    fn start(&mut self, label: String, awaiting: String) {
        self.fail_unfinished();
        self.running = Some(RunningPhase {
            step: Some(effigy_ui::steps::live_step(phase_progress(
                &label, awaiting,
            ))),
            label,
        });
    }

    fn start_interactive(&mut self, label: String) {
        self.fail_unfinished();
        effigy_ui::steps::print_line(&label);
        self.running = Some(RunningPhase { step: None, label });
    }

    fn finish(&mut self, summary: String) {
        match self.running.take() {
            Some(RunningPhase {
                step: Some(step), ..
            }) => step.succeed(&summary),
            Some(RunningPhase { step: None, .. }) => effigy_ui::steps::finish_line(true, &summary),
            None => self.note(summary),
        }
    }

    /// A phase that has no spinner: its one line is the whole story.
    fn note(&mut self, summary: String) {
        match self.running.take() {
            Some(RunningPhase {
                step: Some(step), ..
            }) => step.succeed(&summary),
            Some(RunningPhase { step: None, .. }) | None => {
                effigy_ui::steps::finish_line(true, &summary)
            }
        }
    }

    /// A phase still running when the reporter moves on or is dropped did not
    /// finish. It ends as ✗ with its own label, so a failure never vanishes
    /// from the terminal. The error the command returns carries the cause.
    fn fail_unfinished(&mut self) {
        if let Some(phase) = self.running.take() {
            let summary = format!("{} failed", phase.label);
            match phase.step {
                Some(step) => step.fail(&summary),
                None => effigy_ui::steps::finish_line(false, &summary),
            }
        }
    }
}

impl Drop for BootstrapProgressReporter {
    fn drop(&mut self) {
        // Bootstrap returns early on any failing phase; that phase's step must
        // end visibly rather than clear.
        self.fail_unfinished();
    }
}

fn map_bootstrap_error(error: BootstrapError) -> RunnerError {
    match error {
        BootstrapError::TaskInvocation(message) => RunnerError::task_invocation(message),
        BootstrapError::Read { path, error } => {
            RunnerError::task_invocation_failed_read(&path, error)
        }
        BootstrapError::Write { path, error } => {
            RunnerError::task_invocation_failed_write(&path, error)
        }
    }
}

#[cfg(test)]
mod tests;
