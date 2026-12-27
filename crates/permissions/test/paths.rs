//! Unit tests for path resolution.

use super::*;

#[test]
fn a_leading_tilde_expands_and_a_bare_one_is_the_home_directory() {
    let home = crate::home_dir();
    if home.is_empty() {
        // No home directory: `~` must be left alone rather than guessed at.
        assert_eq!(expand_tilde("~/x"), "~/x");
        assert_eq!(expand_tilde("~"), "~");
        return;
    }
    assert_eq!(expand_tilde("~/x"), format!("{home}/x"));
    assert_eq!(expand_tilde("~"), home);
}

#[test]
fn home_variables_expand_only_as_the_first_component() {
    let home = crate::home_dir();
    for prefix in ["$HOME", "${HOME}"] {
        let path = format!("{prefix}/path/to/binary-folder/");
        if home.is_empty() {
            assert_eq!(expand_tilde(prefix), prefix);
        } else {
            assert_eq!(expand_tilde(prefix), home);
            assert_eq!(resolve_path(&path), resolve_path("~/path/to/binary-folder"));
        }
    }
    for literal in ["$HOMEWORK/bin", "dir/$HOME/bin", "$OTHER/bin", "${HOME}x"] {
        assert_eq!(expand_tilde(literal), literal);
    }
}

#[test]
fn a_tilde_that_is_not_the_whole_first_component_is_left_alone() {
    // Another user's home is not ours to resolve, and `~` mid-path is a filename.
    assert_eq!(expand_tilde("~bob/x"), "~bob/x");
    assert_eq!(expand_tilde("/tmp/~backup"), "/tmp/~backup");
    assert_eq!(expand_tilde("a/~/b"), "a/~/b");
}

#[test]
fn surrounding_whitespace_is_ignored() {
    assert_eq!(expand_tilde("  /tmp/x  "), "/tmp/x");
}

#[test]
fn dot_segments_are_folded() {
    assert_eq!(expand_tilde("/a/./b"), "/a/b");
    assert_eq!(expand_tilde("/a/b/../c"), "/a/c");
    assert_eq!(expand_tilde("/../a"), "/a", "`/..` is `/`");
}

#[test]
fn a_relative_escape_is_not_silently_dropped() {
    // Folding `a/../../etc` to `etc` would report a path outside the project as
    // if it were inside it, which is the bypass this matters for.
    assert_eq!(expand_tilde("a/../../etc/passwd"), "../etc/passwd");
    assert_eq!(expand_tilde("../../etc/passwd"), "../../etc/passwd");
}

#[test]
fn a_path_target_holds_both_forms() {
    let target = PathTarget::new("~/x/../y");
    assert_eq!(target.requested(), "~/x/../y");
    assert_eq!(target.resolved(), &resolve_path("~/x/../y"));
    assert_eq!(target.to_string(), target.resolved());
}

#[test]
fn an_empty_path_resolves_to_the_working_directory() {
    assert_eq!(expand_tilde(""), ".");
    assert_eq!(
        resolve_path(""),
        std::env::current_dir().unwrap().to_string_lossy()
    );
}

#[test]
fn a_relative_path_resolves_to_an_absolute_one() {
    let resolved = resolve_path("crates/permissions/src/lib.rs");
    assert!(
        resolved.starts_with('/'),
        "resolve_path must return an absolute path, got {resolved}"
    );
    assert!(resolved.ends_with("crates/permissions/src/lib.rs"));
}

#[test]
fn an_existing_path_is_canonicalized_including_symlinks() {
    let dir = std::env::temp_dir().join(format!("harness-paths-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let target = dir.join("real.txt");
    std::fs::write(&target, "x").unwrap();
    let link = dir.join("link.txt");
    std::os::unix::fs::symlink(&target, &link).unwrap();

    let resolved = resolve_path(link.to_str().unwrap());
    let expected = target.canonicalize().unwrap();
    assert_eq!(
        std::path::Path::new(&resolved),
        expected.as_path(),
        "a symlink must resolve to its target so the policy judges the real file"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_path_that_does_not_exist_yet_still_resolves_through_its_parent() {
    let dir = std::env::temp_dir().join(format!("harness-paths-new-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let missing = dir.join("not-yet.txt");
    let resolved = resolve_path(missing.to_str().unwrap());
    assert_eq!(
        resolved,
        missing.to_string_lossy(),
        "the tail is kept as written"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_link_in_the_parent_of_a_new_file_is_still_followed() {
    // The reason the walk exists: `write_file` to a path through a symlinked
    // directory must be judged inside the real target, not inside the link.
    let dir = std::env::temp_dir().join(format!("harness-paths-parent-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let real = dir.join("real");
    std::fs::create_dir_all(&real).unwrap();
    let link = dir.join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();

    let resolved = resolve_path(link.join("new.txt").to_str().unwrap());
    assert_eq!(
        std::path::Path::new(&resolved),
        real.canonicalize().unwrap().join("new.txt").as_path()
    );

    let _ = std::fs::remove_dir_all(&dir);
}
