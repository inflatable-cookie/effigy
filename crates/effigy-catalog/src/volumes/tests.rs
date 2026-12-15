use super::*;
use std::collections::BTreeMap;

fn test_volumes() -> Vec<ManagedVolume> {
    vec![
        ManagedVolume {
            name: "proj-db-data".to_string(),
            service: "db".to_string(),
            persist: true,
            size_bytes: None,
            mount_point: Some("/var/lib/mysql".to_string()),
            mount_target: Some("/var/lib/mysql".to_string()),
        },
        ManagedVolume {
            name: "proj-cache-data".to_string(),
            service: "cache".to_string(),
            persist: false,
            size_bytes: None,
            mount_point: None,
            mount_target: Some("/workspace-root/app/node_modules".to_string()),
        },
        ManagedVolume {
            name: "proj-search-data".to_string(),
            service: "search".to_string(),
            persist: true,
            size_bytes: None,
            mount_point: None,
            mount_target: Some("/workspace-root/api/target".to_string()),
        },
        ManagedVolume {
            name: "proj-pnpm-store".to_string(),
            service: "app".to_string(),
            persist: false,
            size_bytes: None,
            mount_point: None,
            mount_target: Some("/home/dev/.local/share/pnpm/store".to_string()),
        },
    ]
}

// ── Classification ───────────────────────────────────────────────

#[test]
fn reset_without_keep_data_removes_all() {
    let vols = test_volumes();
    let class = classify_for_reset(&vols, false);
    assert_eq!(class.remove.len(), 4);
    assert!(class.keep.is_empty());
}

#[test]
fn reset_with_keep_data_preserves_persistent() {
    let vols = test_volumes();
    let class = classify_for_reset(&vols, true);
    assert_eq!(class.remove.len(), 2);
    assert!(class.remove.contains(&"proj-cache-data".to_string()));
    assert!(class.remove.contains(&"proj-pnpm-store".to_string()));
    assert_eq!(class.keep.len(), 2);
    assert!(class.keep.contains(&"proj-db-data".to_string()));
    assert!(class.keep.contains(&"proj-search-data".to_string()));
}

#[test]
fn list_volumes_command_format() {
    let cmd = list_volumes_command("my-project");
    assert_eq!(cmd.program, "docker");
    assert_eq!(
        cmd.args,
        vec![
            "volume",
            "ls",
            "--filter",
            "name=my-project-",
            "--format",
            "{{.Name}}\t{{.Driver}}\t{{.Labels}}"
        ]
    );
}

#[test]
fn list_all_volumes_command_format() {
    let cmd = list_all_volumes_command();
    assert_eq!(cmd.program, "docker");
    assert_eq!(
        cmd.args,
        vec![
            "volume",
            "ls",
            "--format",
            "{{.Name}}\t{{.Driver}}\t{{.Labels}}"
        ]
    );
}

#[test]
fn inspect_volume_command_format() {
    let cmd = inspect_volume_command("my-project-db-data");
    assert_eq!(cmd.program, "docker");
    assert_eq!(cmd.args, vec!["volume", "inspect", "my-project-db-data"]);
}

#[test]
fn volume_usage_command_format() {
    let cmd = volume_usage_command("/var/lib/docker/volumes/my-project/_data");
    assert_eq!(cmd.program, "__effigy_volume_usage");
    assert_eq!(cmd.args, vec!["/var/lib/docker/volumes/my-project/_data"]);
}

#[test]
fn volume_usage_batch_command_format() {
    let cmd = volume_usage_batch_command(&[
        "/var/lib/docker/volumes/one/_data".to_string(),
        "/var/lib/docker/volumes/two/_data".to_string(),
    ]);
    assert_eq!(cmd.program, "__effigy_volume_usage_batch");
    assert_eq!(
        cmd.args,
        vec![
            "/var/lib/docker/volumes/one/_data",
            "/var/lib/docker/volumes/two/_data"
        ]
    );
}

#[test]
fn export_volume_command_format() {
    let cmd = export_volume_command("my-project-db-data", Path::new("/tmp/backup.tar.gz"));
    assert_eq!(cmd.program, "docker");
    assert!(cmd.args.contains(&"run".to_string()));
    assert!(cmd.args.contains(&"--rm".to_string()));
    // Volume mount for source.
    assert!(cmd
        .args
        .iter()
        .any(|a| a.contains("my-project-db-data:/source")));
    // Output mount.
    assert!(cmd.args.iter().any(|a| a.contains("/tmp:/output")));
    // Tar command.
    assert!(cmd.args.contains(&"czf".to_string()));
    assert!(cmd.args.iter().any(|a| a.contains("backup.tar.gz")));
}

#[test]
fn import_volume_command_format() {
    let cmd = import_volume_command("my-project-db-data", Path::new("/tmp/backup.tar.gz"));
    assert_eq!(cmd.program, "docker");
    assert!(cmd.args.contains(&"run".to_string()));
    // Volume mount for target.
    assert!(cmd
        .args
        .iter()
        .any(|a| a.contains("my-project-db-data:/target")));
    // Input mount (read-only).
    assert!(cmd.args.iter().any(|a| a.contains("/tmp:/input:ro")));
    // Tar extract.
    assert!(cmd.args.contains(&"xzf".to_string()));
}

#[test]
fn remove_volume_command_format() {
    let cmd = remove_volume_command("my-project-db-data");
    assert_eq!(cmd.program, "docker");
    assert_eq!(cmd.args, vec!["volume", "rm", "my-project-db-data"]);
}

// ── ManagedVolume construction ───────────────────────────────────

#[test]
fn managed_volume_classifies_cache_kinds_from_mount_target() {
    let volumes = test_volumes();
    assert_eq!(volumes[0].cache_kind(), None);
    assert_eq!(volumes[1].cache_kind(), Some(CacheVolumeKind::NodeModules));
    assert_eq!(volumes[2].cache_kind(), Some(CacheVolumeKind::RustTarget));
    assert_eq!(volumes[3].cache_kind(), Some(CacheVolumeKind::PnpmStore));
}

#[test]
fn parse_listed_volume_names_reads_first_column() {
    let names =
        parse_listed_volume_names("proj-db-data\tlocal\tlabel=value\nproj-cache-data\tlocal\t\n");
    assert_eq!(names, vec!["proj-db-data", "proj-cache-data"]);
}

#[test]
fn parse_listed_resource_names_rejects_json_listings() {
    let error = parse_listed_resource_names("[{ \"Name\": \"proj-db-data\" }]\n").unwrap_err();
    assert!(error.contains("JSON"));
    let names = parse_listed_resource_names("proj-db-data\nproj-cache-data\n").unwrap();
    assert_eq!(names, vec!["proj-db-data", "proj-cache-data"]);
}

#[test]
fn parse_inspect_volume_metadata_reads_mount_and_size() {
    let metadata = parse_inspect_volume_metadata(
        r#"[{
            "Name": "proj-db-data",
            "Mountpoint": "/var/lib/docker/volumes/proj-db-data/_data",
            "Labels": {
                "com.effigy.managed": "true",
                "com.effigy.repo-root": "/tmp/demo"
            },
            "UsageData": {
                "Size": 4096
            }
        }]"#,
    )
    .expect("metadata");

    assert_eq!(metadata.name, "proj-db-data");
    assert_eq!(
        metadata.mount_point.as_deref(),
        Some("/var/lib/docker/volumes/proj-db-data/_data")
    );
    assert_eq!(metadata.size_bytes, Some(4096));
    assert_eq!(
        metadata
            .labels
            .get("com.effigy.repo-root")
            .map(String::as_str),
        Some("/tmp/demo")
    );
}

#[test]
fn parse_inspect_volume_metadata_list_reads_multiple_entries() {
    let entries = parse_inspect_volume_metadata_list(
        r#"[{
            "Name": "proj-db-data",
            "Mountpoint": "/var/lib/docker/volumes/proj-db-data/_data",
            "UsageData": { "Size": 4096 }
        }, {
            "Name": "proj-cache-data",
            "Mountpoint": "/var/lib/docker/volumes/proj-cache-data/_data"
        }]"#,
    );

    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].name, "proj-db-data");
    assert_eq!(entries[1].name, "proj-cache-data");
}

#[test]
fn parse_inspect_volume_metadata_list_strict_requires_array_and_listed_names() {
    let listed = vec!["proj-db-data".to_owned(), "proj-cache-data".to_owned()];
    let entries = parse_inspect_volume_metadata_list_strict(
        r#"[{
            "Name": "proj-db-data",
            "Mountpoint": "/var/lib/docker/volumes/proj-db-data/_data"
        }, {
            "Name": "proj-cache-data"
        }]"#,
        &listed,
    )
    .expect("inspect");
    assert_eq!(entries.len(), 2);
    let missing =
        parse_inspect_volume_metadata_list_strict(r#"[{ "Name": "proj-db-data" }]"#, &listed)
            .unwrap_err();
    assert!(missing.contains("proj-cache-data"));
    let malformed = parse_inspect_volume_metadata_list_strict("{", &listed).unwrap_err();
    assert!(malformed.contains("JSON"));
    let object = parse_inspect_volume_metadata_list_strict(
        r#"{ "Name": "proj-db-data" }"#,
        &["proj-db-data".to_owned()],
    )
    .unwrap_err();
    assert!(object.contains("JSON array"));
    let nameless = parse_inspect_volume_metadata_list_strict(
        r#"[{ "Mountpoint": "/tmp" }]"#,
        &["proj-db-data".to_owned()],
    )
    .unwrap_err();
    assert!(nameless.contains("Name"));
}

#[test]
fn parse_volume_usage_bytes_reads_kibibytes_output() {
    let parsed = parse_volume_usage_bytes("2048\t/var/lib/docker/volumes/demo/_data\n");
    assert_eq!(parsed, Some(2_097_152));
}

#[test]
fn parse_volume_usage_bytes_map_reads_multiple_lines() {
    let parsed = parse_volume_usage_bytes_map(
        "2048\t/var/lib/docker/volumes/one/_data\n1024\t/var/lib/docker/volumes/two/_data\n",
    );
    assert_eq!(
        parsed.get("/var/lib/docker/volumes/one/_data"),
        Some(&2_097_152)
    );
    assert_eq!(
        parsed.get("/var/lib/docker/volumes/two/_data"),
        Some(&1_048_576)
    );
}

#[test]
fn parse_volume_usage_bytes_map_keeps_spaced_mount_points_intact() {
    let parsed = parse_volume_usage_bytes_map(
        "2048\t/var/lib/docker/volumes/my project/_data\n1024  /var/lib/docker/volumes/two words/_data\n512\t/var/lib/docker/volumes/plain/_data\n  256\t/var/lib/docker/volumes/leading space/_data\n",
    );
    assert_eq!(
        parsed.get("/var/lib/docker/volumes/my project/_data"),
        Some(&2_097_152)
    );
    assert_eq!(
        parsed.get("/var/lib/docker/volumes/two words/_data"),
        Some(&1_048_576)
    );
    assert_eq!(
        parsed.get("/var/lib/docker/volumes/plain/_data"),
        Some(&524_288)
    );
    assert_eq!(
        parsed.get("/var/lib/docker/volumes/leading space/_data"),
        Some(&262_144),
        "leading whitespace before the size must not drop the entry"
    );
    assert_eq!(parsed.len(), 4, "spaced paths must not truncate or split");
}

#[test]
fn merge_runtime_volume_metadata_updates_matching_entries_only() {
    let merged = merge_runtime_volume_metadata(
        &test_volumes(),
        &[RuntimeVolumeMetadata {
            name: "proj-db-data".to_owned(),
            mount_point: Some("/data/db".to_owned()),
            size_bytes: Some(2048),
            labels: BTreeMap::new(),
        }],
    );

    assert_eq!(merged[0].size_bytes, Some(2048));
    assert_eq!(merged[0].mount_point.as_deref(), Some("/data/db"));
    assert!(merged[1].size_bytes.is_none());
    assert!(merged[2].size_bytes.is_none());
}

#[test]
fn volume_identity_adopts_only_labelled_owners_and_refuses_lookalikes() {
    let metadata = |labels: &[(&str, &str)]| RuntimeVolumeMetadata {
        name: "web-dev-db-data".to_owned(),
        mount_point: None,
        size_bytes: None,
        labels: labels
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect(),
    };
    let owned = metadata(&[
        ("com.effigy.managed", "true"),
        ("com.effigy.project", "web-dev"),
        ("com.effigy.volume-name", "web-dev-db-data"),
    ]);
    assert_eq!(
        verify_volume_identity("web-dev", "web-dev-db-data", Some(&owned)),
        VolumeIdentity::Owned
    );
    assert_eq!(
        verify_volume_identity("web-dev", "web-dev-db-data", None),
        VolumeIdentity::Absent
    );
    // Same name, created by hand or by another tool: never claimed.
    let unlabelled = metadata(&[("com.docker.compose.project", "web-dev")]);
    let VolumeIdentity::Lookalike(reason) =
        verify_volume_identity("web-dev", "web-dev-db-data", Some(&unlabelled))
    else {
        panic!("an unlabelled volume is a lookalike");
    };
    assert!(
        reason.contains("`com.effigy.managed` is missing"),
        "{reason}"
    );
    // Labelled by Effigy, but for another project with a colliding name.
    let foreign = metadata(&[
        ("com.effigy.managed", "true"),
        ("com.effigy.project", "web"),
        ("com.effigy.volume-name", "web-dev-db-data"),
    ]);
    assert!(matches!(
        verify_volume_identity("web-dev", "web-dev-db-data", Some(&foreign)),
        VolumeIdentity::Lookalike(reason) if reason.contains("`web`")
    ));
}

#[test]
fn export_and_import_volume_commands_treat_bare_filename_parent_as_dot() {
    let export = export_volume_command("my-project-db-data", Path::new("backup.tar.gz"));
    assert!(
        export.args.contains(&".:/output".to_string()),
        "bare filename must mount '.' instead of empty path: {:?}",
        export.args
    );
    assert!(!export.args.contains(&":/output".to_string()));
    assert!(export.args.contains(&"/output/backup.tar.gz".to_string()));

    let import = import_volume_command("my-project-db-data", Path::new("backup.tar.gz"));
    assert!(
        import.args.contains(&".:/input:ro".to_string()),
        "bare filename must mount '.' instead of empty path: {:?}",
        import.args
    );
    assert!(!import.args.contains(&":/input:ro".to_string()));
    assert!(import.args.contains(&"/input/backup.tar.gz".to_string()));
}
