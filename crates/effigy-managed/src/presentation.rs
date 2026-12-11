use std::io::IsTerminal;
use std::path::Path;

use effigy_ui::Renderer;

use super::render_support::{
    managed_plan_overview_fields, managed_plan_summary_counts, write_managed_overview,
    write_managed_plan_passthrough, write_managed_plan_process_table,
};
use crate::ManagedError;
use crate::ManagedTaskPlan;
use crate::{render_utf8, text_renderer};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagedExecutionMode {
    /// An interactive terminal runs the session's TUI.
    Tui,
    /// `--headless`, `--detach` or `EFFIGY_MANAGED_HEADLESS=1` follows the run as text.
    Headless,
    /// No interactive terminal and no `--headless`/`--detach`: a run refuses
    /// before it starts anything. `--plan` never asks for a mode.
    NonInteractive,
}

fn render_managed_task_plan(
    task_name: &str,
    repo_root: &Path,
    manifest_path: &Path,
    plan: ManagedTaskPlan,
) -> Result<String, ManagedError> {
    let mut renderer = text_renderer();
    write_managed_overview(
        &mut renderer,
        "Managed Task Plan",
        task_name,
        &plan,
        managed_plan_overview_fields(repo_root, manifest_path, &plan),
        Vec::new(),
        &[
            "Interactive TUI runtime is available for this task.",
            "Use --headless to follow the run as text, or --detach to start it in the background.",
        ],
    )?;
    write_managed_plan_process_table(&mut renderer, &plan)?;
    write_managed_plan_passthrough(&mut renderer, &plan)?;
    renderer.text("")?;
    renderer.summary(managed_plan_summary_counts())?;
    render_utf8(renderer.into_inner())
}

/// The plan of a managed task, rendered without starting it. Runs go through
/// the runner's run supervisor; nothing here spawns a process.
pub fn render_managed_plan(
    task_name: &str,
    repo_root: &Path,
    manifest_path: &Path,
    plan: ManagedTaskPlan,
) -> Result<String, ManagedError> {
    render_managed_task_plan(task_name, repo_root, manifest_path, plan)
}

pub fn managed_execution_mode() -> Result<ManagedExecutionMode, ManagedError> {
    if std::env::var_os("EFFIGY_MANAGED_STREAM").is_some() {
        return Err(ManagedError::task_invocation(
            "EFFIGY_MANAGED_STREAM is retired; unset it and use --headless",
        ));
    }
    let tui_override = std::env::var("EFFIGY_MANAGED_TUI").ok();
    let headless_env = std::env::var("EFFIGY_MANAGED_HEADLESS")
        .ok()
        .is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("true"));
    let terminal = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    Ok(resolve_managed_execution_mode(
        headless_env,
        tui_override.as_deref(),
        terminal,
    ))
}

/// The run's front end. Only an interactive terminal can host the TUI, so a
/// forced `EFFIGY_MANAGED_TUI=1` still refuses without one. A run with no
/// terminal and no headless env is `NonInteractive` and refuses before it
/// starts, unless `--headless` or `--detach` already chose `Headless`.
fn resolve_managed_execution_mode(
    headless_env: bool,
    tui_override: Option<&str>,
    terminal: bool,
) -> ManagedExecutionMode {
    if headless_env {
        return ManagedExecutionMode::Headless;
    }
    let wants_tui = match tui_override {
        Some("1") => true,
        Some(value) if value.eq_ignore_ascii_case("true") => true,
        Some("0") => false,
        Some(value) if value.eq_ignore_ascii_case("false") => false,
        _ => terminal,
    };
    if wants_tui && terminal {
        ManagedExecutionMode::Tui
    } else {
        ManagedExecutionMode::NonInteractive
    }
}

#[cfg(test)]
mod tests {
    use super::{resolve_managed_execution_mode, ManagedExecutionMode};

    #[test]
    fn forced_tui_without_a_terminal_refuses() {
        for forced in ["1", "true", "TRUE"] {
            assert_eq!(
                resolve_managed_execution_mode(false, Some(forced), false),
                ManagedExecutionMode::NonInteractive,
                "EFFIGY_MANAGED_TUI={forced} with no terminal"
            );
        }
    }

    #[test]
    fn default_without_a_terminal_refuses() {
        assert_eq!(
            resolve_managed_execution_mode(false, None, false),
            ManagedExecutionMode::NonInteractive
        );
    }

    #[test]
    fn terminal_runs_the_tui_by_default_and_when_forced() {
        assert_eq!(
            resolve_managed_execution_mode(false, None, true),
            ManagedExecutionMode::Tui
        );
        assert_eq!(
            resolve_managed_execution_mode(false, Some("1"), true),
            ManagedExecutionMode::Tui
        );
    }

    #[test]
    fn tui_disabled_refuses_even_on_a_terminal() {
        assert_eq!(
            resolve_managed_execution_mode(false, Some("0"), true),
            ManagedExecutionMode::NonInteractive
        );
    }

    #[test]
    fn headless_env_wins_without_a_terminal() {
        assert_eq!(
            resolve_managed_execution_mode(true, Some("1"), false),
            ManagedExecutionMode::Headless
        );
    }
}
