//! Retire stacks whose checkout is gone.
//!
//! The runtime's labels alone name the checkout and scope of every resource, so
//! a deleted worktree's stack is found, retired and reported without any local
//! record. Dead means the checkout path is missing; an unreadable path is
//! reported and never guessed about.

use std::path::{Component, Path};

use super::*;

const DEAD_RETIRE_SCHEMA: &str = "effigy.container.retire-dead.v1";
const NO_DEAD_STACKS: &str = "[ok] no dead checkout stacks found";

/// Whether a labelled checkout path is still on disk.
enum PathState {
    Present,
    Missing,
    Unknown(String),
}

fn path_state(label: &str) -> PathState {
    let path = Path::new(label);
    if !path.is_absolute()
        || !path
            .components()
            .all(|part| matches!(part, Component::RootDir | Component::Normal(_)))
    {
        return PathState::Unknown("the checkout label is not an absolute path".to_owned());
    }
    match std::fs::symlink_metadata(path) {
        Ok(_) => PathState::Present,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => PathState::Missing,
        Err(error) => PathState::Unknown(error.to_string()),
    }
}

/// One dead checkout's retirement in both shapes this command reports: its
/// entry in the JSON `scopes` array, and the text a person reads when `--json`
/// is absent.
struct DeadScope {
    json: serde_json::Value,
    text: String,
}

impl DeadScope {
    fn new(checkout: &str, ok: bool, outcome: &RetireOutcome, gateway_error: Option<&str>) -> Self {
        let report = retire_report(Some(checkout), outcome);
        let mut text = report.success_text;
        if let Some(error) = gateway_error {
            text.push_str(&format!(
                "\n[error] gateway routes for {checkout} were not released: {error}"
            ));
        }
        let json = match gateway_error {
            Some(error) => serde_json::json!({
                "checkout": checkout,
                "ok": false,
                "error": error,
                "report": report.json,
            }),
            None => serde_json::json!({
                "checkout": checkout,
                "ok": ok,
                "report": report.json,
            }),
        };
        Self { json, text }
    }
}

/// The text `effigy container retire --dead` prints without `--json`: one block
/// per retired checkout, and one warning per label it could not read. The
/// clean summary appears only when nothing was retired *and* every label was
/// readable: an unreadable label may name a dead checkout, so it is never
/// reported as "no dead stacks".
fn render_dead_retirement(scopes: &[DeadScope], unknown: &[String]) -> String {
    let mut blocks = Vec::new();
    if scopes.is_empty() && unknown.is_empty() {
        blocks.push(NO_DEAD_STACKS.to_owned());
    }
    blocks.extend(scopes.iter().map(|scope| scope.text.clone()));
    blocks.extend(
        unknown
            .iter()
            .map(|entry| format!("[warn] skipped unreadable checkout label: {entry}")),
    );
    blocks.join("\n\n")
}

pub(super) fn run(
    repo_override: Option<PathBuf>,
    keep_data: bool,
    yes: bool,
    output_json: bool,
) -> Result<String, RunnerError> {
    // `--dead` discovers ownership from runtime labels, so it has no need for
    // an Effigy manifest or git checkout. Keep a useful observation cwd for
    // runtime commands even when invoked outside a repository.
    let caller = match repo_override {
        Some(path) => retire_checkout(Some(path))?,
        None => crate::runner::command_context::active_invocation_cwd()?,
    };
    let inventory = Inventory::read(&caller)?;
    let mut dead = Vec::new();
    let mut unknown = Vec::new();
    for group in inventory.groups() {
        match path_state(&group.checkout) {
            PathState::Missing => dead.push(group),
            PathState::Present => {}
            PathState::Unknown(reason) => unknown.push(format!("{}: {reason}", group.checkout)),
        }
    }
    if !dead.is_empty() {
        maybe_confirm_destructive_container_action(
            "effigy container retire --dead",
            &format!(
                "Retire {} stack(s) whose checkout is gone and release their gateway state",
                dead.len()
            ),
            output_json,
            yes,
        )?;
    }
    let mut scopes = Vec::new();
    let mut failed = false;
    let mut human = effigy_ui::HumanError::new("retirement of dead checkouts did not complete");
    for group in dead {
        let mut outcome = retire_owned(&caller, &group.resources, keep_data)?;
        return_retired_leases(&inventory, &outcome);
        outcome
            .kept
            .extend(inventory.unlabelled_kept(&group.projects));
        let release = release_gateway(&group.checkout);
        match release {
            Ok(gateway) => outcome.gateway = gateway,
            Err(error) => {
                failed = true;
                let error = error.to_string();
                human = human.evidence(&error);
                scopes.push(DeadScope::new(
                    &group.checkout,
                    false,
                    &outcome,
                    Some(&error),
                ));
                continue;
            }
        }
        let ok = outcome.ok();
        for failure in &outcome.failed {
            human = human.evidence(&failure.error);
        }
        failed |= !ok;
        scopes.push(DeadScope::new(&group.checkout, ok, &outcome, None));
    }
    let value = serde_json::json!({
        "schema": DEAD_RETIRE_SCHEMA,
        "schema_version": 2,
        "scopes": scopes
            .iter()
            .map(|scope| scope.json.clone())
            .collect::<Vec<_>>(),
        "unknown": &unknown,
    });
    if failed && output_json {
        return Err(RunnerError::structured_json(value, false, human, None));
    }
    let rendered = if output_json {
        value.to_string()
    } else {
        render_dead_retirement(&scopes, &unknown)
    };
    if failed {
        Err(RunnerError::task_invocation(rendered))
    } else {
        Ok(rendered)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn retired(name: &str) -> RetireOutcome {
        let mut outcome = RetireOutcome::default();
        outcome.removed.push(OwnedResource {
            kind: ResourceKind::Container,
            name: name.to_owned(),
            profile: "effigy".to_owned(),
            persist: false,
        });
        outcome
    }

    fn assert_human(text: &str) {
        assert!(
            !text.trim_start().starts_with('{'),
            "JSON is not human text: {text}"
        );
        assert!(
            serde_json::from_str::<serde_json::Value>(text).is_err(),
            "{text}"
        );
    }

    #[test]
    fn a_missing_checkout_is_dead_and_a_present_one_is_not() {
        let temp = tempfile::tempdir().expect("temporary fixture root");
        let live = temp.path().join("live");
        std::fs::create_dir(&live).expect("live checkout");
        assert!(matches!(
            path_state(&live.display().to_string()),
            PathState::Present
        ));
        assert!(matches!(
            path_state(&temp.path().join("gone").display().to_string()),
            PathState::Missing
        ));
    }

    #[test]
    fn a_relative_or_unnormalised_label_is_unknown() {
        assert!(matches!(path_state("relative/path"), PathState::Unknown(_)));
        assert!(matches!(path_state("/a/../b"), PathState::Unknown(_)));
        assert!(matches!(path_state(""), PathState::Unknown(_)));
    }

    #[test]
    fn a_human_run_with_nothing_dead_says_so() {
        let text = render_dead_retirement(&[], &[]);
        assert_eq!(text, NO_DEAD_STACKS);
        assert_human(&text);
    }

    #[test]
    fn a_human_run_names_each_retired_checkout_in_its_own_block() {
        let scopes = vec![
            DeadScope::new("/w/gone", true, &retired("gone-web-1"), None),
            DeadScope::new("/w/also-gone", true, &retired("also-web-1"), None),
        ];
        let text = render_dead_retirement(&scopes, &[]);
        let blocks = text.split("\n\n").collect::<Vec<_>>();
        assert_eq!(blocks.len(), 2, "{text}");
        assert!(blocks[0].contains("checkout: /w/gone"), "{text}");
        assert!(blocks[0].contains("removed container gone-web-1"), "{text}");
        assert!(blocks[1].contains("checkout: /w/also-gone"), "{text}");
        assert!(blocks[1].contains("removed container also-web-1"), "{text}");
        assert_human(&text);
    }

    #[test]
    fn a_human_run_keeps_its_json_scopes_schema_unchanged() {
        let scope = DeadScope::new("/w/gone", true, &retired("gone-web-1"), None);
        assert_eq!(scope.json["checkout"], "/w/gone");
        assert_eq!(scope.json["ok"], true);
        assert_eq!(scope.json["report"]["schema"], "effigy.container.retire.v1");
        assert_eq!(scope.json["report"]["removed"][0]["name"], "gone-web-1");
        assert_eq!(scope.json.get("error"), None);
    }

    #[test]
    fn a_human_run_reports_a_gateway_release_error_on_its_checkout() {
        let scope = DeadScope::new(
            "/w/gone",
            false,
            &retired("gone-web-1"),
            Some("gateway is not running"),
        );
        let text = render_dead_retirement(std::slice::from_ref(&scope), &[]);
        assert!(
            text.contains(
                "[error] gateway routes for /w/gone were not released: gateway is not running"
            ),
            "{text}"
        );
        assert!(text.contains("removed container gone-web-1"), "{text}");
        assert_human(&text);
        assert_eq!(scope.json["ok"], false);
        assert_eq!(scope.json["error"], "gateway is not running");
        assert_eq!(scope.json["report"]["removed"][0]["name"], "gone-web-1");
    }

    #[test]
    fn a_human_run_warns_about_each_unreadable_checkout_label() {
        let unknown = vec![
            "relative/path: the checkout label is not an absolute path".to_owned(),
            "/a/../b: the checkout label is not an absolute path".to_owned(),
        ];
        let text = render_dead_retirement(&[], &unknown);
        // An unreadable label may name a dead checkout, so no clean summary is
        // claimed while any label could not be read.
        assert!(!text.contains(NO_DEAD_STACKS), "{text}");
        assert_eq!(
            text.split("\n\n").collect::<Vec<_>>(),
            unknown
                .iter()
                .map(|entry| format!("[warn] skipped unreadable checkout label: {entry}"))
                .collect::<Vec<_>>(),
            "{text}"
        );
        assert_human(&text);
    }

    #[test]
    fn a_human_run_keeps_retired_blocks_and_unreadable_labels_together() {
        let scope = DeadScope::new("/w/gone", true, &retired("gone-web-1"), None);
        let unknown = vec!["relative/path: the checkout label is not an absolute path".to_owned()];
        let text = render_dead_retirement(std::slice::from_ref(&scope), &unknown);
        let blocks = text.split("\n\n").collect::<Vec<_>>();
        assert_eq!(blocks.len(), 2, "{text}");
        assert!(blocks[0].contains("removed container gone-web-1"), "{text}");
        assert!(
            blocks[1].starts_with("[warn] skipped unreadable checkout label: relative/path"),
            "{text}"
        );
        assert!(!text.contains(NO_DEAD_STACKS), "{text}");
        assert_human(&text);
    }
}
