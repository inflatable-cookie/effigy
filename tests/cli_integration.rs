//! Small CLI integration proofs that share one test binary.
//!
//! Each module below was its own top-level `tests/*.rs` binary. Each binary
//! linked the whole Effigy dependency graph for a handful of tests, so they
//! are grouped here to link once. Every test keeps its name and assertions.
//! Each module's tests still run as their own processes under nextest.

#[path = "support/mod.rs"]
mod support;

#[path = "cli_integration/bootstrap_cli_tests.rs"]
mod bootstrap_cli_tests;
#[path = "cli_integration/bun_link_lifecycle_cli_tests.rs"]
mod bun_link_lifecycle_cli_tests;
#[path = "cli_integration/catalog_sources.rs"]
mod catalog_sources;
#[path = "cli_integration/changelog_tests.rs"]
mod changelog_tests;
#[path = "cli_integration/gateway_command.rs"]
mod gateway_command;
#[path = "cli_integration/lock_wait_inheritance.rs"]
mod lock_wait_inheritance;
#[path = "cli_integration/macos_seatbelt_boot_identity.rs"]
mod macos_seatbelt_boot_identity;
#[path = "cli_integration/managed_pane_feedback.rs"]
mod managed_pane_feedback;
#[path = "cli_integration/parallel_steps_cli.rs"]
mod parallel_steps_cli;
#[path = "cli_integration/platform_cli.rs"]
mod platform_cli;
#[path = "cli_integration/secrets_hook_admission_cli_tests.rs"]
mod secrets_hook_admission_cli_tests;
#[path = "cli_integration/service_list_cli_tests.rs"]
mod service_list_cli_tests;
#[path = "cli_integration/worktree_archive_config_cli_tests.rs"]
mod worktree_archive_config_cli_tests;
