use super::*;

#[test]
fn query_filters_completed_output_case_insensitively() {
    assert_eq!(
        filter_bash_output("alpha\nBeta match\ngamma", "MATCH"),
        "Beta match"
    );
    assert_eq!(
        filter_bash_output("one\ntwo", "missing"),
        "[query: no matching output lines]"
    );
}
