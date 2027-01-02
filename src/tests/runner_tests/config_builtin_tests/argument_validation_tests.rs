use crate::runner::tests::prelude::{
    assert_builtin_error_case_table_with_setup, write_root_manifest, BuiltinInvocationCase,
};

#[test]
fn run_manifest_task_builtin_config_rejects_invalid_flag_combinations() {
    let cases = [
        BuiltinInvocationCase {
            workspace: "builtin-config-minimal-removed",
            args: &["--minimal"],
            expected: &["`--minimal` was removed", "`effigy config --schema`"],
        },
        BuiltinInvocationCase {
            workspace: "builtin-config-target-removed",
            args: &["--target", "test"],
            expected: &["`--target` was removed", "`effigy config --schema`"],
        },
        BuiltinInvocationCase {
            workspace: "builtin-config-runner-removed",
            args: &["--runner", "vitest"],
            expected: &["`--runner` was removed", "`[test.runners]`"],
        },
        BuiltinInvocationCase {
            workspace: "builtin-config-set-backend-removed",
            args: &["--set-container-backend", "containerd"],
            expected: &[
                "`--set-container-backend` was removed",
                "`effigy config set containers.backend",
            ],
        },
        BuiltinInvocationCase {
            workspace: "builtin-config-unset-backend-removed",
            args: &["--unset-container-backend"],
            expected: &[
                "`--unset-container-backend` was removed",
                "`effigy config unset containers.backend`",
            ],
        },
        BuiltinInvocationCase {
            workspace: "builtin-config-user-path-removed",
            args: &["--user-path"],
            expected: &["`--user-path` was removed", "`effigy config path`"],
        },
        BuiltinInvocationCase {
            workspace: "builtin-config-inspect-conflicts-with-schema",
            args: &["--inspect", "--schema"],
            expected: &["`--inspect` cannot be combined with `--schema`"],
        },
        BuiltinInvocationCase {
            workspace: "builtin-config-path-requires-inspect",
            args: &["--path", "tasks.dev"],
            expected: &["`--path` requires `--inspect`"],
        },
        BuiltinInvocationCase {
            workspace: "builtin-config-path-requires-value",
            args: &["--inspect", "--path"],
            expected: &["`--path` requires a value"],
        },
        BuiltinInvocationCase {
            workspace: "builtin-config-unknown-args",
            args: &["--wat"],
            expected: &["unknown argument(s) for built-in `config`: --wat"],
        },
        BuiltinInvocationCase {
            workspace: "builtin-config-user-inspect-conflicts-with-schema",
            args: &["--user-inspect", "--schema"],
            expected: &[
                "user-global config flags cannot be combined with `--inspect` or `--schema`",
            ],
        },
        BuiltinInvocationCase {
            workspace: "builtin-config-user-path-conflict",
            args: &["--user-inspect", "--path", "tasks.dev"],
            expected: &["`--path` cannot be combined with user-global config flags"],
        },
        BuiltinInvocationCase {
            workspace: "builtin-config-user-inspect-conflicts-with-path",
            args: &["path", "--user-inspect"],
            expected: &[
                "`--user-inspect` cannot be combined with other user-global config operations",
            ],
        },
        BuiltinInvocationCase {
            workspace: "builtin-config-get-requires-key",
            args: &["get"],
            expected: &["`config get` requires a subcommand"],
        },
        BuiltinInvocationCase {
            workspace: "builtin-config-set-requires-key",
            args: &["set"],
            expected: &["`config set` requires a subcommand"],
        },
        BuiltinInvocationCase {
            workspace: "builtin-config-unset-requires-key",
            args: &["unset"],
            expected: &["`config unset` requires a subcommand"],
        },
        BuiltinInvocationCase {
            workspace: "builtin-config-get-unknown-key",
            args: &["get", "containers.unknown"],
            expected: &["unknown config get key `containers.unknown`"],
        },
    ];
    assert_builtin_error_case_table_with_setup("config", &cases, |root| {
        write_root_manifest(root, "");
    });
}
