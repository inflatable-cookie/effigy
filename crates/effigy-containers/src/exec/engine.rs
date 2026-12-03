//! The runtime engine's own answer about whether it is running.
//!
//! "Is the engine up?" is answered by the engine's text on a failed command,
//! so the vocabulary belongs to `barge_containers::backend`. This module
//! re-exports [`EngineAbsence`] for Effigy callers (effigy#933).

pub use barge_containers::backend::EngineAbsence;
