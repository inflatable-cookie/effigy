mod bootstrap;
mod catalog_and_container;
mod deps;
mod docs_and_contracts;
mod doctor_and_tasks;
mod gateway;
mod help_and_flag;
mod json_mode;
mod passthrough;
mod qa_group;
mod release;
mod retired;
mod rhai;
mod secrets;
mod selector_restoration;
mod skill;
mod state;

use crate::{parse_command, Command, DoctorArgs, GlobalCliOptions, TaskInvocation};

pub(super) fn parse(argv: &[&str]) -> Command {
    parse_command(argv.iter().map(|arg| (*arg).to_owned())).unwrap_or_else(|err| {
        panic!("expected `{argv:?}` to parse, got: {err}");
    })
}

pub(super) fn parse_err(argv: &[&str]) -> String {
    parse_command(argv.iter().map(|arg| (*arg).to_owned()))
        .expect_err(&format!("expected `{argv:?}` to fail"))
        .to_string()
}

pub(super) fn assert_rows(rows: &[(&[&str], Command)]) {
    for (argv, expected) in rows {
        assert_eq!(parse(argv), *expected, "{argv:?}");
    }
}

pub(super) fn assert_cmd_rows(rows: &[(&str, Command)]) {
    for (line, expected) in rows {
        let argv: Vec<&str> = line.split_whitespace().collect();
        assert_eq!(parse(&argv), *expected, "`{line}`");
    }
}

pub(super) fn assert_err_contains(rows: &[(&[&str], &[&str])]) {
    for (argv, needles) in rows {
        let message = parse_err(argv);
        for needle in *needles {
            assert!(
                message.contains(needle),
                "{argv:?}: expected `{needle}` in `{message}`"
            );
        }
    }
}

pub(super) fn assert_cmd_err_contains(rows: &[(&str, &[&str])]) {
    for (line, needles) in rows {
        let argv: Vec<&str> = line.split_whitespace().collect();
        let message = parse_err(&argv);
        for needle in *needles {
            assert!(
                message.contains(needle),
                "`{line}`: expected `{needle}` in `{message}`"
            );
        }
    }
}

pub(super) fn assert_cmd_err_eq(rows: &[(&str, &str)]) {
    for (line, expected) in rows {
        let argv: Vec<&str> = line.split_whitespace().collect();
        assert_eq!(parse_err(&argv), *expected, "`{line}`");
    }
}

pub(super) fn task(name: &str, args: &[&str]) -> Command {
    task_with(name, args, GlobalCliOptions::default())
}

pub(super) fn task_with(name: &str, args: &[&str], options: GlobalCliOptions) -> Command {
    Command::Task(TaskInvocation {
        options: Some(options),
        name: name.to_owned(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
    })
}

pub(super) fn doctor() -> DoctorArgs {
    DoctorArgs {
        repo_override: None,
        output_json: false,
        fix: false,
        verbose: false,
        deep: false,
        catalog: None,
        all_catalogs: false,
        explain: None,
    }
}
