use super::extract_builtin_test_flags;

#[test]
fn extract_builtin_test_flags_treats_double_dash_as_passthrough_boundary() {
    let (flags, passthrough) = extract_builtin_test_flags(&[
        "--plan".to_owned(),
        "--".to_owned(),
        "managed".to_owned(),
        "--package".to_owned(),
        "catalog_a-db".to_owned(),
    ])
    .expect("flags parse");

    assert!(flags.plan_mode);
    assert_eq!(passthrough, vec!["managed", "--package", "catalog_a-db"]);
}

#[test]
fn a_removed_tui_flag_says_it_is_no_longer_needed() {
    let error = extract_builtin_test_flags(&["--tui".to_owned()])
        .expect_err("the removed flag is refused")
        .to_string();
    assert!(error.contains("`--tui` is no longer needed"), "{error}");

    let (_, passthrough) =
        extract_builtin_test_flags(&["--".to_owned(), "--tui".to_owned()]).expect("passthrough");
    assert_eq!(
        passthrough,
        vec!["--tui"],
        "a runner's own argument is its own"
    );
}
