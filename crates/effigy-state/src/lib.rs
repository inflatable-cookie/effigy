//! The artifact substrate.
//!
//! v0.16 retired the layered state workflow (`state plan|apply|capture|history`
//! and its manifest stacks); see `docs/knowledge/deployment-data-workflows.md`.
//! What remains is what other commands consume: local and OCI artifact staging
//! with immutable digests.

pub mod artifact;
mod atomic;

pub use atomic::write_atomic;
