use crate::{Command, GlobalCliOptions, TaskInvocation};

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
    super::assert_rows(rows);
}
