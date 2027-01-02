//! Size and path limits for workspace source artifacts.

/// Paths excluded from workspace source artifacts.
pub const STAGE_EXCLUDED_PREFIXES: [&str; 3] = [".effigy/", ".env", ".git/"];

/// Maximum total size of a workspace source artifact, checked before writing.
pub const STAGED_SOURCE_CAP_BYTES: u64 = 512 * 1024 * 1024;
