//! Built-in test suite execution: the parallel runner, and every suite
//! command's rendering (Cargo env wrap, lifecycle script, container routing,
//! sweep custody) in [`command`].

mod command;
mod parallel;

pub(super) use command::is_remote_placement_eligible;
pub(super) use parallel::run_builtin_test_targets_parallel;

#[cfg(test)]
use parallel::suite_outcome;

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
