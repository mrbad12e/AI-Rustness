use super::*;

#[test]
fn str_replace_reports_the_line_it_changed() {
    let dir = temp_dir("report");
    let path = dir.join("demo.rs");
    fs::write(&path, "fn main() {\n    let answer = 1;\n}\n").expect("write");

    let result = replace(&path, "let answer = 1;", "let answer = 42;").expect("replace");
    assert!(result.contains("at line 2"), "{}", result);
    assert!(result.contains("2:     let answer = 42;"), "{}", result);
    assert_eq!(
        fs::read_to_string(&path).expect("read"),
        "fn main() {\n    let answer = 42;\n}\n"
    );
}

#[test]
fn str_replace_refuses_a_snippet_that_cuts_a_token() {
    // Regression: replacing the prefix `let answer = 4` used to rewrite the
    // line to `let answer = 72;` and report success.
    let dir = temp_dir("torn");
    let path = dir.join("demo.rs");
    fs::write(&path, "let answer = 42;\n").expect("write");

    let error = replace(&path, "let answer = 4", "let answer = 7").expect_err("torn token");
    assert!(error.contains("ends inside a word or number"), "{}", error);
    assert!(error.contains("let answer = 42;"), "{}", error);
    assert_eq!(
        fs::read_to_string(&path).expect("read"),
        "let answer = 42;\n"
    );
}

#[test]
fn str_replace_refuses_a_snippet_that_starts_inside_a_token() {
    let dir = temp_dir("torn-start");
    let path = dir.join("demo.rs");
    fs::write(&path, "let max_value = 42;\n").expect("write");

    let error = replace(&path, "value = 42;", "value = 7;").expect_err("torn token");
    assert!(
        error.contains("starts inside a word or number"),
        "{}",
        error
    );
    assert!(error.contains("let max_value = 42;"), "{}", error);
    assert_eq!(
        fs::read_to_string(&path).expect("read"),
        "let max_value = 42;\n"
    );
}

#[test]
fn str_replace_lists_ambiguous_matches() {
    let dir = temp_dir("ambiguous");
    let path = dir.join("demo.rs");
    fs::write(&path, "a = 1;\nb = 2;\na = 1;\n").expect("write");

    let error = replace(&path, "a = 1;", "a = 3;").expect_err("ambiguous");
    assert!(error.contains("occurs 2 times"), "{}", error);
    assert!(error.contains("lines 1, 3"), "{}", error);
    assert_eq!(
        fs::read_to_string(&path).expect("read"),
        "a = 1;\nb = 2;\na = 1;\n"
    );
}

#[test]
fn str_replace_points_at_a_whitespace_mismatch() {
    // A tab-indented line does not contain a space-indented snippet, but the
    // trimmed text matches, so the miss can name the line.
    let dir = temp_dir("space");
    let path = dir.join("demo.rs");
    fs::write(&path, "fn main() {\n\tlet answer = 1;\n}\n").expect("write");

    let error = replace(&path, "    let answer = 1;", "    let answer = 2;").expect_err("indent");
    assert!(
        error.contains("line 2 matches apart from surrounding whitespace"),
        "{}",
        error
    );
    assert!(error.contains("let answer = 1;"), "{}", error);
    assert_eq!(
        fs::read_to_string(&path).expect("read"),
        "fn main() {\n\tlet answer = 1;\n}\n"
    );
}

#[test]
fn str_replace_explains_a_crlf_mismatch() {
    let dir = temp_dir("crlf");
    let path = dir.join("demo.rs");
    fs::write(&path, "a = 1;\r\nb = 2;\r\n").expect("write");

    let error = replace(&path, "a = 1;\nb = 2;", "c").expect_err("crlf");
    assert!(error.contains("CRLF"), "{}", error);
    assert_eq!(
        fs::read_to_string(&path).expect("read"),
        "a = 1;\r\nb = 2;\r\n"
    );
}

#[test]
fn str_replace_rejects_an_empty_old_str() {
    let dir = temp_dir("empty");
    let path = dir.join("demo.rs");
    fs::write(&path, "x\n").expect("write");

    let error = replace(&path, "", "y").expect_err("empty old_str");
    assert!(error.contains("old_str is empty"), "{}", error);
    assert_eq!(fs::read_to_string(&path).expect("read"), "x\n");
}

#[test]
fn str_replace_replace_all_rewrites_every_occurrence() {
    let dir = temp_dir("replace-all");
    let path = dir.join("demo.rs");
    fs::write(&path, "lines.iter();\nlines.len();\nlines.iter();\n").expect("write");

    let result = replace_all(&path, "lines.iter()", "lines.0.iter()").expect("replace all");
    assert!(result.contains("Replaced 2 occurrence(s)"), "{}", result);
    assert_eq!(
        fs::read_to_string(&path).expect("read"),
        "lines.0.iter();\nlines.len();\nlines.0.iter();\n"
    );
}

#[test]
fn str_replace_replace_all_still_refuses_a_torn_token() {
    let dir = temp_dir("replace-all-torn");
    let path = dir.join("demo.rs");
    fs::write(&path, "let answer = 42;\n").expect("write");

    let error = replace_all(&path, "let answer = 4", "x").expect_err("torn token");
    assert!(error.contains("ends inside a word or number"), "{}", error);
    assert_eq!(
        fs::read_to_string(&path).expect("read"),
        "let answer = 42;\n"
    );
}

#[test]
fn str_replace_explains_a_snippet_that_skips_part_of_the_file() {
    // The model combined the `Entry` struct with the `impl` that follows the
    // separate `Tool` struct. The miss should name the gap, not just "not found".
    let dir = temp_dir("near-miss");
    let path = dir.join("demo.rs");
    fs::write(
		&path,
		"#[derive(Debug)]\npub struct Entry {\n    pub tool: Option<Tool>,\n}\n\n/// A tool request.\npub(crate) struct Tool {\n    pub name: String,\n}\n\nimpl Entry {\n    pub fn new() -> Self { Self }\n}\n",
	)
	.expect("write");

    let old_str = "#[derive(Debug)]\npub struct Entry {\n    pub tool: Option<Tool>,\n}\n\nimpl Entry {\n    pub fn new() -> Self { Self }\n}";
    let error = replace(&path, old_str, "x").expect_err("near miss");
    assert!(error.contains("first 5 lines match"), "{}", error);
    assert!(error.contains("old_str line 6"), "{}", error);
    assert!(error.contains("A tool request"), "{}", error);
}
