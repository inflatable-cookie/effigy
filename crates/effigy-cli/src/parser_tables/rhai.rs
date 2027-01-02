use crate::{Command, RhaiArgs, RhaiSubcommand};

#[test]
fn parse_rhai_surface_accepts_json_flag() {
    let cases: &[(&[&str], Command)] = &[(
        &["rhai", "surface", "--json"],
        Command::Rhai(RhaiArgs {
            subcommand: RhaiSubcommand::Surface,
            output_json: true,
        }),
    )];
    super::assert_rows(cases);
}
