//! `@workflow:<name>` is an invocation, not an attachment: `mentions` reports
//! the name and removes the token, and the caller composes the recipe prompt.
//! These pin the namespace ordering (resolve before the filesystem fallback) and
//! the unknown-name behaviour.

use super::*;

/// A temp directory that removes itself even when a test panics.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl std::ops::Deref for Scratch {
    type Target = PathBuf;
    fn deref(&self) -> &PathBuf {
        &self.0
    }
}

fn scratch(name: &str) -> Scratch {
    let dir = std::env::temp_dir().join(format!(
        "my-rust-harness-mentions-workflows-{}-{}",
        std::process::id(),
        name
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    Scratch(dir)
}

#[test]
fn a_workflow_mention_reports_the_name_and_removes_the_token() {
    let dir = scratch("workflow-invoke");
    let workflows = [WorkflowInfo::new("smoke", "run the smoke checks")];

    let expanded = expand_mentions_all(
        "@workflow:smoke do it now",
        &dir,
        &[],
        &[],
        &[],
        &workflows,
    );

    assert_eq!(expanded.workflows, vec!["smoke"]);
    assert!(expanded.warnings.is_empty(), "{:?}", expanded.warnings);
    // Nothing is attached for a workflow: the caller builds the recipe block.
    assert!(!expanded.text.contains("<workflow"), "{}", expanded.text);
    assert_eq!(expanded.text.trim(), "do it now");
    drop(dir);
}

#[test]
fn an_unknown_workflow_warns_and_leaves_the_token() {
    let dir = scratch("workflow-missing");
    let expanded = expand_mentions_all("@workflow:nope do it", &dir, &[], &[], &[], &[]);

    assert!(expanded.workflows.is_empty());
    assert_eq!(expanded.warnings.len(), 1);
    assert!(expanded.warnings[0].contains("no workflow named 'nope'"));
    // The raw token survives so the model still sees what was typed.
    assert!(expanded.text.contains("@workflow:nope"));
    drop(dir);
}

#[test]
fn a_workflow_mention_does_not_shadow_a_file_named_workflow_colon_x() {
    // `workflow:` is a namespace checked before the filesystem, exactly like
    // `mcp:` and `skill:`: a path containing `:` must not be reachable as a
    // workflow.
    let dir = scratch("workflow-namespace");
    fs::write(dir.join("workflow:x"), "not a workflow").unwrap();
    let workflows = [WorkflowInfo::new("x", "run x")];

    let expanded = expand_mentions_all("@workflow:x", &dir, &[], &[], &[], &workflows);

    assert_eq!(expanded.workflows, vec!["x"]);
    assert_eq!(expanded.workflows[0], "x");
    drop(dir);
}

#[test]
fn workflow_target_rejects_empty_and_slashes() {
    // `workflow_target` is private to `expand`; these behaviours are pinned
    // through `expand_mentions_all`, exactly as `skill_target` is in `skills.rs`.
    // An empty name is not a namespace and is never resolved.
    let dir = scratch("workflow-empty");
    let workflows = [WorkflowInfo::new("smoke", "run the smoke checks")];
    let expanded = expand_mentions_all("@workflow: do it", &dir, &[], &[], &[], &workflows);
    assert_eq!(expanded.workflows, Vec::<String>::new());
    assert!(expanded.text.contains("@workflow: do it"));
    drop(dir);

    // A name containing `/` is not a namespace and falls through to the
    // filesystem, where it cannot resolve as a path either.
    let dir = scratch("workflow-slash");
    let expanded = expand_mentions_all("@workflow:a/b do it", &dir, &[], &[], &[], &workflows);
    assert_eq!(expanded.workflows, Vec::<String>::new());
    assert!(expanded.text.contains("@workflow:a/b"));
    drop(dir);

    // A valid name resolves.
    let dir = scratch("workflow-valid");
    let expanded = expand_mentions_all("@workflow:smoke do it", &dir, &[], &[], &[], &workflows);
    assert_eq!(expanded.workflows, vec!["smoke"]);
    assert_eq!(expanded.text.trim(), "do it");
    drop(dir);
}
