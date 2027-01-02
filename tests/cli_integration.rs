//! Small CLI integration proofs that share one test binary.
//!
//! Each module below was its own top-level `tests/*.rs` binary. Each binary
//! linked the whole Effigy dependency graph for a handful of tests, so they
//! are grouped here to link once. Every test keeps its name and assertions.
//! Each module's tests still run as their own processes under nextest.

#[cfg(unix)]
#[path = "support/sentinel.rs"]
mod sentinel;
#[path = "support/mod.rs"]
mod support;

#[path = "cli_integration/bootstrap_cli_tests.rs"]
mod bootstrap_cli_tests;
#[path = "cli_integration/bun_link_lifecycle_cli_tests.rs"]
mod bun_link_lifecycle_cli_tests;
#[path = "cli_integration/bundle_pins.rs"]
mod bundle_pins;
#[path = "cli_integration/cancelled_sequence_cli.rs"]
mod cancelled_sequence_cli;
#[path = "cli_integration/catalog_sources.rs"]
mod catalog_sources;
#[path = "cli_integration/changelog_tests.rs"]
mod changelog_tests;
#[path = "cli_integration/documentation_coverage_tests.rs"]
mod documentation_coverage_tests;
#[path = "cli_integration/focused_package_scope.rs"]
mod focused_package_scope;
#[path = "cli_integration/gateway_command.rs"]
mod gateway_command;
#[path = "cli_integration/gateway_operator.rs"]
mod gateway_operator;
#[path = "cli_integration/lock_wait_inheritance.rs"]
mod lock_wait_inheritance;
#[path = "cli_integration/macos_seatbelt_boot_identity.rs"]
mod macos_seatbelt_boot_identity;
#[path = "cli_integration/managed_pane_feedback.rs"]
mod managed_pane_feedback;
#[path = "cli_integration/managed_session_secrets_cli_tests.rs"]
mod managed_session_secrets_cli_tests;
#[path = "cli_integration/parallel_steps_cli.rs"]
mod parallel_steps_cli;
#[path = "cli_integration/platform_cli.rs"]
mod platform_cli;
#[path = "cli_integration/run_control_cli.rs"]
mod run_control_cli;
#[path = "cli_integration/secrets_hook_admission_cli_tests.rs"]
mod secrets_hook_admission_cli_tests;
#[path = "cli_integration/secrets_local_dev_cli_tests.rs"]
mod secrets_local_dev_cli_tests;
#[path = "cli_integration/secrets_vault_generate_cli_tests.rs"]
mod secrets_vault_generate_cli_tests;
#[path = "cli_integration/service_list_cli_tests.rs"]
mod service_list_cli_tests;
#[path = "cli_integration/suggested_commands.rs"]
mod suggested_commands;
#[path = "cli_integration/task_engine_kill_matrix.rs"]
mod task_engine_kill_matrix;
#[path = "cli_integration/task_only_container_secrets_cli_tests.rs"]
mod task_only_container_secrets_cli_tests;
#[path = "cli_integration/test_interrupt_cli.rs"]
mod test_interrupt_cli;
#[path = "cli_integration/volume_prune_ownership.rs"]
mod volume_prune_ownership;
#[path = "cli_integration/workspace_data_from_cli_tests.rs"]
mod workspace_data_from_cli_tests;
#[path = "cli_integration/worktree_archive_config_cli_tests.rs"]
mod worktree_archive_config_cli_tests;
