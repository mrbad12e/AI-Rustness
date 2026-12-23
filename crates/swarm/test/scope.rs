//! `scope::compile`: one value, two surfaces, and the refusals that keep it honest.
//!
//! The point of these tests is that the *same* compile yields both the permission
//! rules and the sandbox mounts, so a plan cannot be enforced for `write_file` and not
//! for `bash` (which bypasses the policy entirely and is bounded only by its mounts).

use std::path::{Path, PathBuf};

use crate::{Capability, compile_scope, scope::overlap};

fn root() -> PathBuf {
    PathBuf::from("/project")
}

fn compiled(scopes: &[&str]) -> crate::Compiled {
    let scopes: Vec<String> = scopes.iter().map(|scope| scope.to_string()).collect();
    compile_scope(Capability::RepoWrite, &scopes, &root()).expect("the scopes are valid")
}

#[test]
fn no_tools_denies_even_unlisted_tools() {
    use permissions::{Action, Policy, Verdict};

    let rules = compile_scope(Capability::NoTools, &[], &root())
        .unwrap()
        .rules();
    let policy = Policy::allow_all().with_rules(rules);
    for name in ["read_file", "bash", "mailbox_send", "future_tool"] {
        assert_eq!(
            policy.allows(&Action::tool(name)).unwrap(),
            Verdict::Denied,
            "{name}"
        );
    }
}

#[test]
fn a_write_scope_becomes_a_rule_and_a_mount() {
    let plan = compiled(&["src/components/**"]);
    assert_eq!(plan.scopes.len(), 1);
    assert_eq!(plan.scopes[0].dir, Path::new("/project/src/components"));

    let rules = plan.rules();
    // The file-tool surface: an allow on the compiled pattern, placed here so the
    // caller prepends it ahead of any `/**` deny.
    assert!(
        rules
            .iter()
            .any(|rule| rule.is_allow() && rule.pattern == "/project/src/components/**"),
        "{rules:?}"
    );
    // The shell surface: a read-write bind of the literal directory, which is what
    // confines a granted interpreter.
    let mounts = plan.mounts();
    assert_eq!(mounts.len(), 1);
    assert_eq!(mounts[0].path, "/project/src/components");
    assert!(mounts[0].write);
}

#[test]
fn a_read_only_capability_mounts_nothing_and_refuses_scopes() {
    let plan = compile_scope(Capability::RepoReadonly, &[], &root()).unwrap();
    assert!(
        plan.mounts().is_empty(),
        "the project is already bound read-only"
    );
    let error =
        compile_scope(Capability::RepoReadonly, &["src/**".to_string()], &root()).unwrap_err();
    assert_eq!(error.code, "write-without-scope");
}

#[test]
fn a_read_only_capability_reads_the_root_relatively_and_runs_basic_commands() {
    use permissions::{Action, Policy, Verdict};

    let rules = compile_scope(Capability::RepoReadonly, &[], &root())
        .unwrap()
        .rules();
    let policy = Policy::new().with_rules(rules);
    // The three denials a worker without a named agent used to hit.
    assert_eq!(
        policy.allows(&Action::read_file("/project")).unwrap(),
        Verdict::Allowed
    );
    assert_eq!(
        policy
            .allows(&Action::read_file("/project/src/main.rs"))
            .unwrap(),
        Verdict::Allowed
    );
    assert_eq!(
        policy.allows(&Action::read_file("src/main.rs")).unwrap(),
        Verdict::Allowed
    );
    assert_eq!(
        policy.allows_bash("df -h").unwrap().verdict,
        Verdict::Allowed
    );
    // Version control left the basic profile, so a worker without an approver
    // cannot use it: `ask` is a refusal there.
    assert_eq!(
        policy.allows_bash("git diff -- src").unwrap().verdict,
        Verdict::Ask
    );
    // The relative twin is behind the blanket deny, so it cannot reach outside.
    assert_eq!(
        policy.allows(&Action::read_file("/etc/passwd")).unwrap(),
        Verdict::Denied
    );
    // A language runtime is not in the basic list, and a worker has no approver.
    assert_eq!(
        policy.allows_bash("cargo test").unwrap().verdict,
        Verdict::Ask
    );
}

#[test]
fn a_write_capability_with_no_scope_is_refused_rather_than_unlimited() {
    let error = compile_scope(Capability::RepoWrite, &[], &root()).unwrap_err();
    assert_eq!(error.code, "write-without-scope");
    assert!(error.detail.contains("at least one write scope"), "{error}");
}

#[test]
fn a_scope_that_escapes_the_root_is_refused() {
    for escape in ["/etc/**", "../sibling/**", "src/../../sibling/**", ""] {
        let error =
            compile_scope(Capability::RepoWrite, &[escape.to_string()], &root()).unwrap_err();
        assert_eq!(error.code, "write-scope-escape", "{escape:?}: {error}");
    }
}

#[test]
fn a_scope_covering_the_whole_project_writes_the_whole_project() {
    // `**` has no literal prefix, so its mount is the project root. That is the
    // honest reading: the scope *is* the project, and the mount says so instead of
    // silently binding nothing.
    let plan = compiled(&["**"]);
    assert_eq!(plan.scopes[0].dir, root());
    assert_eq!(plan.mounts()[0].path, "/project");
    assert!(
        plan.rules()
            .iter()
            .any(|rule| rule.is_allow() && rule.pattern == "/project/**")
    );
}

#[test]
fn overlap_is_a_prefix_test_with_a_name_for_the_shared_path() {
    assert!(overlap("src/components/**", "src/components/buttons/**").is_some());
    assert_eq!(
        overlap("src/components/**", "src/components/buttons/**").as_deref(),
        Some("src/components")
    );
    assert!(overlap("docs/**", "src/**").is_none());
    // Two different files are disjoint even in one directory: the literal prefix of
    // a file scope is the file, so the test is not fooled by a shared parent.
    assert!(overlap("src/a.rs", "src/b.rs").is_none());
    assert!(overlap("src/a.rs", "src/**").is_some());
}
