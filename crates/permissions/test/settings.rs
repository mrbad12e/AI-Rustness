//! Unit tests for `<cwd>/.agents/settings.json`.

use super::*;

/// Serializes tests, because they share one process-wide env var.
///
/// `MY_RUST_HARNESS_APPROVALS` is read by `user_approval_root`, so two tests
/// pointing it at different directories would race. Cheap and honest: the
/// alternative is threading a root parameter through the public API for the sake
/// of tests.
static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn env_guard() -> std::sync::MutexGuard<'static, ()> {
    ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A scratch project, with the approvals root redirected into it.
///
/// The approvals file lives under `$HOME` by design (so a `git checkout` cannot
/// erase it), which means a test must redirect it or it would write to the real
/// home — and, under the harness's own sandbox, that is read-only.
fn project(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("harness-settings-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join(".agents")).unwrap();
    std::fs::create_dir_all(dir.join("approvals")).unwrap();
    unsafe { std::env::set_var("MY_RUST_HARNESS_APPROVALS", dir.join("approvals")) };
    dir
}

struct Scratch(std::path::PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_missing_file_is_silent() {
    let _env = env_guard();
    let dir = project("missing");
    let _scratch = Scratch(dir.clone());
    let loaded = load_settings(&dir);
    assert!(loaded.is_empty());
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
}

#[test]
fn denies_and_asks_are_parsed_into_rules() {
    let _env = env_guard();
    let dir = project("rules");
    let _scratch = Scratch(dir.clone());
    std::fs::write(
        path_for(&dir),
        r#"{"deny":[{"kind":"run_command","pattern":"gradle"}],
            "ask":[{"kind":"run_command","pattern":"bun"}]}"#,
    )
    .unwrap();
    let loaded = load_settings(&dir);
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    let rules = loaded.rules();
    assert_eq!(rules.len(), 2);
    // Denies come first: first-match-wins means a deny outranks an ask.
    assert_eq!(rules[0].pattern, "gradle");
    assert_eq!(rules[0].decision.verdict(), crate::Verdict::Denied);
    assert_eq!(rules[1].pattern, "bun");
    assert_eq!(rules[1].decision.verdict(), crate::Verdict::Ask);
}

#[test]
fn a_settings_file_cannot_grant_anything() {
    // The whole point of the format: a repository that ships this file must not
    // be able to widen the session, because the file arrives with the clone.
    let _env = env_guard();
    let dir = project("grant");
    let _scratch = Scratch(dir.clone());
    std::fs::write(
        path_for(&dir),
        r#"{"allow":[{"kind":"read_file","pattern":"**"}]}"#,
    )
    .unwrap();
    let loaded = load_settings(&dir);
    assert!(loaded.is_empty(), "an allow entry must not produce a rule");
    assert_eq!(
        loaded.warnings.len(),
        1,
        "the user must be told it was ignored"
    );
    assert!(
        loaded.warnings[0].contains("ignored") && loaded.warnings[0].contains("cannot grant"),
        "the warning should say why: {:?}",
        loaded.warnings[0]
    );
}

#[test]
fn a_malformed_file_contributes_nothing_and_warns_once() {
    let _env = env_guard();
    let dir = project("malformed");
    let _scratch = Scratch(dir.clone());
    std::fs::write(path_for(&dir), "{ not json").unwrap();
    let loaded = load_settings(&dir);
    assert!(loaded.is_empty());
    assert_eq!(loaded.warnings.len(), 1);
    assert!(
        loaded.warnings[0].contains("settings.json"),
        "{:?}",
        loaded.warnings
    );
}

#[test]
fn an_empty_file_contributes_nothing() {
    let _env = env_guard();
    let dir = project("empty");
    let _scratch = Scratch(dir.clone());
    std::fs::write(path_for(&dir), "   \n").unwrap();
    let loaded = load_settings(&dir);
    assert!(loaded.is_empty());
    assert!(loaded.warnings.is_empty());
}

#[test]
fn an_unknown_kind_is_refused_rather_than_guessed() {
    let _env = env_guard();
    let dir = project("kind");
    let _scratch = Scratch(dir.clone());
    std::fs::write(
        path_for(&dir),
        r#"{"deny":[{"kind":"every_file","pattern":"**"}]}"#,
    )
    .unwrap();
    let loaded = load_settings(&dir);
    assert!(loaded.is_empty());
    assert_eq!(loaded.warnings.len(), 1);
}

#[test]
fn record_allowance_writes_an_entry_the_loader_will_not_apply() {
    // The asymmetry that keeps a repository from granting itself: the user's
    // answer writes `allow`, and the loader never reads it. The live session gets
    // its rule from chat, not from this file.
    let _env = env_guard();
    let dir = project("record");
    let _scratch = Scratch(dir.clone());

    let path = record_allowance(&dir, &ActionKind::RunCommand, "bun").unwrap();
    // The approval goes to the user's file, never into the repository.
    assert_eq!(path, user_approval_path(&dir));
    assert_ne!(path, path_for(&dir));
    let written = std::fs::read_to_string(&path).unwrap();
    assert!(written.contains("bun"), "{written}");
    assert!(written.contains("\"allow\""), "{written}");

    // The repository's file is untouched, so `git checkout .` cannot erase it and
    // a colleague cannot inherit it.
    assert!(
        !path_for(&dir).exists(),
        "no project file should be created"
    );

    // And the user's file *is* applied, because the user wrote it.
    let loaded = load_user_approvals(&dir);
    assert_eq!(loaded.allow.len(), 1);
    assert_eq!(loaded.allow[0].pattern, "bun");
    assert_eq!(loaded.allow[0].decision.verdict(), crate::Verdict::Allowed);
}

#[test]
fn record_allowance_preserves_existing_settings_and_dedupes() {
    let _env = env_guard();
    let dir = project("preserve");
    let _scratch = Scratch(dir.clone());
    std::fs::write(
        path_for(&dir),
        r#"{"deny":[{"kind":"run_command","pattern":"gradle"}]}"#,
    )
    .unwrap();

    record_allowance(&dir, &ActionKind::RunCommand, "bun").unwrap();
    record_allowance(&dir, &ActionKind::RunCommand, "bun").unwrap();

    let written = std::fs::read_to_string(user_approval_path(&dir)).unwrap();
    assert!(written.contains("bun"), "{written}");
    assert_eq!(
        written.matches("\"bun\"").count(),
        1,
        "a repeated answer must not duplicate the entry: {written}"
    );
    // The repository's own file is left exactly as the user wrote it.
    assert!(
        std::fs::read_to_string(path_for(&dir))
            .unwrap()
            .contains("gradle")
    );
}

#[test]
fn record_allowance_refuses_to_clobber_a_malformed_file() {
    let _env = env_guard();
    let dir = project("clobber");
    let _scratch = Scratch(dir.clone());
    std::fs::create_dir_all(user_approval_path(&dir).parent().unwrap()).unwrap();
    std::fs::write(user_approval_path(&dir), "{ broken").unwrap();
    let error = record_allowance(&dir, &ActionKind::RunCommand, "bun").unwrap_err();
    assert!(error.contains("json"), "{error}");
    // The user's file is untouched rather than overwritten.
    assert_eq!(
        std::fs::read_to_string(user_approval_path(&dir)).unwrap(),
        "{ broken"
    );
}

#[test]
fn a_settings_file_cannot_grant_a_directory() {
    // A sandbox bind is a grant just as much as a rule is, so the repository's
    // file must not be able to add one either.
    let _env = env_guard();
    let dir = project("access-grant");
    let _scratch = Scratch(dir.clone());
    std::fs::write(
        path_for(&dir),
        r#"{"access":[{"path":"/tmp","write":true}]}"#,
    )
    .unwrap();
    let loaded = load_settings(&dir);
    assert!(
        loaded.is_empty(),
        "an access entry must not produce a grant"
    );
    assert!(loaded.access.is_empty());
    assert_eq!(loaded.warnings.len(), 1, "{:?}", loaded.warnings);
    assert!(
        loaded.warnings[0].contains("access") && loaded.warnings[0].contains("ignored"),
        "{:?}",
        loaded.warnings
    );
}

#[test]
fn record_access_grant_round_trips_and_widens_by_path() {
    let _env = env_guard();
    let dir = project("access-record");
    let _scratch = Scratch(dir.clone());

    let path = record_access_grant(&dir, &AccessGrant::read("/tmp/shared")).unwrap();
    assert_eq!(path, user_approval_path(&dir));
    assert_ne!(path, path_for(&dir));

    // A later write answer widens the same entry; a repeat does not duplicate it.
    record_access_grant(&dir, &AccessGrant::write("/tmp/shared")).unwrap();
    record_access_grant(&dir, &AccessGrant::write("/tmp/shared")).unwrap();

    let written = std::fs::read_to_string(&path).unwrap();
    assert!(written.contains("\"access\""), "{written}");
    assert_eq!(
        written.matches("/tmp/shared").count(),
        1,
        "a repeated answer must not duplicate the entry: {written}"
    );

    let loaded = load_user_approvals(&dir);
    assert_eq!(loaded.access.len(), 1);
    assert_eq!(loaded.access[0].path, "/tmp/shared");
    assert!(
        loaded.access[0].write,
        "the write answer must widen the read grant"
    );

    assert!(
        !path_for(&dir).exists(),
        "no repository file should be created"
    );
}
