mod colima_runtime;
mod compose_ops;
mod compose_progress;
mod compose_steps;
mod engine;
mod implementation;
mod managed_stop;
mod mounts;
mod parse;
mod participation;
pub(crate) use participation::docker_config_current_context;
#[cfg(all(test, unix))]
#[path = "exec/exit141_tests.rs"]
mod exit141_tests;
#[cfg(all(test, unix))]
#[path = "exec/tests/interpolation.rs"]
mod interpolation_tests;
#[cfg(all(test, unix))]
#[path = "exec/name_store_tests.rs"]
mod name_store_tests;
mod process;
mod retained;
mod volume_ownership;
pub use volume_ownership::{
    declared_persistent_volumes, ensure_borrowed_data_volumes,
    ensure_borrowed_data_volumes_with_dispositions, remove_managed_reset_volumes,
    rendered_volume_ownership, verify_compose_volume_reuse,
    verify_compose_volume_reuse_with_policy, verify_reset_volumes, RenderedVolumeOwnership,
    UpVolumeDisposition, UpVolumeEntry, UpVolumeOwnership, VolumeReusePolicy,
};
#[cfg(all(test, unix))]
#[path = "exec/retained_tests.rs"]
mod retained_tests;
#[cfg(any(test, feature = "test-support"))]
pub use process::capture_test_clock;
pub(crate) use process::error_is_timeout;
pub use retained::RetainedComposeOwner;

pub use colima_runtime::{
    acquire_colima_profile_bringup_guard, colima_advice_mode, colima_is_running,
    colima_is_running_with_deadline, colima_profile_force_stop_advice, colima_profile_info,
    colima_profile_recovery_advice, colima_profile_warnings, drop_colima_virtiofs_dentry_caches,
    ensure_colima_running, ensure_colima_running_report, ensure_runtime_backend_running,
    ensure_runtime_backend_running_for_bringup, ensure_runtime_backend_running_report,
    ensure_runtime_backend_running_report_for_bringup, format_timeout_duration,
    inspect_colima_ssh_agent_socket, inspect_colima_ssh_agent_socket_for_profile,
    inspect_colima_ssh_agent_socket_for_profile_with_deadline, observe_runtime_backend,
    policy_mounts_host_ssh_agent, prune_stale_health_check_pidfiles, recover_colima_runtime,
    recover_colima_runtime_with_progress, release_colima_virtiofs_references_after_teardown,
    repair_colima_ssh_agent_symlink, reset_colima_runtime, reset_colima_runtime_with_progress,
    run_runtime_command_capture_for_policy_with_timeout, running_colima_profiles,
    runtime_backend_is_running, runtime_backend_is_running_with_deadline, selected_backend_label,
    ssh_agent_bring_up_decision, verify_runtime_backend_no_change, ColimaAdviceMode,
    ColimaEnsureReport, ColimaProfileBringupGuard, ColimaProfileInfo, ColimaRecoveryPhase,
    ColimaRecoveryReport, HealthCheckPidFilePrune, RuntimeObservation, SshAgentSocketHealth,
    SshAgentSocketOutcome, SshAgentSymlinkRepair, HEALTHCHECK_PIDFILE_PATTERN,
    HEALTHCHECK_PIDFILE_STALE_MINUTES, HEALTHCHECK_TASK_ROOT,
};
pub use compose_ops::{
    compose_ps_for_policy, prepare_compose_logs_command, run_compose_exec_for_policy,
    run_compose_logs_for_policy, run_compose_up_with_env_owner, run_compose_up_with_volumes,
    shutdown_container_with_progress, shutdown_timeout_for_policy, ComposeUpRequest,
    VolumeAdmissionCallback,
};
pub use compose_progress::{
    parse_compose_step_event, parse_progress, service_from_container_name, ComposeStepEvent,
    ComposeStepEventExt, ProgressEvent, ProgressKind,
};
pub use compose_steps::{runtime_wait, ComposeSteps, TimedStep};
pub use engine::EngineAbsence;
pub(crate) use implementation::verify_shared_render_container;
pub use implementation::{
    capture_compose_ps, capture_running_container_stats,
    capture_running_container_stats_for_profile, compose_stack_is_running,
    container_last_log_line_for_policy, decision_project_inventory,
    discover_compose_containers_all_states, discover_running_compose_containers,
    infer_host_working_dir_for_container, inspect_containers_for_policy, inspect_image_for_policy,
    list_compose_containers_for_policy_including_stopped,
    list_compose_containers_for_policy_including_stopped_with_deadline,
    list_compose_containers_for_policy_including_stopped_with_timeout,
    list_compose_containers_for_project_including_stopped, list_running_compose_containers,
    list_running_compose_containers_for_policy,
    list_running_compose_containers_for_policy_with_deadline,
    list_running_compose_containers_for_policy_with_timeout,
    list_running_compose_containers_for_profile,
    list_running_compose_containers_for_project_with_deadline,
    list_running_compose_containers_profiled, owned_service_listing_args, run_backend_invocation,
    run_backend_invocation_private_until, run_backend_invocation_until, run_compose_capture,
    run_compose_capture_with_env, run_compose_capture_with_env_owner,
    run_compose_invocation_capture, run_compose_invocation_capture_with_env,
    run_compose_invocation_streaming_with_env, run_compose_invocation_streaming_with_env_owner,
    run_docker_capture, set_restart_policy, shared_project_containers, shared_render_identity,
    shutdown_container, shutdown_container_with_options, verify_owned_running_compose_identities,
    verify_owned_running_compose_rows, ContainerExecError, OwnershipContext,
    RunningComposeContainerInventory, RuntimeInventoryFailure, RuntimeInventoryProfile,
    SharedProjectContainer, VerifiedComposeContainer,
};
pub use managed_stop::{
    end_owned_container_process_group, end_owned_container_process_group_within,
    verify_owned_stack_for_shutdown,
};
pub use mounts::ensure_isolated_mount_host_points;
pub use parse::{
    compose_status_is_created, compose_status_is_running, parse_running_compose_containers,
    ContainerHealth, ContainerLifecycle, ContainerStatus, PortBinding, PublishedPort,
    RunningComposeContainer, RunningComposeContainerProfiled, RunningContainerStats,
    RunningContainerStatsCapture,
};
pub use process::{
    no_containers_diagnostic, retained_backend_log_path, run_command_capture,
    run_command_capture_allow_failure, run_input_capture_until,
};
