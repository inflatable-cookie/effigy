use super::oci::{classify_oras_output, next_action, OciOperation};
use super::{
    default_local_artifact_root, parse_oras_descriptor, parse_oras_pull_files,
    sanitize_process_output, stage_local_artifact, stage_oci_artifact, ArtifactKind,
    ArtifactMetadata, ArtifactRefError, ArtifactSourceRef, LocalArtifactStagingRequest,
    OciArtifactDescriptor, OciArtifactError, OciArtifactRef, OciArtifactStagingRequest,
    OciFailureClass, ARTIFACT_METADATA_SCHEMA,
};
use std::fs;
use std::path::{Path, PathBuf};

fn temp_dir() -> PathBuf {
    effigy_test_support::Fixture::process_lifetime("effigy-state-artifact-")
        .expect("fixture directory")
}

#[test]
fn parses_local_sql_refs_by_extension() {
    for (name, path) in [
        ("sql", "./backups/site.sql"),
        ("sql-gz", "./backups/site.sql.gz"),
        ("dump", "/tmp/site.dump"),
    ] {
        let parsed = ArtifactSourceRef::parse(path).expect(name);
        let ArtifactSourceRef::Local(local) = parsed else {
            panic!("{name}: expected local ref");
        };
        assert_eq!(local.path(), PathBuf::from(path).as_path(), "{name}");
        assert_eq!(local.inferred_kind(), Some(ArtifactKind::SqlDump), "{name}");
    }
}

#[test]
fn parses_explicit_oci_ref() {
    let parsed = ArtifactSourceRef::parse("oci://ghcr.io/acowtancy/legacy-cbs@sha256:abc123")
        .expect("parse ref");

    let ArtifactSourceRef::Oci(oci) = parsed else {
        panic!("expected oci ref");
    };
    assert_eq!(
        oci.reference(),
        "ghcr.io/acowtancy/legacy-cbs@sha256:abc123"
    );
    assert!(oci.is_digest_pinned());
}

#[test]
fn refuses_invalid_artifact_refs() {
    for (name, value, expected) in [
        ("empty", "", ArtifactRefError::Empty),
        (
            "missing-oci",
            "oci://",
            ArtifactRefError::MissingOciReference,
        ),
        (
            "unsupported-scheme",
            "https://example.com/foo.sql",
            ArtifactRefError::UnsupportedScheme {
                value: "https://example.com/foo.sql".to_owned(),
            },
        ),
        (
            "unprefixed-registry",
            "ghcr.io/acowtancy/legacy-cbs:latest",
            ArtifactRefError::AmbiguousOciReference {
                value: "ghcr.io/acowtancy/legacy-cbs:latest".to_owned(),
            },
        ),
    ] {
        let error = ArtifactSourceRef::parse(value).expect_err(name);
        assert_eq!(error, expected, "{name}");
    }
}

#[test]
fn builds_metadata_with_schema_and_source() {
    let source = ArtifactSourceRef::parse("./backups/site.sql.gz").expect("parse ref");
    let metadata = ArtifactMetadata::new(
        ArtifactKind::SqlDump,
        &source,
        PathBuf::from(".effigy/local/artifacts/site"),
        vec![PathBuf::from(".effigy/local/artifacts/site/site.sql.gz")],
    )
    .with_digest("sha256:abc")
    .with_environment_label("uat");

    assert_eq!(metadata.schema, ARTIFACT_METADATA_SCHEMA);
    assert_eq!(metadata.kind, ArtifactKind::SqlDump);
    assert_eq!(metadata.source, "./backups/site.sql.gz");
    assert_eq!(metadata.digest.as_deref(), Some("sha256:abc"));
    assert_eq!(metadata.environment_label.as_deref(), Some("uat"));
}

#[test]
fn stages_local_sql_artifact_with_metadata() {
    let repo = temp_dir();
    let backups = repo.join("backups");
    fs::create_dir_all(&backups).expect("create backups dir");
    fs::write(backups.join("site.sql.gz"), b"compressed sql").expect("write source");

    let source = ArtifactSourceRef::parse("./backups/site.sql.gz").expect("parse ref");
    let ArtifactSourceRef::Local(local) = source else {
        panic!("expected local source");
    };
    let request =
        LocalArtifactStagingRequest::new(local, repo.clone(), default_local_artifact_root(&repo))
            .with_environment_label("uat");

    let report = stage_local_artifact(&request).expect("stage artifact");

    assert!(report
        .staged_root()
        .starts_with(repo.join(".effigy/local/artifacts")));
    assert_eq!(report.metadata.schema, ARTIFACT_METADATA_SCHEMA);
    assert_eq!(report.metadata.kind, ArtifactKind::SqlDump);
    assert_eq!(report.metadata.environment_label.as_deref(), Some("uat"));
    assert_eq!(report.metadata.primary_files.len(), 1);
    assert_eq!(
        fs::read(&report.metadata.primary_files[0]).expect("read staged payload"),
        b"compressed sql"
    );
    assert!(report.metadata_path.is_file());

    let metadata_json = fs::read_to_string(&report.metadata_path).expect("read metadata");
    assert!(metadata_json.contains("\"schema\": \"effigy.artifact.v1\""));
    assert!(metadata_json.contains("\"source\": \"./backups/site.sql.gz\""));
}

#[test]
fn uses_deterministic_staging_root_for_same_source() {
    let repo = temp_dir();
    fs::write(repo.join("seed.sql"), b"select 1;").expect("write source");

    let source = ArtifactSourceRef::parse("seed.sql").expect("parse ref");
    let ArtifactSourceRef::Local(local) = source else {
        panic!("expected local source");
    };
    let request =
        LocalArtifactStagingRequest::new(local, repo.clone(), default_local_artifact_root(&repo));

    let first = stage_local_artifact(&request).expect("first stage");
    let second = stage_local_artifact(&request).expect("second stage");

    assert_eq!(first.metadata.staged_root, second.metadata.staged_root);
    assert_eq!(first.metadata_path, second.metadata_path);
    assert_eq!(first.metadata.primary_files, second.metadata.primary_files);
}

#[test]
fn rejects_missing_local_source_file() {
    let repo = temp_dir();
    let source = ArtifactSourceRef::parse("missing.sql").expect("parse ref");
    let ArtifactSourceRef::Local(local) = source else {
        panic!("expected local source");
    };
    let request =
        LocalArtifactStagingRequest::new(local, repo.clone(), default_local_artifact_root(&repo));

    let error = stage_local_artifact(&request).expect_err("reject missing source");

    assert!(error.to_string().contains("artifact source is not a file"));
}

#[test]
fn stages_local_directory_artifact_with_relative_payload_paths() {
    let repo = temp_dir();
    let media = repo.join("media");
    fs::create_dir_all(media.join("nested")).expect("create media dir");
    fs::write(media.join("root.txt"), b"root").expect("write root");
    fs::write(media.join("nested/file.txt"), b"nested").expect("write nested");

    let source = ArtifactSourceRef::parse("media").expect("parse ref");
    let ArtifactSourceRef::Local(local) = source else {
        panic!("expected local source");
    };
    let request =
        LocalArtifactStagingRequest::new(local, repo.clone(), default_local_artifact_root(&repo))
            .with_kind(ArtifactKind::ObjectStore);

    let report = stage_local_artifact(&request).expect("stage artifact");

    assert_eq!(report.metadata.kind, ArtifactKind::ObjectStore);
    assert_eq!(report.metadata.primary_files.len(), 2);
    assert!(report.metadata.primary_files.iter().any(|path| path
        .strip_prefix(&report.metadata.staged_root)
        .expect("staged relative")
        == Path::new("nested/file.txt")));
    assert!(report.metadata.primary_files.iter().any(|path| path
        .strip_prefix(&report.metadata.staged_root)
        .expect("staged relative")
        == Path::new("root.txt")));
    assert_eq!(
        fs::read(report.metadata.staged_root.join("nested/file.txt")).expect("read staged nested"),
        b"nested"
    );
}

#[test]
fn redacts_oci_userinfo_from_reportable_ref() {
    let parsed = ArtifactSourceRef::parse("oci://token:secret@ghcr.io/acowtancy/private:latest")
        .expect("parse ref");

    let ArtifactSourceRef::Oci(oci) = parsed else {
        panic!("expected oci source");
    };

    assert_eq!(oci.redacted(), "***@ghcr.io/acowtancy/private:latest");
    assert_eq!(
        ArtifactSourceRef::Oci(oci.clone()).display_ref(),
        "oci://***@ghcr.io/acowtancy/private:latest"
    );
    let descriptor = OciArtifactDescriptor::new(&oci);
    assert_eq!(descriptor.reference, "***@ghcr.io/acowtancy/private:latest");
    let sanitized = sanitize_process_output(
        &oci,
        b"failed to pull token:secret@ghcr.io/acowtancy/private:latest: unauthorized\n",
    );
    assert!(!sanitized.contains("token:secret"), "{sanitized}");
    assert!(
        sanitized.contains("***@ghcr.io/acowtancy/private:latest"),
        "{sanitized}"
    );
}

#[test]
fn descriptor_binds_digest_from_pin_not_userinfo() {
    for (name, raw, expected_digest, expected_redacted) in [
        (
            "plain-pin",
            "oci://ghcr.io/acowtancy/private@sha256:abc123",
            Some("sha256:abc123"),
            "ghcr.io/acowtancy/private@sha256:abc123",
        ),
        (
            "userinfo-pin",
            "oci://token:secret@ghcr.io/acowtancy/private@sha256:abc123",
            Some("sha256:abc123"),
            "***@ghcr.io/acowtancy/private@sha256:abc123",
        ),
        (
            "userinfo-not-digest",
            "oci://token:secret@ghcr.io/acowtancy/private:latest",
            None,
            "***@ghcr.io/acowtancy/private:latest",
        ),
    ] {
        let parsed = ArtifactSourceRef::parse(raw).expect(name);
        let ArtifactSourceRef::Oci(oci) = parsed else {
            panic!("{name}: expected oci source");
        };
        let descriptor = OciArtifactDescriptor::new(&oci);
        assert_eq!(descriptor.digest.as_deref(), expected_digest, "{name}");
        assert_eq!(descriptor.redacted_reference, expected_redacted, "{name}");
    }
}

#[test]
fn parse_oras_descriptor_refuses_digest_mismatch_against_the_pin() {
    let parsed = ArtifactSourceRef::parse("oci://ghcr.io/acowtancy/private@sha256:abc123")
        .expect("parse ref");
    let ArtifactSourceRef::Oci(oci) = parsed else {
        panic!("expected oci source");
    };

    let error = parse_oras_descriptor(
        &oci,
        br#"{"digest":"sha256:ffffff","mediaType":"application/vnd.oci.image.manifest.v1+json"}"#,
    )
    .expect_err("mismatched pin must fail closed");

    assert!(
        error.contains("does not match digest-pinned reference `sha256:abc123`"),
        "{error}"
    );
}

#[test]
fn parse_oras_descriptor_binds_the_pin_when_oras_omits_digest() {
    let parsed = ArtifactSourceRef::parse("oci://ghcr.io/acowtancy/private@sha256:abc123")
        .expect("parse ref");
    let ArtifactSourceRef::Oci(oci) = parsed else {
        panic!("expected oci source");
    };

    let descriptor = parse_oras_descriptor(
        &oci,
        br#"{"mediaType":"application/vnd.oci.image.manifest.v1+json"}"#,
    )
    .expect("pin fills omitted digest");

    assert_eq!(descriptor.digest.as_deref(), Some("sha256:abc123"));
}

#[test]
fn stages_pulled_oci_artifact_with_same_metadata_model() {
    let repo = temp_dir();
    let pulled_root = repo.join("pulled");
    fs::create_dir_all(pulled_root.join("nested")).expect("create pulled root");
    fs::write(pulled_root.join("legacy.sql"), b"create table legacy;")
        .expect("write pulled payload");
    fs::write(pulled_root.join("nested/media.bin"), b"media").expect("write pulled nested");

    let parsed = ArtifactSourceRef::parse("oci://ghcr.io/acowtancy/legacy@sha256:abc123")
        .expect("parse ref");
    let ArtifactSourceRef::Oci(oci) = parsed else {
        panic!("expected oci source");
    };
    let request = OciArtifactStagingRequest::new(
        oci,
        pulled_root,
        default_local_artifact_root(&repo),
        vec![
            PathBuf::from("legacy.sql"),
            PathBuf::from("nested/media.bin"),
        ],
        ArtifactKind::LegacySourceSnapshot,
    )
    .with_digest("sha256:abc123")
    .with_environment_label("uat");

    let report = stage_oci_artifact(&request).expect("stage oci artifact");

    assert_eq!(report.metadata.schema, ARTIFACT_METADATA_SCHEMA);
    assert_eq!(report.metadata.kind, ArtifactKind::LegacySourceSnapshot);
    assert_eq!(
        report.metadata.source,
        "oci://ghcr.io/acowtancy/legacy@sha256:abc123"
    );
    assert_eq!(report.metadata.digest.as_deref(), Some("sha256:abc123"));
    assert_eq!(report.metadata.environment_label.as_deref(), Some("uat"));
    assert_eq!(report.metadata.primary_files.len(), 2);
    assert_eq!(
        fs::read(&report.metadata.primary_files[0]).expect("read staged payload"),
        b"create table legacy;"
    );
    assert_eq!(
        fs::read(report.metadata.staged_root.join("nested/media.bin"))
            .expect("read staged nested payload"),
        b"media"
    );
    assert!(report.metadata_path.is_file());
}

#[test]
fn stage_oci_binds_the_pin_when_digest_is_omitted() {
    let repo = temp_dir();
    let pulled_root = repo.join("pulled");
    fs::create_dir_all(&pulled_root).expect("create pulled root");
    fs::write(pulled_root.join("legacy.sql"), b"create table legacy;")
        .expect("write pulled payload");

    let parsed = ArtifactSourceRef::parse("oci://ghcr.io/acowtancy/legacy@sha256:abc123")
        .expect("parse ref");
    let ArtifactSourceRef::Oci(oci) = parsed else {
        panic!("expected oci source");
    };
    let request = OciArtifactStagingRequest::new(
        oci,
        pulled_root,
        default_local_artifact_root(&repo),
        vec![PathBuf::from("legacy.sql")],
        ArtifactKind::LegacySourceSnapshot,
    );

    let report = stage_oci_artifact(&request).expect("stage binds the pin");
    assert_eq!(report.metadata.digest.as_deref(), Some("sha256:abc123"));
}

#[test]
fn stage_oci_refuses_digest_that_does_not_match_the_pin() {
    let repo = temp_dir();
    let pulled_root = repo.join("pulled");
    fs::create_dir_all(&pulled_root).expect("create pulled root");
    fs::write(pulled_root.join("legacy.sql"), b"create table legacy;")
        .expect("write pulled payload");

    let parsed = ArtifactSourceRef::parse("oci://ghcr.io/acowtancy/legacy@sha256:abc123")
        .expect("parse ref");
    let ArtifactSourceRef::Oci(oci) = parsed else {
        panic!("expected oci source");
    };
    let request = OciArtifactStagingRequest::new(
        oci,
        pulled_root,
        default_local_artifact_root(&repo),
        vec![PathBuf::from("legacy.sql")],
        ArtifactKind::LegacySourceSnapshot,
    )
    .with_digest("sha256:ffffff");

    let error = stage_oci_artifact(&request).expect_err("mismatched pin must fail closed");
    assert_eq!(
        error.to_string(),
        "staged OCI digest `sha256:ffffff` does not match digest-pinned source `sha256:abc123`"
    );
}

#[test]
fn a_failed_restage_never_wipes_the_previously_staged_artifact() {
    let repo = temp_dir();
    let pulled_root = repo.join("pulled");
    fs::create_dir_all(&pulled_root).expect("create pulled root");
    fs::write(pulled_root.join("legacy.sql"), b"create table legacy;")
        .expect("write pulled payload");

    let parsed = ArtifactSourceRef::parse("oci://ghcr.io/acowtancy/legacy@sha256:abc123")
        .expect("parse ref");
    let ArtifactSourceRef::Oci(oci) = parsed else {
        panic!("expected oci source");
    };
    let valid = OciArtifactStagingRequest::new(
        oci.clone(),
        pulled_root.clone(),
        default_local_artifact_root(&repo),
        vec![PathBuf::from("legacy.sql")],
        ArtifactKind::LegacySourceSnapshot,
    );
    let staged = stage_oci_artifact(&valid).expect("stage the valid artifact");
    let staged_payload = staged.metadata.primary_files[0].clone();
    assert_eq!(
        fs::read(&staged_payload).expect("read staged payload"),
        b"create table legacy;"
    );

    // A digest mismatch is rejected before the staged directory is wiped.
    let mismatched = OciArtifactStagingRequest::new(
        oci.clone(),
        pulled_root.clone(),
        default_local_artifact_root(&repo),
        vec![PathBuf::from("legacy.sql")],
        ArtifactKind::LegacySourceSnapshot,
    )
    .with_digest("sha256:ffffff");
    let error = stage_oci_artifact(&mismatched).expect_err("mismatched digest is refused");
    assert!(
        error
            .to_string()
            .contains("does not match digest-pinned source"),
        "{error}"
    );
    assert_eq!(
        fs::read(&staged_payload).expect("staged payload survives a refused re-stage"),
        b"create table legacy;"
    );
    assert!(staged.metadata_path.is_file(), "staged metadata survives");

    // An escaping primary path is likewise rejected before any wipe.
    let escaping = OciArtifactStagingRequest::new(
        oci,
        pulled_root,
        default_local_artifact_root(&repo),
        vec![PathBuf::from("../outside.sql")],
        ArtifactKind::LegacySourceSnapshot,
    );
    let error = stage_oci_artifact(&escaping).expect_err("escaping path is refused");
    assert!(
        error.to_string().contains("escapes its pull directory"),
        "{error}"
    );
    assert_eq!(
        fs::read(&staged_payload).expect("staged payload survives a refused re-stage"),
        b"create table legacy;"
    );
    assert!(staged.metadata_path.is_file(), "staged metadata survives");
}

#[test]
fn rejects_oci_stage_without_primary_files() {
    let repo = temp_dir();
    let parsed =
        ArtifactSourceRef::parse("oci://ghcr.io/acowtancy/legacy:latest").expect("parse ref");
    let ArtifactSourceRef::Oci(oci) = parsed else {
        panic!("expected oci source");
    };
    let request = OciArtifactStagingRequest::new(
        oci,
        repo.join("pulled"),
        default_local_artifact_root(&repo),
        Vec::new(),
        ArtifactKind::AppSpecific,
    );

    let error = stage_oci_artifact(&request).expect_err("reject missing primary files");

    assert_eq!(error.to_string(), "artifact has no primary files to stage");
}

#[test]
fn rejects_oci_stage_paths_that_escape_the_pull_directory() {
    let repo = temp_dir();
    let pulled_root = repo.join("pulled");
    fs::create_dir_all(&pulled_root).expect("mkdir pulled root");
    fs::write(repo.join("outside.sql"), b"outside").expect("write outside file");
    fs::write(pulled_root.join("inside.sql"), b"inside").expect("write inside file");
    #[cfg(unix)]
    std::os::unix::fs::symlink(repo.join("outside.sql"), pulled_root.join("link.sql"))
        .expect("symlink outside file");

    let mut escapes = vec![PathBuf::from("../outside.sql"), repo.join("outside.sql")];
    if cfg!(unix) {
        escapes.push(PathBuf::from("link.sql"));
    }
    for escape in escapes {
        let parsed =
            ArtifactSourceRef::parse("oci://ghcr.io/acowtancy/legacy:latest").expect("parse ref");
        let ArtifactSourceRef::Oci(oci) = parsed else {
            panic!("expected oci source");
        };
        let request = OciArtifactStagingRequest::new(
            oci,
            pulled_root.clone(),
            default_local_artifact_root(&repo),
            vec![escape.clone()],
            ArtifactKind::AppSpecific,
        );
        let error = stage_oci_artifact(&request).expect_err("reject escaping path");
        assert!(
            error.to_string().contains("escapes its pull directory"),
            "{escape:?}: {error}"
        );
    }
}

#[test]
fn parse_oras_pull_files_keeps_paths_relative_to_the_pull_root() {
    let pulled_root = Path::new("/repo/.effigy/local/artifacts/.oci-pulls/legacy");
    let files = parse_oras_pull_files(
        pulled_root,
        br#"{"files":[{"path":"legacy.sql"},{"path":"/repo/.effigy/local/artifacts/.oci-pulls/legacy/nested/media.bin"}]}"#,
    )
    .expect("parse files");
    assert_eq!(
        files,
        vec![
            PathBuf::from("legacy.sql"),
            PathBuf::from("nested/media.bin"),
        ]
    );
    assert!(parse_oras_pull_files(pulled_root, b"not json").is_none());
    assert!(parse_oras_pull_files(pulled_root, br#"{"files":[{"path":1}]}"#).is_none());
}

/// Every class a caller can act on is decoded from `oras`'s own words, in one
/// precedence order: an expired token is authentication, not a denied request.
#[test]
fn oras_output_classifies_once_into_typed_classes() {
    for (detail, expected) in [
        (
            "Error: ghcr.io/acme/private:latest: unauthorized: authentication required",
            OciFailureClass::NotAuthenticated,
        ),
        ("not logged in", OciFailureClass::NotAuthenticated),
        (
            "requested access to the resource is denied",
            OciFailureClass::NotPermitted,
        ),
        ("insufficient_scope", OciFailureClass::NotPermitted),
        (
            "dial tcp: lookup ghcr.io: no such host",
            OciFailureClass::Unreachable,
        ),
        (
            "Get \"https://ghcr.io/v2/\": net/http: TLS handshake timeout",
            OciFailureClass::Unreachable,
        ),
        (
            "invalid reference: missing repository",
            OciFailureClass::InvalidReference,
        ),
        (
            "invalid artifact reference: ghcr.io/acme/private:latest",
            OciFailureClass::InvalidReference,
        ),
        (
            "the registry said something else",
            OciFailureClass::Unclassified,
        ),
    ] {
        assert_eq!(classify_oras_output(detail), expected, "{detail}");
    }
}

/// The class decides the next action, and a refusal never claims the registry
/// was unreachable.
#[test]
fn each_class_asks_for_its_own_next_action() {
    let reference = OciArtifactRef::parse("ghcr.io/acme/private:latest").expect("ref");
    let login = next_action(
        OciFailureClass::NotAuthenticated,
        OciOperation::Pull,
        &reference,
    );
    assert!(login.contains("oras login ghcr.io"), "{login}");
    let push = next_action(
        OciFailureClass::NotPermitted,
        OciOperation::Push,
        &reference,
    );
    assert!(push.contains("push access"), "{push}");
    let unreachable = next_action(OciFailureClass::Unreachable, OciOperation::Pull, &reference);
    assert!(unreachable.contains("reachability"), "{unreachable}");
    let missing = next_action(
        OciFailureClass::ClientMissing,
        OciOperation::Pull,
        &reference,
    );
    assert!(missing.contains("install ORAS"), "{missing}");
}

/// A failure carries its class, so a caller decides without reading the detail.
#[test]
fn oci_failure_keeps_the_class_a_caller_decides_on() {
    let error = OciArtifactError::PullFailed {
        reference: "ghcr.io/acme/private:latest".to_owned(),
        message: "dial tcp: i/o timeout; check the registry hostname".to_owned(),
        class: OciFailureClass::Unreachable,
    };
    assert_eq!(error.class(), OciFailureClass::Unreachable);
    assert!(error
        .to_string()
        .starts_with("failed to pull OCI artifact `ghcr.io/acme/private:latest`: dial tcp"));
}

#[test]
fn restaging_removes_obsolete_files_and_rejects_links() {
    let repo = temp_dir();
    let source_dir = repo.join("input");
    fs::create_dir(&source_dir).unwrap();
    fs::write(source_dir.join("old"), b"old").unwrap();
    let request = LocalArtifactStagingRequest::new(
        super::LocalArtifactRef::new("input".into()),
        repo.clone(),
        default_local_artifact_root(&repo),
    );
    let first = stage_local_artifact(&request).unwrap();
    fs::rename(source_dir.join("old"), source_dir.join("new")).unwrap();
    let second = stage_local_artifact(&request).unwrap();
    assert_eq!(first.staged_root(), second.staged_root());
    assert!(!second.staged_root().join("old").exists());
    assert!(second.staged_root().join("new").exists());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&source_dir, source_dir.join("cycle")).unwrap();
        assert!(stage_local_artifact(&request)
            .unwrap_err()
            .to_string()
            .contains("symlink"));
    }
}

#[test]
fn oci_names_are_distinct_and_flags_are_rejected() {
    assert!(OciArtifactRef::parse("-malicious").is_err());
    assert_ne!(
        super::util::safe_oci_pull_dir_name("ghcr.io/a/b:1"),
        super::util::safe_oci_pull_dir_name("ghcr.io/a-b:1")
    );
}

#[test]
fn oci_restaging_removes_obsolete_files() {
    let repo = temp_dir();
    let pull = repo.join("pull");
    fs::create_dir(&pull).unwrap();
    fs::write(pull.join("old"), b"old").unwrap();
    let mut request = OciArtifactStagingRequest::new(
        OciArtifactRef::parse("example.test/a:1").unwrap(),
        pull.clone(),
        repo.join("staged"),
        vec!["old".into()],
        ArtifactKind::AppSpecific,
    );
    let first = stage_oci_artifact(&request).unwrap();
    fs::rename(pull.join("old"), pull.join("new")).unwrap();
    request.primary_files = vec!["new".into()];
    let second = stage_oci_artifact(&request).unwrap();
    assert_eq!(first.staged_root(), second.staged_root());
    assert!(!second.staged_root().join("old").exists());
    assert!(second.staged_root().join("new").exists());
}

#[test]
fn invalid_local_directory_preserves_previous_stage() {
    let repo = temp_dir();
    let source = repo.join("input");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("payload"), b"original").unwrap();
    let request = LocalArtifactStagingRequest::new(
        super::LocalArtifactRef::new("input".into()),
        repo.clone(),
        default_local_artifact_root(&repo),
    );
    let staged = stage_local_artifact(&request).unwrap();
    fs::remove_file(source.join("payload")).unwrap();
    assert!(matches!(
        stage_local_artifact(&request),
        Err(super::ArtifactStagingError::NoPrimaryFiles)
    ));
    assert_eq!(
        fs::read(staged.staged_root().join("payload")).unwrap(),
        b"original"
    );
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("missing", source.join("link")).unwrap();
        assert!(matches!(
            stage_local_artifact(&request),
            Err(super::ArtifactStagingError::Symlink { .. })
        ));
        assert_eq!(
            fs::read(staged.staged_root().join("payload")).unwrap(),
            b"original"
        );
    }
}

#[test]
fn restaging_replaces_a_file_at_the_staging_root() {
    let repo = temp_dir();
    fs::write(repo.join("payload.sql"), b"payload").unwrap();
    let source = ArtifactSourceRef::parse("payload.sql").unwrap();
    let ArtifactSourceRef::Local(local) = source else {
        panic!("expected local source");
    };
    let request =
        LocalArtifactStagingRequest::new(local, repo.clone(), default_local_artifact_root(&repo));
    let first = stage_local_artifact(&request).unwrap();
    let staged_root = first.staged_root().to_path_buf();
    fs::remove_dir_all(&staged_root).unwrap();
    fs::write(&staged_root, b"blocking file").unwrap();

    let second = stage_local_artifact(&request).unwrap();

    assert_eq!(second.staged_root(), staged_root);
    assert!(staged_root.is_dir());
    assert_eq!(
        fs::read(staged_root.join("payload.sql")).unwrap(),
        b"payload"
    );
}

#[cfg(unix)]
#[test]
fn restaging_replaces_a_symlink_at_the_staging_root_without_touching_its_target() {
    let repo = temp_dir();
    fs::write(repo.join("payload.sql"), b"payload").unwrap();
    let outside = repo.join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("keep.txt"), b"keep").unwrap();
    let source = ArtifactSourceRef::parse("payload.sql").unwrap();
    let ArtifactSourceRef::Local(local) = source else {
        panic!("expected local source");
    };
    let request =
        LocalArtifactStagingRequest::new(local, repo.clone(), default_local_artifact_root(&repo));
    let first = stage_local_artifact(&request).unwrap();
    let staged_root = first.staged_root().to_path_buf();
    fs::remove_dir_all(&staged_root).unwrap();
    std::os::unix::fs::symlink(&outside, &staged_root).unwrap();
    assert!(fs::symlink_metadata(&staged_root)
        .unwrap()
        .file_type()
        .is_symlink());

    let second = stage_local_artifact(&request).unwrap();

    assert_eq!(second.staged_root(), staged_root);
    assert!(staged_root.is_dir());
    assert!(!fs::symlink_metadata(&staged_root)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(
        fs::read(staged_root.join("payload.sql")).unwrap(),
        b"payload"
    );
    assert!(!outside.join("payload.sql").exists());
    assert_eq!(fs::read(outside.join("keep.txt")).unwrap(), b"keep");
}
