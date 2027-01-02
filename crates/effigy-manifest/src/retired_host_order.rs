//! Refuse the two ordering settings v0.22 removed: `start_after_ms` on a
//! managed `concurrent` entry and `background` on a container host process.
//!
//! Neither is ignored. A manifest that still sets one would start in a
//! different order than its author wrote, and a shared bundle is pinned and
//! can lag behind Effigy, so each refusal names the file and the entry.

use std::collections::BTreeMap;
use std::path::PathBuf;

use toml::Value;

/// Refuse a retired ordering key anywhere in `root`.
pub(crate) fn reject(root: &Value, sources: &BTreeMap<String, PathBuf>) -> Result<(), String> {
    if let Some(tasks) = root.get("tasks").and_then(Value::as_table) {
        for (task, body) in tasks {
            let Some(body) = body.as_table() else {
                continue;
            };
            reject_timers(body, task, "default", &format!("tasks.{task}"), sources)?;
            let profiles = body.get("profiles").and_then(Value::as_table);
            for (profile, body) in profiles.into_iter().flatten() {
                if let Some(body) = body.as_table() {
                    let at = format!("tasks.{task}.profiles.{profile}");
                    reject_timers(body, task, profile, &at, sources)?;
                }
            }
        }
    }
    if let Some(containers) = root.get("containers").and_then(Value::as_table) {
        for (container, body) in containers {
            let processes = body
                .get("host_processes")
                .and_then(Value::as_array)
                .into_iter()
                .flatten();
            for process in processes.filter_map(Value::as_table) {
                if process.contains_key("background") {
                    let name = entry_name(process);
                    return Err(refusal(
                        "background",
                        "`background` is no longer needed: a host process never holds the ones after it. It starts when the processes in its `depends_on` are ready.",
                        "Delete `background`.",
                        &format!("container `{container}` host process `{name}`"),
                        sources,
                        &[
                            &format!("containers.{container}.host_processes"),
                            &format!("containers.{container}"),
                        ],
                    ));
                }
            }
        }
    }
    Ok(())
}

fn reject_timers(
    body: &toml::map::Map<String, Value>,
    task: &str,
    profile: &str,
    at: &str,
    sources: &BTreeMap<String, PathBuf>,
) -> Result<(), String> {
    let entries = body
        .get("concurrent")
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    for entry in entries.filter_map(Value::as_table) {
        if entry.contains_key("start_after_ms") {
            let name = entry_name(entry);
            return Err(refusal(
                "start_after_ms",
                "A managed run starts each entry when what it needs is ready, never after a fixed delay.",
                "Delete it. Write `after = [\"environment\"]` for the environment phase, and `depends_on` on a container host process that needs another to be ready.",
                &format!("task `{task}` profile `{profile}` entry `{name}`"),
                sources,
                &[&format!("{at}.concurrent"), at],
            ));
        }
    }
    Ok(())
}

fn entry_name(entry: &toml::map::Map<String, Value>) -> &str {
    ["name", "task", "run"]
        .iter()
        .filter_map(|key| entry.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .find(|value| !value.is_empty())
        .unwrap_or("<unnamed>")
}

/// The headline carries the entry and the file: a parse error shows only its
/// headline and first explanation, so a `Details:` block would be lost.
fn refusal(
    key: &str,
    explanation: &str,
    next: &str,
    entry: &str,
    sources: &BTreeMap<String, PathBuf>,
    at: &[&str],
) -> String {
    // The array's own key names the file that declared it; the table around it
    // may have been overridden by another file (a consumer next to a bundle).
    let place = match at.iter().find_map(|key| sources.get(*key)) {
        Some(file) => format!("{entry} in {}", file.display()),
        None => entry.to_owned(),
    };
    crate::retired_notice::format_error_detail(
        &format!("`{key}` was removed ({place})"),
        Some(explanation),
        Some(next),
        &[],
    )
}

#[cfg(test)]
mod tests {
    use crate::TaskManifest;

    fn refused(body: &str) -> String {
        toml::from_str::<TaskManifest>(body)
            .expect_err("retired ordering key")
            .to_string()
    }

    #[test]
    fn start_after_ms_is_refused_with_its_replacements_and_the_entry() {
        let error = refused(
            "[tasks.dev]\nmode = 'tui'\nconcurrent = [{ name = 'api', run = 'a' }]\n\n[tasks.dev.profiles.admin]\nconcurrent = [{ name = 'jobs', run = 'b', start_after_ms = 10 }]\n",
        );
        for expected in [
            "`start_after_ms` was removed (task `dev` profile `admin` entry `jobs`",
            "after = [\"environment\"]",
            "depends_on",
        ] {
            assert!(error.contains(expected), "{error}");
        }
    }

    #[test]
    fn background_is_refused_with_the_process_named() {
        let error = refused(
            "[containers.web]\nprimary_service = 'app'\n[[containers.web.host_processes]]\nname = 'jobs'\nrun = 'worker'\nbackground = true\n",
        );
        for expected in [
            "`background` was removed (container `web` host process `jobs`",
            "no longer needed",
        ] {
            assert!(error.contains(expected), "{error}");
        }
    }

    #[test]
    fn a_manifest_that_sets_neither_loads() {
        toml::from_str::<TaskManifest>(
            "[tasks.dev]\nconcurrent = [{ name = 'api', run = 'a', after = ['environment'] }]\n\n[containers.web]\nprimary_service = 'app'\n[[containers.web.host_processes]]\nname = 'jobs'\nrun = 'worker'\ndepends_on = ['api']\n",
        )
        .expect("loads");
    }
}
