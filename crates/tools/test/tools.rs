//! Unit tests for the `tools` crate. These only touch files in temp dirs.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

fn temp_dir(name: &str) -> PathBuf {
	static NEXT: AtomicUsize = AtomicUsize::new(0);
	let dir = env::temp_dir().join(format!(
		"my-rust-harness-tools-{}-{}-{}",
		process::id(),
		name,
		NEXT.fetch_add(1, Ordering::Relaxed)
	));
	fs::create_dir_all(&dir).expect("create temp dir");
	dir
}

fn replace(path: &Path, old_str: &str, new_str: &str) -> Result<String, String> {
	str_replace(path.to_str().expect("utf-8 path"), old_str, new_str)
}

#[test]
fn str_replace_reports_the_line_it_changed() {
	let path = temp_dir("report").join("demo.rs");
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
	let path = temp_dir("torn").join("demo.rs");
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
	let path = temp_dir("torn-start").join("demo.rs");
	fs::write(&path, "let max_value = 42;\n").expect("write");

	let error = replace(&path, "value = 42;", "value = 7;").expect_err("torn token");
	assert!(error.contains("starts inside a word or number"), "{}", error);
	assert!(error.contains("let max_value = 42;"), "{}", error);
	assert_eq!(
		fs::read_to_string(&path).expect("read"),
		"let max_value = 42;\n"
	);
}

#[test]
fn str_replace_lists_ambiguous_matches() {
	let path = temp_dir("ambiguous").join("demo.rs");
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
	let path = temp_dir("space").join("demo.rs");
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
	let path = temp_dir("crlf").join("demo.rs");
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
	let path = temp_dir("empty").join("demo.rs");
	fs::write(&path, "x\n").expect("write");

	let error = replace(&path, "", "y").expect_err("empty old_str");
	assert!(error.contains("old_str is empty"), "{}", error);
	assert_eq!(fs::read_to_string(&path).expect("read"), "x\n");
}
