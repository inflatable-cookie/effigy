//! Retire stacks whose checkout is gone.
//!
//! The runtime's labels alone name the checkout and scope of every resource, so
//! a deleted worktree's stack is found, retired and reported without any local
//! record. Dead means the checkout path is missing on an available mount; an
//! unreadable path or detached external volume is reported and never guessed
//! about.

use std::collections::BTreeSet;
use std::path::Path;

use effigy_runtime::data::{checkout_state, CheckoutState};

use super::*;

const DEAD_RETIRE_SCHEMA: &str = "effigy.container.retire-dead.v1";
const NO_DEAD_STACKS: &str = "[ok] no dead checkout stacks found";

const UNSCOPED_PERSISTENT_KEPT: &str =
    "persistent volume has no runtime scope token; kept by `retire --dead`";
const UNSCOPED_UNPROVEN_VOLUME_KEPT: &str =
    "volume has no runtime scope token, scoped Compose project, or explicit `com.effigy.persist=false` label; kept by `retire --dead`";
const MOVED_WORKTREE_KEPT: &str = "scope token is still live under an existing checkout path; kept";
const PATH_REAPPEARED_BEFORE_DELETE_KEPT: &str =
    "checkout path reappeared before deletion; skipped";
const PATH_REAPPEARED_BEFORE_GATEWAY: &str =
    "checkout path reappeared before gateway route release; routes kept";
const PATH_UNKNOWN_BEFORE_GATEWAY: &str =
    "checkout path became unreadable before gateway route release; routes kept";

fn path_state(label: &str) -> CheckoutState {
    checkout_state(Path::new(label))
}

/// One dead checkout's retirement in both shapes this command reports: its
/// entry in the JSON `scopes` array, and the text a person reads when `--json`
/// is absent.
struct DeadScope {
    json: serde_json::Value,
    text: String,
}

#[derive(serde::Serialize)]
struct DeadScopePayload<'a> {
    checkout: &'a str,
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a str>,
    report: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    notice: Option<&'a str>,
}

#[derive(serde::Serialize)]
struct DeadRetirementPayload<'a> {
    schema: &'static str,
    schema_version: u8,
    scopes: Vec<&'a serde_json::Value>,
    unknown: &'a [String],
}

impl DeadScope {
    fn new(
        checkout: &str,
        ok: bool,
        outcome: &RetireOutcome,
        gateway_error: Option<&str>,
        notice: Option<&str>,
    ) -> Self {
        let report = retire_report(Some(checkout), outcome);
        let mut text = report.success_text;
        if let Some(notice) = notice {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&format!("[info] {checkout}: {notice}"));
        }
        if let Some(error) = gateway_error {
            text.push_str(&format!(
                "\n[error] gateway routes for {checkout} were not released: {error}"
            ));
        }
        let json = serde_json::to_value(DeadScopePayload {
            checkout,
            ok: gateway_error.is_none() && ok,
            error: gateway_error,
            report: report.json,
            notice,
        })
        .expect("dead scope serializes");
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

/// Filter a dead group's resources against `--dead` safety guards:
/// - A resource whose scope token (or project via a live scope token) still
///   appears under a present or unknown checkout path is live (a moved
///   worktree keeps its token).
/// - A volume without its own scope token needs either an explicit disposable
///   label or a Compose project scoped to a token on the group's resources.
fn partition_dead_group_resources(
    inventory: &Inventory,
    group: &Group,
    live_tokens: &BTreeSet<String>,
    live_projects: &BTreeSet<String>,
) -> (Vec<OwnedResource>, Vec<KeptResource>) {
    let mut to_retire = Vec::new();
    let mut kept = Vec::new();
    for resource in &group.resources {
        let resource_token = group.resource_scopes.get(resource);
        let token_is_live = resource_token.is_some_and(|token| live_tokens.contains(token));
        let project_is_live = resource_token.is_none()
            && group
                .resource_projects
                .get(resource)
                .is_some_and(|project| live_projects.contains(project));
        if token_is_live || project_is_live {
            kept.push(KeptResource {
                resource: resource.clone(),
                reason: MOVED_WORKTREE_KEPT,
            });
            continue;
        }
        if resource.kind == ResourceKind::Volume
            && resource_token.is_none()
            && !inventory.volume_labels.get(resource).is_some_and(|labels| {
                labels.explicitly_disposable
                    || labels
                        .compose_project
                        .as_deref()
                        .is_some_and(|project| project_has_scope(project, &group.scopes))
            })
        {
            kept.push(KeptResource {
                resource: resource.clone(),
                reason: if resource.persist {
                    UNSCOPED_PERSISTENT_KEPT
                } else {
                    UNSCOPED_UNPROVEN_VOLUME_KEPT
                },
            });
            continue;
        }
        to_retire.push(resource.clone());
    }
    (to_retire, kept)
}

fn live_scope_tokens_and_projects(
    inventory: &Inventory,
    check_path: &mut dyn FnMut(&str) -> CheckoutState,
) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut live_tokens = BTreeSet::new();
    let mut live_projects = BTreeSet::new();
    for entry in &inventory.labelled {
        let Some(token) = entry.scope_token() else {
            continue;
        };
        if !matches!(check_path(&entry.checkout), CheckoutState::Missing) {
            live_tokens.insert(token.to_owned());
            if let Some(project) = &entry.project {
                live_projects.insert(project.clone());
            }
        }
    }
    (live_tokens, live_projects)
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
    run_with_ops(
        &inventory,
        keep_data,
        yes,
        output_json,
        &mut path_state,
        &mut |resources, keep_data, anonymous| {
            retire_resources(&caller, resources, keep_data, anonymous)
        },
        &mut |inv, outcome| return_retired_leases(inv, outcome),
        &mut release_gateway,
    )
}

type RetireResourcesFn<'a> = &'a mut dyn FnMut(
    &[OwnedResource],
    bool,
    RetireAnonymous<'_>,
) -> Result<RetireOutcome, RunnerError>;
type GatewayReleaseFn<'a> = &'a mut dyn FnMut(&str) -> Result<GatewayRelease, RunnerError>;

#[allow(clippy::too_many_arguments)]
fn run_with_ops(
    inventory: &Inventory,
    keep_data: bool,
    yes: bool,
    output_json: bool,
    check_path: &mut dyn FnMut(&str) -> CheckoutState,
    retire_fn: RetireResourcesFn<'_>,
    return_leases_fn: &mut dyn FnMut(&Inventory, &RetireOutcome),
    release_gateway_fn: GatewayReleaseFn<'_>,
) -> Result<String, RunnerError> {
    let (live_tokens, live_projects) = live_scope_tokens_and_projects(inventory, check_path);
    let mut dead = Vec::new();
    let mut unknown = Vec::new();
    for group in inventory.groups() {
        match check_path(&group.checkout) {
            CheckoutState::Missing => dead.push(group),
            CheckoutState::Present => {}
            CheckoutState::Unknown(reason) => unknown.push(format!("{}: {reason}", group.checkout)),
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
        // Re-check immediately before deleting this group: a new worktree may
        // have been created at the same path since listing.
        match check_path(&group.checkout) {
            CheckoutState::Present => {
                let mut outcome = RetireOutcome::default();
                for resource in &group.resources {
                    outcome.kept.push(KeptResource {
                        resource: resource.clone(),
                        reason: PATH_REAPPEARED_BEFORE_DELETE_KEPT,
                    });
                }
                scopes.push(DeadScope::new(
                    &group.checkout,
                    true,
                    &outcome,
                    None,
                    Some(PATH_REAPPEARED_BEFORE_DELETE_KEPT),
                ));
                continue;
            }
            CheckoutState::Unknown(reason) => {
                unknown.push(format!("{}: {reason}", group.checkout));
                continue;
            }
            CheckoutState::Missing => {}
        }

        let (to_retire, mut guard_kept) =
            partition_dead_group_resources(inventory, &group, &live_tokens, &live_projects);
        let mut outcome = if to_retire.is_empty() {
            RetireOutcome::default()
        } else {
            let anonymous = if keep_data {
                RetireAnonymous::Uniform(AnonymousVolumes::Keep)
            } else {
                RetireAnonymous::ScopedOnly(&group.resource_scopes)
            };
            retire_fn(&to_retire, keep_data, anonymous)?
        };
        return_leases_fn(inventory, &outcome);
        outcome.kept.splice(0..0, guard_kept.drain(..));
        outcome
            .kept
            .extend(inventory.unlabelled_kept(&group.projects));
        outcome.kept.extend(
            group
                .unproven_compact_volumes
                .iter()
                .map(|resource| KeptResource {
                    resource: resource.clone(),
                    reason: UNPROVEN_COMPACT_KEPT,
                }),
        );

        // Re-check immediately before releasing gateway routes: routes are
        // keyed by path, so a new worktree at this path must keep its routes.
        match check_path(&group.checkout) {
            CheckoutState::Present => {
                let ok = outcome.ok();
                for failure in &outcome.failed {
                    human = human.evidence(&failure.error);
                }
                failed |= !ok;
                scopes.push(DeadScope::new(
                    &group.checkout,
                    ok,
                    &outcome,
                    None,
                    Some(PATH_REAPPEARED_BEFORE_GATEWAY),
                ));
                continue;
            }
            CheckoutState::Unknown(reason) => {
                unknown.push(format!("{}: {reason}", group.checkout));
                let ok = outcome.ok();
                for failure in &outcome.failed {
                    human = human.evidence(&failure.error);
                }
                failed |= !ok;
                scopes.push(DeadScope::new(
                    &group.checkout,
                    ok,
                    &outcome,
                    None,
                    Some(PATH_UNKNOWN_BEFORE_GATEWAY),
                ));
                continue;
            }
            CheckoutState::Missing => {}
        }

        let release = release_gateway_fn(&group.checkout);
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
                    None,
                ));
                continue;
            }
        }
        let ok = outcome.ok();
        for failure in &outcome.failed {
            human = human.evidence(&failure.error);
        }
        failed |= !ok;
        scopes.push(DeadScope::new(&group.checkout, ok, &outcome, None, None));
    }
    let value = serde_json::to_value(DeadRetirementPayload {
        schema: DEAD_RETIRE_SCHEMA,
        schema_version: 2,
        scopes: scopes.iter().map(|scope| &scope.json).collect(),
        unknown: &unknown,
    })
    .expect("dead retirement serializes");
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
            CheckoutState::Present
        ));
        assert!(matches!(
            path_state(&temp.path().join("gone").display().to_string()),
            CheckoutState::Missing
        ));
    }

    #[test]
    fn a_relative_or_unnormalised_label_is_unknown() {
        assert!(matches!(
            path_state("relative/path"),
            CheckoutState::Unknown(_)
        ));
        assert!(matches!(path_state("/a/../b"), CheckoutState::Unknown(_)));
        assert!(matches!(path_state(""), CheckoutState::Unknown(_)));
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_path_under_an_unmounted_conventional_volume_is_unknown() {
        assert!(matches!(
            path_state("/Volumes/effigy-definitely-unmounted-drive-1420/checkout"),
            CheckoutState::Unknown(_)
        ));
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
            DeadScope::new("/w/gone", true, &retired("gone-web-1"), None, None),
            DeadScope::new("/w/also-gone", true, &retired("also-web-1"), None, None),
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
        let scope = DeadScope::new("/w/gone", true, &retired("gone-web-1"), None, None);
        assert_eq!(scope.json["checkout"], "/w/gone");
        assert_eq!(scope.json["ok"], true);
        assert_eq!(scope.json["report"]["schema"], "effigy.container.retire.v1");
        assert_eq!(scope.json["report"]["removed"][0]["name"], "gone-web-1");
        assert_eq!(scope.json.get("error"), None);
    }

    #[test]
    fn dead_scope_json_preserves_optional_fields() {
        let outcome = retired("gone-web-1");
        let report = retire_report(Some("/w/gone"), &outcome).json;
        for (error, notice) in [(None, None), (Some("gateway failed"), Some("kept"))] {
            let scope = DeadScope::new("/w/gone", true, &outcome, error, notice);
            let expected = if error.is_some() {
                serde_json::json!({"checkout": "/w/gone", "ok": false, "error": "gateway failed", "notice": "kept", "report": report})
            } else {
                serde_json::json!({"checkout": "/w/gone", "ok": true, "report": report})
            };
            assert_eq!(scope.json, expected);
        }
    }

    #[test]
    fn a_human_run_reports_a_gateway_release_error_on_its_checkout() {
        let scope = DeadScope::new(
            "/w/gone",
            false,
            &retired("gone-web-1"),
            Some("gateway is not running"),
            None,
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
        let scope = DeadScope::new("/w/gone", true, &retired("gone-web-1"), None, None);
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

    fn labelled_entry(
        checkout: &str,
        scope: Option<&str>,
        project: &str,
        kind: ResourceKind,
        name: &str,
        persist: bool,
    ) -> Labelled {
        Labelled {
            checkout: checkout.to_owned(),
            scope: scope.map(str::to_owned),
            project: Some(project.to_owned()),
            resource: OwnedResource {
                kind,
                name: name.to_owned(),
                profile: "effigy".to_owned(),
                persist,
            },
        }
    }

    #[test]
    fn dead_retire_keeps_persistent_volumes_without_scope_token_and_removes_scoped_ones() {
        let inventory = Inventory {
            labelled: vec![
                labelled_entry(
                    "/w/primary-gone",
                    None,
                    "app-primary",
                    ResourceKind::Container,
                    "primary-web-1",
                    false,
                ),
                labelled_entry(
                    "/w/primary-gone",
                    None,
                    "app-primary",
                    ResourceKind::Volume,
                    "app-primary-db-data",
                    true,
                ),
                labelled_entry(
                    "/w/wt-gone",
                    Some("aaaa"),
                    "app-wt-aaaa",
                    ResourceKind::Volume,
                    "app-wt-aaaa-db-data",
                    true,
                ),
            ],
            unlabelled: Vec::new(),
            ..Inventory::default()
        };
        let mut retired_names = Vec::new();
        let output = run_with_ops(
            &inventory,
            false,
            true,
            true,
            &mut |_| CheckoutState::Missing,
            &mut |resources, _, _| {
                retired_names.extend(resources.iter().map(|r| r.name.clone()));
                Ok(RetireOutcome {
                    removed: resources.to_vec(),
                    ..RetireOutcome::default()
                })
            },
            &mut |_, _| {},
            &mut |_| Ok(GatewayRelease::default()),
        )
        .expect("dead retire succeeds");
        assert!(
            !retired_names.contains(&"app-primary-db-data".to_owned()),
            "unscoped persistent volume must never be removed: {retired_names:?}"
        );
        assert!(
            retired_names.contains(&"app-wt-aaaa-db-data".to_owned()),
            "scoped persistent volume must be removed: {retired_names:?}"
        );
        let json: serde_json::Value = serde_json::from_str(&output).expect("json");
        let primary = json["scopes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|scope| scope["checkout"] == "/w/primary-gone")
            .expect("primary scope");
        assert_eq!(primary["report"]["kept"][0]["name"], "app-primary-db-data");
        assert_eq!(
            primary["report"]["kept"][0]["reason"],
            UNSCOPED_PERSISTENT_KEPT
        );
    }

    #[test]
    fn dead_retire_skips_group_when_path_reappears_before_deletion() {
        let inventory = Inventory {
            labelled: vec![labelled_entry(
                "/w/recreated",
                Some("aaaa"),
                "app-wt-aaaa",
                ResourceKind::Container,
                "wt-web-1",
                false,
            )],
            unlabelled: Vec::new(),
            ..Inventory::default()
        };
        let mut checks = 0usize;
        let mut retired_calls = 0usize;
        let mut gateway_calls = 0usize;
        let output = run_with_ops(
            &inventory,
            false,
            true,
            true,
            &mut |_| {
                checks += 1;
                // Call 1: live_scope_tokens_and_projects -> Missing
                // Call 2: initial group classification -> Missing
                // Call 3: pre-delete re-check -> Present!
                if checks <= 2 {
                    CheckoutState::Missing
                } else {
                    CheckoutState::Present
                }
            },
            &mut |_, _, _| {
                retired_calls += 1;
                Ok(RetireOutcome::default())
            },
            &mut |_, _| {},
            &mut |_| {
                gateway_calls += 1;
                Ok(GatewayRelease::default())
            },
        )
        .expect("dead retire succeeds");
        assert_eq!(
            retired_calls, 0,
            "deletion must be skipped when path reappears"
        );
        assert_eq!(
            gateway_calls, 0,
            "gateway release must be skipped when path reappears"
        );
        let json: serde_json::Value = serde_json::from_str(&output).expect("json");
        assert_eq!(json["scopes"][0]["report"]["kept"][0]["name"], "wt-web-1");
        assert_eq!(
            json["scopes"][0]["notice"],
            PATH_REAPPEARED_BEFORE_DELETE_KEPT
        );
    }

    #[test]
    fn dead_retire_keeps_gateway_routes_when_path_reappears_after_deletion() {
        let inventory = Inventory {
            labelled: vec![labelled_entry(
                "/w/recreated",
                Some("aaaa"),
                "app-wt-aaaa",
                ResourceKind::Container,
                "wt-web-1",
                false,
            )],
            unlabelled: Vec::new(),
            ..Inventory::default()
        };
        let mut checks = 0usize;
        let mut retired_calls = 0usize;
        let mut gateway_calls = 0usize;
        let output = run_with_ops(
            &inventory,
            false,
            true,
            true,
            &mut |_| {
                checks += 1;
                // Call 1: live_scope_tokens_and_projects -> Missing
                // Call 2: initial group classification -> Missing
                // Call 3: pre-delete re-check -> Missing
                // Call 4: pre-gateway re-check -> Present!
                if checks <= 3 {
                    CheckoutState::Missing
                } else {
                    CheckoutState::Present
                }
            },
            &mut |resources, _, _| {
                retired_calls += 1;
                Ok(RetireOutcome {
                    removed: resources.to_vec(),
                    ..RetireOutcome::default()
                })
            },
            &mut |_, _| {},
            &mut |_| {
                gateway_calls += 1;
                Ok(GatewayRelease::default())
            },
        )
        .expect("dead retire succeeds");
        assert_eq!(retired_calls, 1);
        assert_eq!(
            gateway_calls, 0,
            "gateway routes must be kept when path reappears before route release"
        );
        let json: serde_json::Value = serde_json::from_str(&output).expect("json");
        assert_eq!(json["scopes"][0]["notice"], PATH_REAPPEARED_BEFORE_GATEWAY);
    }

    #[test]
    fn dead_retire_keeps_moved_worktree_volumes_whose_scope_token_is_live_elsewhere() {
        let inventory = Inventory {
            labelled: vec![
                // Old path (missing) carries moved token `moved111`
                labelled_entry(
                    "/w/old-location",
                    Some("moved111"),
                    "app-wt-moved111",
                    ResourceKind::Volume,
                    "app-wt-moved111-db-data",
                    true,
                ),
                // New path (present) carries the same token `moved111`
                labelled_entry(
                    "/w/new-location",
                    Some("moved111"),
                    "app-wt-moved111",
                    ResourceKind::Container,
                    "moved-web-1",
                    false,
                ),
            ],
            unlabelled: Vec::new(),
            ..Inventory::default()
        };
        let mut retired_names = Vec::new();
        let output = run_with_ops(
            &inventory,
            false,
            true,
            true,
            &mut |path| {
                if path == "/w/new-location" {
                    CheckoutState::Present
                } else {
                    CheckoutState::Missing
                }
            },
            &mut |resources, _, _| {
                retired_names.extend(resources.iter().map(|r| r.name.clone()));
                Ok(RetireOutcome {
                    removed: resources.to_vec(),
                    ..RetireOutcome::default()
                })
            },
            &mut |_, _| {},
            &mut |_| Ok(GatewayRelease::default()),
        )
        .expect("dead retire succeeds");
        assert!(
            retired_names.is_empty(),
            "moved worktree volumes must not be deleted: {retired_names:?}"
        );
        let json: serde_json::Value = serde_json::from_str(&output).expect("json");
        assert_eq!(
            json["scopes"][0]["report"]["kept"][0]["name"],
            "app-wt-moved111-db-data"
        );
        assert_eq!(
            json["scopes"][0]["report"]["kept"][0]["reason"],
            MOVED_WORKTREE_KEPT
        );
    }
}
