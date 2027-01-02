use crate::runner::tests::prelude::{
    assert_file_text_contains_all, assert_output_contains_all, assert_output_excludes_all, fs,
    run_builtin_err, run_builtin_ok, temp_workspace, write_manifest, write_root_manifest,
    RunnerError,
};

mod support;

use support::*;

mod duplicate_blocks;
mod god_files;
