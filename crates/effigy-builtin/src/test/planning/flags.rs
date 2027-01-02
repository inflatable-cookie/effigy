use super::model::BuiltinTestCliFlags;
use crate::BuiltinError;

pub(super) fn extract_builtin_test_flags(
    raw_args: &[String],
) -> Result<(BuiltinTestCliFlags, Vec<String>), BuiltinError> {
    let mut flags = BuiltinTestCliFlags {
        plan_mode: false,
        verbose_results: false,
        output_json: false,
    };
    let mut passthrough = Vec::<String>::new();
    let mut in_passthrough = false;
    for arg in raw_args {
        if in_passthrough {
            passthrough.push(arg.clone());
            continue;
        }

        if arg == "--" {
            in_passthrough = true;
        } else if arg == "--plan" {
            flags.plan_mode = true;
        } else if arg == "--verbose-results" {
            flags.verbose_results = true;
        } else if arg == "--tui" {
            return Err(BuiltinError::task_invocation(
                "`--tui` is no longer needed: `effigy test` always shows plain progress and results, and the live test panes were removed; delete the flag (see CHANGELOG.md)",
            ));
        } else if arg == "--json" {
            flags.output_json = true;
        } else {
            passthrough.push(arg.clone());
        }
    }
    Ok((flags, passthrough))
}

#[cfg(test)]
#[path = "flags/tests.rs"]
mod tests;
