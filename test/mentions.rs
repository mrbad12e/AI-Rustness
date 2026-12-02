//! Unit tests for `@`-mention expansion.

use std::fs;
use std::path::{Path, PathBuf};

use super::*;

fn scratch_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "my-rust-harness-mentions-{}-{}",
        std::process::id(),
        name
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn cleanup(dir: &Path) {
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn attaches_file_content_after_the_prompt() {
    let dir = scratch_dir("file");
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();

    let expanded = expand_mentions_in("explain @src/main.rs please", &dir);

    assert!(expanded.warnings.is_empty());
    assert!(expanded.text.starts_with("explain @src/main.rs please"));
    assert!(expanded
        .text
        .contains("<file path=\"src/main.rs\">\nfn main() {}\n</file>"));
    cleanup(&dir);
}

#[test]
fn supports_quoted_paths_and_trailing_punctuation() {
    let dir = scratch_dir("paths");
    fs::write(dir.join("notes file.md"), "hello").unwrap();
    fs::write(dir.join("notes.md"), "hi").unwrap();

    let quoted = expand_mentions_in("read @\"notes file.md\"", &dir);
    assert!(quoted
        .text
        .contains("<file path=\"notes file.md\">\nhello\n</file>"));

    let punctuated = expand_mentions_in("summarize @notes.md.", &dir);
    assert!(punctuated.text.contains("<file path=\"notes.md\">"));

    cleanup(&dir);
}

#[test]
fn missing_paths_warn_and_leave_the_prompt_unchanged() {
    let dir = scratch_dir("missing");

    let expanded = expand_mentions_in("check @nope.txt", &dir);

    assert_eq!(expanded.text, "check @nope.txt");
    assert_eq!(expanded.warnings.len(), 1);
    assert!(expanded.warnings[0].contains("nope.txt"));

    cleanup(&dir);
}

#[test]
fn emails_and_stray_at_signs_are_not_mentions() {
    let dir = scratch_dir("not-mentions");

    let email = expand_mentions_in("mail dev@example.com", &dir);
    assert_eq!(email.text, "mail dev@example.com");
    assert!(email.warnings.is_empty());

    let stray = expand_mentions_in("what does @ mean?", &dir);
    assert_eq!(stray.text, "what does @ mean?");
    assert!(stray.warnings.is_empty());

    cleanup(&dir);
}

#[test]
fn mention_can_follow_an_opening_bracket() {
    let dir = scratch_dir("bracket");
    fs::write(dir.join("a.txt"), "alpha").unwrap();

    let expanded = expand_mentions_in("see (@a.txt)", &dir);

    assert!(expanded.text.contains("<file path=\"a.txt\">\nalpha\n</file>"));
    cleanup(&dir);
}

#[test]
fn directories_attach_a_sorted_listing() {
    let dir = scratch_dir("directory");
    fs::create_dir_all(dir.join("src/sub")).unwrap();
    fs::write(dir.join("src/b.txt"), "").unwrap();
    fs::write(dir.join("src/a.txt"), "").unwrap();

    let expanded = expand_mentions_in("@src", &dir);

    assert!(expanded
        .text
        .contains("<directory path=\"src\">\na.txt\nb.txt\nsub/\n</directory>"));
    cleanup(&dir);
}

#[test]
fn duplicate_mentions_attach_once() {
    let dir = scratch_dir("duplicate");
    fs::write(dir.join("a.txt"), "x").unwrap();

    let expanded = expand_mentions_in("@a.txt and @a.txt", &dir);

    assert_eq!(expanded.text.matches("<file path=\"a.txt\">").count(), 1);
    cleanup(&dir);
}

#[test]
fn binary_files_are_skipped() {
    let dir = scratch_dir("binary");
    fs::write(dir.join("blob.bin"), [0u8, 1, 2]).unwrap();

    let expanded = expand_mentions_in("@blob.bin", &dir);

    assert_eq!(expanded.text, "@blob.bin");
    assert_eq!(expanded.warnings.len(), 1);
    assert!(expanded.warnings[0].contains("binary"));

    cleanup(&dir);
}