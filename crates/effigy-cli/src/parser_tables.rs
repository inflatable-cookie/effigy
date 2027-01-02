mod docs_and_contracts;
mod help_and_flag;
mod catalog_and_container;
mod json_mode;
mod passthrough;
mod rhai;

fn assert_rows(rows: &[(&[&str], crate::Command)]) {
    for (argv, expected) in rows {
        assert_eq!(
            crate::parse_command(argv.iter().map(|arg| (*arg).to_owned())).unwrap(),
            *expected,
            "{argv:?}"
        );
    }
}
