use std::io::Write;
use std::path::Path;

use effigy_cli::{HelpTopic, TaskInvocation};
use serde_json::json;

use super::command_spec::run_builtin_command;
use super::render_builtin_help_topic;
use super::response::render_optional_text_with_schema_fields_lazy;
use crate::{BuiltinError, BuiltinRuntimePorts};

const STARTER: &str = r#"[tasks]
ping = "printf ok"

# Example task with a working directory:
# [tasks.build]
# run = "printf build"
# cwd = "."

# Example sequential task:
# [tasks.check]
# run = ["printf lint", "printf test"]
"#;
const GUIDANCE: &str = "An agent with the Effigy skill can finish the setup. Install it with: npx skills add inflatable-cookie/effigy -g";

pub(super) fn run_builtin_init(
    _ports: &dyn BuiltinRuntimePorts,
    task: &TaskInvocation,
    args: &[String],
    target_root: &Path,
) -> Result<Option<String>, BuiltinError> {
    run_builtin_command(
        args,
        |output_json| {
            render_builtin_help_topic(
                HelpTopic::Init,
                "init",
                output_json || task.options.as_ref().is_some_and(|o| o.json_mode),
            )
        },
        || {
            let mut json_mode = task.options.as_ref().is_some_and(|o| o.json_mode);
            let mut force = false;
            let mut dry_run = false;
            for arg in args {
                match arg.as_str() {
                    "--json" => json_mode = true,
                    "--force" => force = true,
                    "--dry-run" => dry_run = true,
                    _ => {
                        return Err(BuiltinError::task_invocation(format!(
                            "`init` received {}: {arg}",
                            if arg.starts_with('-') {
                                "unknown flag(s)"
                            } else {
                                "unexpected argument"
                            }
                        )))
                    }
                }
            }
            Ok((json_mode, force, dry_run))
        },
        |(json_mode, force, dry_run)| {
            let path = target_root.join("effigy.toml");
            let existed = path.exists();
            if !dry_run {
                let mut options = std::fs::OpenOptions::new();
                options.write(true);
                if force {
                    options.create(true).truncate(true);
                } else {
                    options.create_new(true);
                }
                let mut file = options.open(&path).map_err(|error| {
                    if error.kind() == std::io::ErrorKind::AlreadyExists {
                        BuiltinError::task_invocation(format!(
                            "{} already exists. Use `effigy init --force` to overwrite.",
                            path.display()
                        ))
                    } else {
                        BuiltinError::task_invocation_failed_write(&path, error)
                    }
                })?;
                file.write_all(STARTER.as_bytes())
                    .map_err(|error| BuiltinError::task_invocation_failed_write(&path, error))?;
            }
            render_optional_text_with_schema_fields_lazy(
                json_mode,
                "effigy.init.v1",
                || {
                    if dry_run {
                        format!("=== effigy.toml ===\n{STARTER}\n{GUIDANCE}")
                    } else {
                        format!(
                            "{} effigy.toml\n{GUIDANCE}",
                            if existed { "Overwrote" } else { "Created" }
                        )
                    }
                },
                |_| json!({"starter":"minimal", "dry_run":dry_run, "written":!dry_run, "overwritten":existed && !dry_run, "files":[{"target":"effigy.toml", "path":path.display().to_string(), "contents":STARTER, "existed":existed, "written":!dry_run}], "guidance":[GUIDANCE]}),
            )
        },
    )
}

#[cfg(test)]
mod tests {
    use super::STARTER;

    #[test]
    fn init_starter_examples_load_when_uncommented() {
        let contents = STARTER
            .lines()
            .map(|line| {
                if line.starts_with("# [") || line.starts_with("# run") || line.starts_with("# cwd")
                {
                    &line[2..]
                } else {
                    line
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let fixture = tempfile::tempdir().expect("fixture");
        let path = fixture.path().join("effigy.toml");
        std::fs::write(&path, contents).expect("write manifest");
        let manifest = effigy_manifest::load_task_manifest(&path).expect("examples load");
        for task in ["ping", "build", "check"] {
            assert!(manifest.tasks.contains_key(task));
        }
    }
}
