//! Test-only counts of the startup seams a container bring-up crosses.
//!
//! Each count is bumped where one bring-up does a unit of work: a readiness
//! wait, an apply under the environment gate, a guest publication pass, a
//! held-environment warning and a readiness phase observation. Tests read them
//! to pin how many times a workspace startup does each one. Outside tests they
//! compile to nothing.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::runner) enum Count {
    /// A `wait_for_container_ready` call.
    Readiness,
    /// An `environment::reconcile_owned` apply run.
    Reconcile,
    /// A workspace guest publication pass (`publish_workspace_guest_in`).
    Publication,
    /// A `held by` warning for a deferred apply.
    HeldWarning,
    /// A readiness phase handed to the managed-wait observer.
    PhaseObserved,
}

#[cfg(test)]
pub(in crate::runner) use enabled::{bump, read, reset};

/// Outside tests the seams do nothing.
#[cfg(not(test))]
#[inline]
pub(in crate::runner) fn bump(_count: Count) {}

#[cfg(test)]
mod enabled {
    use super::Count;
    use std::cell::Cell;

    thread_local! {
        static COUNTS: [Cell<u32>; 5] = const {
            [Cell::new(0), Cell::new(0), Cell::new(0), Cell::new(0), Cell::new(0)]
        };
    }

    fn index(count: Count) -> usize {
        match count {
            Count::Readiness => 0,
            Count::Reconcile => 1,
            Count::Publication => 2,
            Count::HeldWarning => 3,
            Count::PhaseObserved => 4,
        }
    }

    pub(in crate::runner) fn bump(count: Count) {
        COUNTS.with(|counts| {
            let cell = &counts[index(count)];
            cell.set(cell.get() + 1);
        });
    }

    pub(in crate::runner) fn read(count: Count) -> u32 {
        COUNTS.with(|counts| counts[index(count)].get())
    }

    pub(in crate::runner) fn reset() {
        COUNTS.with(|counts| counts.iter().for_each(|cell| cell.set(0)));
    }
}
