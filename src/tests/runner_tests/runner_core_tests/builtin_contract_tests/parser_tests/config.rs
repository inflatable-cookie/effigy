use super::parser_task;
use crate::runner::tests::prelude::{
    assert_parser_task_invocation_error, parse_config_contract_request, string_args,
    ConfigParseContract,
};

#[test]
fn builtin_config_parser_contracts_are_stable() {
    let task = parser_task();

    let parsed = parse_config_contract_request(&task, &string_args(&["--schema", "--json"]))
        .expect("config parse");
    assert_eq!(
        parsed,
        ConfigParseContract {
            inspect: false,
            inspect_path: None,
            schema: true,
            output_json: true,
            user_inspect: false,
            user_path: false,
            user_get: None,
            set_container_backend: None,
            set_container_profile: None,
            set_container_profile_disk_gib: None,
            unset_container_backend: false,
            unset_container_profile: false,
            unset_container_profile_disk_gib: false,
        }
    );

    let parsed = parse_config_contract_request(&task, &string_args(&[])).expect("config parse");
    assert_eq!(
        parsed,
        ConfigParseContract {
            inspect: false,
            inspect_path: None,
            schema: false,
            output_json: false,
            user_inspect: false,
            user_path: false,
            user_get: None,
            set_container_backend: None,
            set_container_profile: None,
            set_container_profile_disk_gib: None,
            unset_container_backend: false,
            unset_container_profile: false,
            unset_container_profile_disk_gib: false,
        }
    );

    let parsed = parse_config_contract_request(
        &task,
        &string_args(&["--inspect", "--path", "docs_policy.indexes.topic", "--json"]),
    )
    .expect("config parse");
    assert_eq!(
        parsed,
        ConfigParseContract {
            inspect: true,
            inspect_path: Some("docs_policy.indexes.topic".to_owned()),
            schema: false,
            output_json: true,
            user_inspect: false,
            user_path: false,
            user_get: None,
            set_container_backend: None,
            set_container_profile: None,
            set_container_profile_disk_gib: None,
            unset_container_backend: false,
            unset_container_profile: false,
            unset_container_profile_disk_gib: false,
        }
    );

    let parsed = parse_config_contract_request(&task, &string_args(&["--user-inspect", "--json"]))
        .expect("config parse");
    assert_eq!(
        parsed,
        ConfigParseContract {
            inspect: false,
            inspect_path: None,
            schema: false,
            output_json: true,
            user_inspect: true,
            user_path: false,
            user_get: None,
            set_container_backend: None,
            set_container_profile: None,
            set_container_profile_disk_gib: None,
            unset_container_backend: false,
            unset_container_profile: false,
            unset_container_profile_disk_gib: false,
        }
    );

    let parsed = parse_config_contract_request(
        &task,
        &string_args(&["get", "containers.backend", "--json"]),
    )
    .expect("config parse");
    assert_eq!(
        parsed,
        ConfigParseContract {
            inspect: false,
            inspect_path: None,
            schema: false,
            output_json: true,
            user_inspect: false,
            user_path: false,
            user_get: Some("containers.backend"),
            set_container_backend: None,
            set_container_profile: None,
            set_container_profile_disk_gib: None,
            unset_container_backend: false,
            unset_container_profile: false,
            unset_container_profile_disk_gib: false,
        }
    );

    let parsed = parse_config_contract_request(
        &task,
        &string_args(&["set", "containers.backend", "containerd"]),
    )
    .expect("config parse");
    assert_eq!(
        parsed,
        ConfigParseContract {
            inspect: false,
            inspect_path: None,
            schema: false,
            output_json: false,
            user_inspect: false,
            user_path: false,
            user_get: None,
            set_container_backend: Some("containerd"),
            set_container_profile: None,
            set_container_profile_disk_gib: None,
            unset_container_backend: false,
            unset_container_profile: false,
            unset_container_profile_disk_gib: false,
        }
    );

    assert_parser_task_invocation_error(
        parse_config_contract_request(&task, &string_args(&["--runner", "jest"])),
        "`--runner` was removed",
    );
    assert_parser_task_invocation_error(
        parse_config_contract_request(&task, &string_args(&["get", "containers.unknown"])),
        "unknown config get key `containers.unknown`",
    );
}

#[test]
fn builtin_config_parser_rejects_removed_bundle_flag() {
    let task = parser_task();
    assert_parser_task_invocation_error(
        parse_config_contract_request(&task, &string_args(&["--bundle", "platform"])),
        "unknown argument(s) for built-in `builtin-parse`: --bundle platform",
    );
}
