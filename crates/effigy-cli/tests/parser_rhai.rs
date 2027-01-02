use effigy_cli::{parse_command, Command, RhaiArgs, RhaiSubcommand};

#[test]
fn parse_rhai_surface_accepts_json_flag() {
    let cases: &[(&[&str], Command)] = &[(
        &["rhai", "surface", "--json"],
        Command::Rhai(RhaiArgs {
            subcommand: RhaiSubcommand::Surface,
            output_json: true,
        }),
    )];
    for (argv, expected) in cases {
        assert_eq!(
            parse_command(argv.iter().map(|s| (*s).to_owned())).unwrap(),
            *expected,
            "{argv:?}"
        );
    }
}
