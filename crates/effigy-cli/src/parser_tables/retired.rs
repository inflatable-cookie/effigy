//! Every retired CLI spelling refuses from the one table.

#[test]
fn retired_spellings_refuse_from_one_table() {
    for row in crate::retired::RETIRED_WORDS {
        let argv: Vec<String> = row.0.split(' ').map(str::to_owned).collect();
        let error = crate::parse_command(argv).expect_err(row.0);
        assert!(
            matches!(error, crate::CliParseError::InvalidArguments(_)),
            "{}: {error:?}",
            row.0
        );
        assert_eq!(error.to_string(), crate::retired::message(row), "{}", row.0);
    }
}
