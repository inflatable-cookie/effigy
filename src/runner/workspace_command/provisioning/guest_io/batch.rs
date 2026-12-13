//! Read and commit a publication on the verified full container ID.

use super::{
    guest_failure, parse_container_identity, stage_host_bytes, ComposeWorkspaceGuest, GuestCommand,
    WorkspaceGuestFailure, GUEST_IDENTITY_SCRIPT,
};
use crate::runner::workspace_client::context::{
    binary_path, snapshot_path, CONTEXT_CURRENT_PATH, CONTEXT_ROOT, HOST_REPREPARE_COMMAND,
    MAX_CONTEXT_BYTES,
};
use crate::runner::workspace_client::guest_publication::{identity_changed, PublicationSource};
pub(super) use crate::runner::workspace_client::guest_publication::{
    GuestPublication, GuestPublicationState,
};
use crate::runner::RunnerError;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use effigy_core::shell::shell_quote;
use std::collections::BTreeSet;
use std::fmt::Write as _;

const PUBLICATION_SHELL: &str = include_str!("publication.sh");

impl ComposeWorkspaceGuest<'_> {
    pub(super) fn inspect_batch(
        &mut self,
        binary_digest: &str,
        snapshots: &[(String, Vec<u8>)],
    ) -> Result<GuestPublicationState, RunnerError> {
        let mut script = format!(
            "# inspect workspace publication\n{PUBLICATION_SHELL}\n{GUEST_IDENTITY_SCRIPT}\ncurrent={}\ncontext_root={}\nobserve_digest {}\n",
            shell_quote(CONTEXT_CURRENT_PATH),
            shell_quote(CONTEXT_ROOT),
            shell_quote(&binary_path(binary_digest)),
        );
        for (digest, _) in snapshots {
            writeln!(
                script,
                "observe_digest {}",
                shell_quote(&snapshot_path(digest))
            )
            .unwrap();
        }
        writeln!(
            script,
            r#"generation=$(current_generation)
printf 'generation=%s\n' "$generation"
for dir in "$context_root"/[0-9]*; do
    if exists "$dir"; then printf 'occupied=%s\n' "${{dir##*/}}"; fi
done
body="$context_root/$generation/context.json"
if [ "$generation" != 0 ] && exists "$body"; then
    check_tree "${{body%/*}}"
    regular_file "$body"
    printf 'body=P\n'
    head -c {} -- "$body"
else
    printf 'body=A\n'
fi"#,
            MAX_CONTEXT_BYTES + 1,
        )
        .unwrap();
        let output = self.run_script(&script, true)?;
        if !output.status.success() {
            return Err(publication_failure(
                "inspecting workspace publication",
                &output.stderr,
            ));
        }
        parse_inspection(&output.stdout, self.target_id(), snapshots.len())
    }

    pub(super) fn commit_batch(
        &mut self,
        publication: &GuestPublication<'_>,
    ) -> Result<(), RunnerError> {
        if !matches!(self.command, GuestCommand::Unbounded { .. }) {
            return Err(RunnerError::task_invocation(
                "a bounded workspace verification cannot publish a guest",
            ));
        }
        if !self
            .target_id()
            .eq_ignore_ascii_case(&publication.container.container_id)
        {
            return Err(identity_changed());
        }
        let artifact = publication
            .objects
            .iter()
            .find_map(|object| match object.source {
                Some(PublicationSource::Artifact(path)) => Some(path),
                _ => None,
            });
        let copy_stage = artifact.map(|_| copy_stage_path()).transpose()?;
        let script =
            stage_host_bytes(render_commit(publication, copy_stage.as_deref()).as_bytes())?;
        if let (Some(artifact), Some(staging)) = (artifact, copy_stage.as_deref()) {
            self.stage(artifact, staging)?;
        }
        // Feed the script via stdin to avoid per-argument size limits for
        // rendered source closures. This is the same exec on both backends.
        let output = self.run_script_with_input(
            "exec sh -s # commit workspace publication",
            true,
            Some(script.path()),
        )?;
        if !output.status.success() || output.stdout != b"published\n" {
            return Err(publication_failure(
                "committing workspace publication",
                &output.stderr,
            ));
        }
        Ok(())
    }
}

fn copy_stage_path() -> Result<String, RunnerError> {
    let mut nonce = [0; 16];
    getrandom::fill(&mut nonce).map_err(|error| {
        RunnerError::task_invocation(format!(
            "cannot name a workspace publication stage: {error}"
        ))
    })?;
    Ok(format!(
        "/run/.effigy-publication-{:032x}",
        u128::from_ne_bytes(nonce)
    ))
}

fn publication_failure(operation: &'static str, stderr: &[u8]) -> RunnerError {
    guest_failure(
        operation,
        WorkspaceGuestFailure::Unavailable,
        format!(
            "{operation} failed: {}; run `{HOST_REPREPARE_COMMAND}` on the host",
            String::from_utf8_lossy(stderr).trim(),
        ),
    )
}

fn parse_inspection(
    stdout: &[u8],
    target_id: &str,
    snapshot_count: usize,
) -> Result<GuestPublicationState, RunnerError> {
    let malformed = || RunnerError::task_invocation("invalid workspace publication inspection");
    let marker = b"\nbody=";
    let split = stdout
        .windows(marker.len())
        .position(|bytes| bytes == marker)
        .ok_or_else(malformed)?;
    let header = std::str::from_utf8(&stdout[..split]).map_err(|_| malformed())?;
    let current_body = match &stdout[split + marker.len()..] {
        b"A\n" => None,
        [b'P', b'\n', bytes @ ..] if bytes.len() <= MAX_CONTEXT_BYTES => Some(bytes.to_vec()),
        _ => return Err(malformed()),
    };
    let mut digests = header
        .lines()
        .filter_map(|line| line.strip_prefix("digest="));
    let mut digest = || match digests.next() {
        Some("-") => Ok(None),
        Some(hex) if hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()) => {
            Ok(Some(hex.to_ascii_lowercase()))
        }
        _ => Err(malformed()),
    };
    let binary_digest = digest()?;
    let snapshot_digests = (0..snapshot_count)
        .map(|_| digest())
        .collect::<Result<_, _>>()?;
    if digests.next().is_some() {
        return Err(malformed());
    }
    let current = header
        .lines()
        .find_map(|line| line.strip_prefix("generation="))
        .and_then(|number| number.parse::<u64>().ok())
        .ok_or_else(malformed)?;
    let occupied = header
        .lines()
        .filter_map(|line| line.strip_prefix("occupied=")?.parse::<u64>().ok())
        .collect::<BTreeSet<_>>();
    let mut next_generation = current.checked_add(1);
    while let Some(candidate) = next_generation {
        if !occupied.contains(&candidate) {
            break;
        }
        next_generation = candidate.checked_add(1);
    }
    Ok(GuestPublicationState {
        container: parse_container_identity(header, target_id)?,
        binary_digest,
        snapshot_digests,
        current: (current != 0).then_some(current),
        current_body,
        next_generation,
    })
}

fn render_commit(publication: &GuestPublication<'_>, copy_stage: Option<&str>) -> String {
    let mut script = format!(
        "publish() {{\n{PUBLICATION_SHELL}\nobserve_identity() {{\n{GUEST_IDENTITY_SCRIPT}\n}}\ncurrent={}\ncopy_stage={}\nobject_stage=\n",
        shell_quote(CONTEXT_CURRENT_PATH),
        shell_quote(copy_stage.unwrap_or_default()),
    );
    for index in 0..publication.selectors.len() {
        writeln!(script, "selector_{index}=").unwrap();
    }
    script.push_str("cleanup() {\nrm -f -- \"$object_stage\" \"$copy_stage\"\n");
    for index in 0..publication.selectors.len() {
        writeln!(
            script,
            "if [ -n \"$selector_{index}\" ]; then rm -rf -- \"$selector_{index}\"; fi"
        )
        .unwrap();
    }
    script.push_str("}\ntrap cleanup EXIT\n");

    for object in &publication.objects {
        let source = match object.source {
            Some(PublicationSource::Artifact(_)) => "copy",
            Some(PublicationSource::Bytes(_)) => "bytes",
            None => "existing",
        };
        write!(
            script,
            "publish_object {} {} {:o} {source}",
            shell_quote(&object.path),
            shell_quote(
                object
                    .digest
                    .strip_prefix("sha256:")
                    .expect("publication uses SHA-256")
            ),
            object.mode,
        )
        .unwrap();
        if let Some(PublicationSource::Bytes(bytes)) = object.source {
            script.push_str(" <<'EFFIGY_PUBLICATION_BYTES'\n");
            // Multiples of three preserve the base64 stream across chunks.
            for chunk in bytes.chunks(3072) {
                writeln!(script, "{}", STANDARD.encode(chunk)).unwrap();
            }
            script.push_str("EFFIGY_PUBLICATION_BYTES");
        }
        script.push('\n');
    }
    for (index, selector) in publication.selectors.iter().enumerate() {
        writeln!(
            script,
            "selector_{index}=$(selector_stage {})",
            shell_quote(selector.path)
        )
        .unwrap();
        if selector.symlink {
            writeln!(
                script,
                "ln -s -- {} \"$selector_{index}/value\"",
                shell_quote(selector.value)
            )
            .unwrap();
        } else {
            writeln!(
                script,
                "printf '%s\\n' {} > \"$selector_{index}/value\"",
                shell_quote(selector.value)
            )
            .unwrap();
        }
    }

    let identity = publication.container;
    let expected = format!(
        "boot={}\nplatform={}\nlibc={}",
        identity.vm_boot_id, identity.platform, identity.libc
    );
    writeln!(
        script,
        "observed=$(observe_identity)\n[ \"$observed\" = {} ] || refuse 'workspace identity changed during publication'\n\
         generation=$(current_generation)\n[ \"$generation\" = {} ] || refuse 'workspace context changed during publication'",
        shell_quote(&expected),
        publication.previous_generation.unwrap_or(0),
    ).unwrap();

    // Each rename is atomic. The context is the commit marker readers use to
    // select the complete immutable generation. All validation precedes renames.
    for (index, selector) in publication.selectors.iter().enumerate() {
        writeln!(
            script,
            "mv -Tf -- \"$selector_{index}/value\" {}",
            shell_quote(selector.path)
        )
        .unwrap();
    }
    // The shell must parse the entire transaction before it can execute it.
    script.push_str("printf 'published\\n'\n}\npublish\n");
    script
}

#[cfg(test)]
mod provisioning_guest_tests {
    use super::*;

    const ID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const IDENTITY: &str = "boot=boot-a\nplatform=x86_64\nlibc=gnu\n";

    #[test]
    fn inspection_refuses_invalid_framing_and_digest_counts() {
        let valid = format!("{IDENTITY}digest=-\ndigest=-\ngeneration=1\n");
        let over_budget = format!("{valid}body=P\n{}", "x".repeat(MAX_CONTEXT_BYTES + 1));
        let cases = [
            (format!("{valid}body=A\nextra"), 1),
            (format!("{valid}body=unknown\n"), 1),
            (over_budget, 1),
            (format!("{valid}body=A\n"), 0),
            (format!("{valid}body=A\n"), 2),
        ];
        for (reply, snapshots) in cases {
            let result = parse_inspection(reply.as_bytes(), ID, snapshots);
            assert!(matches!(result, Err(RunnerError::TaskInvocation(_))));
        }
    }

    #[test]
    fn inspection_reports_when_the_current_generation_cannot_advance() {
        let reply = format!("{IDENTITY}digest=-\ngeneration={}\nbody=A\n", u64::MAX);
        let state = parse_inspection(reply.as_bytes(), ID, 0).unwrap();
        assert_eq!(state.current, Some(u64::MAX));
        assert_eq!(state.next_generation, None);
    }

    #[test]
    fn bounded_guest_refuses_publication_before_transport() {
        use crate::runner::exec_command::BoundedCommandBudget;
        use std::path::{Path, PathBuf};
        use std::time::{Duration, Instant};

        let root = Path::new("/");
        let policy = crate::runner::test_support::effective_container_policy(
            "dev",
            "dev",
            "app",
            PathBuf::from("/unused-compose.yml"),
        );
        let now = Instant::now();
        let mut budget = BoundedCommandBudget::new(now, now + Duration::from_secs(1), 4096, 4096);
        let mut guest = ComposeWorkspaceGuest::bounded(root, &policy, ID, &mut budget);
        let container = parse_container_identity(IDENTITY, ID).unwrap();
        let error = guest
            .commit_batch(&GuestPublication {
                container: &container,
                previous_generation: None,
                objects: Vec::new(),
                selectors: Vec::new(),
            })
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "a bounded workspace verification cannot publish a guest"
        );
    }
}
