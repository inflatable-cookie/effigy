use super::{run_manifest_task_with_cwd, PathBuf, RunnerError, TaskInvocation};

fn builtin_invocation(name: &str, args: &[&str]) -> TaskInvocation {
    match name {
        "completion" => TaskInvocation {
            options: None,
            name: "config".to_owned(),
            args: std::iter::once("completion".to_owned())
                .chain(args.iter().map(|arg| (*arg).to_owned()))
                .collect(),
        },
        _ => TaskInvocation {
            options: None,
            name: name.to_owned(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        },
    }
}

pub(crate) fn run_builtin_ok(root: PathBuf, name: &str, args: &[&str]) -> String {
    run_builtin(root, name, args).expect("built-in invocation should succeed")
}

pub(crate) fn run_builtin_err(root: PathBuf, name: &str, args: &[&str]) -> RunnerError {
    run_builtin(root, name, args).expect_err("built-in invocation should fail")
}

pub(crate) fn run_builtin(root: PathBuf, name: &str, args: &[&str]) -> Result<String, RunnerError> {
    let run = || run_manifest_task_with_cwd(&builtin_invocation(name, args), root);
    if name == "doctor" {
        crate::contract_test_support::with_private_effigy_home(run)
    } else {
        run()
    }
}

pub(crate) fn assert_builtin_ok_empty(root: PathBuf, name: &str, args: &[&str]) {
    let out = run_builtin_ok(root, name, args);
    assert_eq!(out, "");
}

pub(crate) fn run_doctor_task(root: PathBuf, args: &[&str]) -> Result<String, RunnerError> {
    run_builtin(root, "doctor", args)
}

pub(crate) fn run_deep_doctor_task(root: PathBuf, args: &[&str]) -> Result<String, RunnerError> {
    let args = std::iter::once("--deep")
        .chain(args.iter().copied())
        .collect::<Vec<_>>();
    run_builtin(root, "doctor", &args)
}
