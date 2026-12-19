//! `--identity` selection (contract 054 §5): scope a resolved pipeline to the
//! named identities.
//!
//! A selection releases whole trains. Anything two identities release through —
//! a `follows` link, a changelog, a sync file — puts both in the selection or
//! neither, so a scoped Run never rewrites what an unselected identity owns.
//! An artifact or target named after an identity belongs to it; every other one
//! serves each selection.

use std::collections::BTreeSet;

use crate::pipeline::{primary_changelog_path, IdentityKind, ReleasePipeline, ResolvedIdentity};
use crate::{ReleaseError, TargetKind};

/// Whether two `--identity` lists name the same identities.
pub fn same_identity_selection(left: &[String], right: &[String]) -> bool {
    names(left) == names(right)
}

fn names(selection: &[String]) -> BTreeSet<&str> {
    selection.iter().map(|name| name.trim()).collect()
}

fn refused(message: String) -> ReleaseError {
    ReleaseError::TaskInvocation(message)
}

pub(crate) fn select_identities(
    mut pipeline: ReleasePipeline,
    selection: &[String],
) -> Result<ReleasePipeline, ReleaseError> {
    if selection.is_empty() {
        return Ok(pipeline);
    }
    let selected = names(selection);
    let declared = pipeline
        .identities
        .iter()
        .map(|identity| identity.name.as_str())
        .collect::<Vec<_>>();
    let unknown = selected
        .iter()
        .filter(|name| !declared.contains(name))
        .map(|name| format!("`{name}`"))
        .collect::<Vec<_>>();
    if !unknown.is_empty() {
        let shape = if pipeline.single_identity_shorthand {
            "this release is the single-identity shorthand, whose identity is"
        } else {
            "the declared identities are"
        };
        return Err(refused(format!(
            "`--identity` names {}, which is not a release identity; {shape} {}",
            unknown.join(", "),
            declared.join(", ")
        )));
    }

    let identities = &pipeline.identities;
    for identity in identities {
        let Some(leader) = identity.follows.as_deref() else {
            continue;
        };
        if selected.contains(identity.name.as_str()) != selected.contains(leader) {
            return Err(refused(format!(
                "`--identity` splits a `follows` group: `{}` follows `{leader}`, so they release together; select both or neither",
                identity.name
            )));
        }
    }
    reject_split(identities, &selected, |first, second| {
        let path = first.changelog_path.as_ref()?;
        (second.changelog_path.as_ref() == Some(path)).then(|| {
            format!(
                "share the changelog {}, so releasing one would consume the other's notes; select both, or give each identity its own `changelog`",
                path.display()
            )
        })
    })?;
    reject_split(identities, &selected, |first, second| {
        let shared = first.sync_files.iter().find(|sync| {
            second
                .sync_files
                .iter()
                .any(|other| other.path == sync.path)
        })?;
        Some(format!(
            "both write the sync file {}; select both, or list it only under the `sync-files` of the identity that owns it",
            shared.path.display()
        ))
    })?;

    let unselected = identities
        .iter()
        .filter(|identity| !selected.contains(identity.name.as_str()))
        .map(|identity| identity.name.clone())
        .collect::<BTreeSet<_>>();
    pipeline
        .identities
        .retain(|identity| !unselected.contains(&identity.name));
    pipeline.selected_identities = pipeline
        .identities
        .iter()
        .map(|identity| identity.name.clone())
        .collect();
    pipeline
        .artifacts
        .retain(|artifact| !unselected.contains(&artifact.name));
    // A `tag` target has nothing to tag without a `semver` identity.
    let tags = pipeline
        .identities
        .iter()
        .any(|identity| identity.kind == IdentityKind::Semver);
    pipeline.targets.retain(|target| {
        !unselected.contains(&target.name) && (tags || target.kind != TargetKind::Tag)
    });
    let written = pipeline
        .identities
        .iter()
        .flat_map(|identity| identity.sync_files.iter().map(|sync| sync.path.clone()))
        .collect::<BTreeSet<_>>();
    pipeline
        .sync_files
        .retain(|sync| written.contains(&sync.path));
    pipeline.changelog_path =
        primary_changelog_path(&pipeline.identities, &pipeline.changelog_path);
    Ok(pipeline)
}

/// Refuse a selection that takes one of two identities `shared` ties together.
fn reject_split(
    identities: &[ResolvedIdentity],
    selected: &BTreeSet<&str>,
    shared: impl Fn(&ResolvedIdentity, &ResolvedIdentity) -> Option<String>,
) -> Result<(), ReleaseError> {
    for inside in identities
        .iter()
        .filter(|identity| selected.contains(identity.name.as_str()))
    {
        for outside in identities
            .iter()
            .filter(|identity| !selected.contains(identity.name.as_str()))
        {
            if let Some(reason) = shared(inside, outside) {
                return Err(refused(format!(
                    "`--identity` selects `{}` but not `{}`, and they {reason}",
                    inside.name, outside.name
                )));
            }
        }
    }
    Ok(())
}
