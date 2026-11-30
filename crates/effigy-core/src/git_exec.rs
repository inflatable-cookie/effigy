use std::path::Path;
use std::process::{Child, Command, Output, Stdio};

/// Run `git args` to completion with stdin closed and `env` set, returning its
/// output whatever the exit status.
pub fn git_capture(
    cwd: Option<&Path>,
    env: &[(&str, &Path)],
    args: &[&str],
) -> std::io::Result<Output> {
    let mut command = Command::new("git");
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    command.args(args).stdin(Stdio::null());
    for (name, value) in env {
        command.env(name, value);
    }
    command.output()
}

/// Start `git args` with piped stdin, stdout and stderr, for a caller that
/// feeds input and reads the answer itself.
pub fn git_spawn_piped(
    cwd: Option<&Path>,
    env: &[(&str, &Path)],
    args: &[&str],
) -> std::io::Result<Child> {
    let mut command = Command::new("git");
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (name, value) in env {
        command.env(name, value);
    }
    command.spawn()
}

pub fn run_git_output<E>(
    cwd: Option<&Path>,
    args: &[&str],
    spawn_error: impl FnOnce(std::io::Error) -> E,
    failure_error: impl FnOnce(String) -> E,
) -> Result<Output, E> {
    let output = git_capture(cwd, &[], args).map_err(spawn_error)?;
    if output.status.success() {
        Ok(output)
    } else {
        Err(failure_error(render_git_command_failure(
            args,
            &output.stderr,
        )))
    }
}

pub fn render_git_command_failure(args: &[&str], stderr: &[u8]) -> String {
    let stderr = String::from_utf8_lossy(stderr).trim().to_owned();
    if stderr.is_empty() {
        format!("git {} failed", args.join(" "))
    } else {
        format!("git {} failed: {stderr}", args.join(" "))
    }
}

#[cfg(test)]
mod tests {
    use super::render_git_command_failure;

    #[test]
    fn render_git_command_failure_names_stderr_only_when_present() {
        assert_eq!(
            render_git_command_failure(&["status", "--short"], b""),
            "git status --short failed"
        );
        assert_eq!(
            render_git_command_failure(&["fetch", "origin"], b" fatal: no remote \n"),
            "git fetch origin failed: fatal: no remote"
        );
    }
}
