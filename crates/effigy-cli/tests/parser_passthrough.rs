use effigy_cli::{parse_command, Command, GlobalCliOptions, TaskInvocation};

#[test]
fn parse_runtime_task_passthrough() {
    let rows: &[(&[&str], Command)] = &[(
        &["snapshot", "--json", "--repo", "."],
        Command::Task(TaskInvocation {
            options: Some(GlobalCliOptions::default()),
            name: "snapshot".to_owned(),
            args: vec!["--json".to_owned(), "--repo".to_owned(), ".".to_owned()],
        }),
    )];
    for (argv, expected) in rows {
        assert_eq!(
            parse_command(argv.iter().map(|arg| (*arg).to_owned())).unwrap(),
            *expected,
            "{argv:?}"
        );
    }
}
