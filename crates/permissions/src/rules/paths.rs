//! Resolving the path a model asked about into the path the filesystem will use.
//!
//! Rules match text, but `std::fs` resolves the path the kernel resolves. Any gap
//! between the two is a permission bypass, and there were two of them:
//!
//! - **`~` was not a path at all.** Nothing expanded it, so `read_file("~/.agents/x")`
//!   failed with ENOENT while the model had no way to learn the real home
//!   directory, and a model that guessed wrong (`/home/user` on a machine where
//!   home is `/mnt/drive/user`) burned calls guessing. Worse, the literal string
//!   `~/.agents/config.json` does not start with `/`, so `deny_read("/**")` never
//!   matched it and the policy allowed it.
//! - **Symlinks were invisible to the rules.** `read_file("/tmp/link")` matched
//!   the `/tmp/**` allow, and then the kernel followed `link` to a file outside
//!   every root. Only canonicalizing the path first makes what the policy sees
//!   and what `fs` opens the same thing.
//!
//! [`resolve_path`] closes both by returning the **canonical absolute** form, and
//! callers use that one form both for the permission check and for the operation.

use std::path::{Component, Path, PathBuf};

/// One path as the model asked for it, and the same path as the filesystem will
/// use it.
///
/// Both forms are the point: the policy judges the raw target *and* the resolved
/// one, so a caller needs both and cannot afford to lose either.
#[derive(Debug, Clone)]
pub struct PathTarget {
    requested: String,
    resolved: String,
}

impl PathTarget {
    /// Expands `~`, folds `.`/`..`, makes the result absolute and canonicalizes
    /// it. Nothing is created and no rule is consulted.
    pub fn new(requested: &str) -> Self {
        Self {
            requested: requested.to_string(),
            resolved: resolve(requested),
        }
    }

    /// The path as it was asked for.
    pub fn requested(&self) -> &str {
        &self.requested
    }

    /// The path in the form the filesystem will actually use, for the policy to
    /// judge.
    pub fn resolved(&self) -> &str {
        &self.resolved
    }
}

impl std::fmt::Display for PathTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.resolved)
    }
}

/// Expands a leading `~` and folds `.`/`..`, without touching the filesystem.
///
/// Only a leading `~` is special, and only as a whole first component: `~` and
/// `~/x` expand, while `~bob/x` is left alone because the harness has no business
/// reading another user's home. A `~` anywhere else is an ordinary filename
/// character.
///
/// An unknown home directory leaves `~` in place rather than guessing, which
/// keeps the result the honest failure it is today instead of a path that
/// silently points somewhere wrong.
pub fn expand_tilde(path: &str) -> String {
    let trimmed = path.trim();
    let home = super::defaults::home_dir();

    let expanded = if home.is_empty() {
        trimmed.to_string()
    } else if trimmed == "~" {
        home
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        format!("{}/{}", home.trim_end_matches('/'), rest)
    } else {
        trimmed.to_string()
    };

    let normalized = fold_components(Path::new(&expanded));
    if normalized.as_os_str().is_empty() {
        return ".".to_string();
    }
    normalized.to_string_lossy().to_string()
}

/// The path in the form the filesystem will actually use, for the policy to judge.
///
/// This is [`expand_tilde`], made absolute and canonicalized, so a symlink or a
/// bind mount cannot make the rules approve one path while `fs` opens another.
/// `fs` resolves the *deepest part that exists*, which is why the walk stops
/// there:
///
/// - a path that fully exists canonicalizes in one call, symlinks included;
/// - a path that does not exist yet (`write_file` to a new file) is still
///   resolved through its longest existing ancestor, so
///   `/tmp/link-to-elsewhere/new-file` is judged inside the link's real target
///   rather than inside `/tmp`. The missing tail is re-appended unchanged, since
///   a component that does not exist cannot be a symlink.
///
/// A path with no existing prefix at all (or one that cannot be read) falls back
/// to the absolute lexical form: the operation will fail with the same
/// ENOENT/EACCES the user would see, so there is nothing to approve, and
/// inventing a target would be worse than the raw string.
pub fn resolve_path(path: &str) -> String {
    resolve(path)
}

fn resolve(path: &str) -> String {
    let expanded = expand_tilde(path);
    let absolute = absolutize(&expanded);

    if let Ok(canonical) = absolute.canonicalize() {
        return canonical.to_string_lossy().to_string();
    }

    // Walk out to the longest prefix that exists, then put the rest back.
    let mut existing = absolute.as_path();
    let mut remainder: Vec<&std::ffi::OsStr> = Vec::new();
    while let Some(parent) = existing.parent() {
        if parent == existing {
            break;
        }
        if let Some(name) = existing.file_name() {
            remainder.push(name);
        }
        existing = parent;
        if let Ok(canonical) = existing.canonicalize() {
            let mut rebuilt = canonical;
            for name in remainder.iter().rev() {
                rebuilt.push(name);
            }
            return rebuilt.to_string_lossy().to_string();
        }
    }
    absolute.to_string_lossy().to_string()
}

/// Joins a relative path onto the process working directory, which is what every
/// `fs` call in the tools would do with the same string.
fn absolutize(path: &str) -> PathBuf {
    let candidate = Path::new(path);
    if candidate.is_absolute() {
        return candidate.to_path_buf();
    }
    match std::env::current_dir() {
        Ok(cwd) => cwd.join(candidate),
        Err(_) => candidate.to_path_buf(),
    }
}

/// Folds `.` and `..` textually.
///
/// The `depth` counter is what keeps this honest: `..` only cancels a real name.
/// Collapsing a relative path without it would turn `a/../../etc/passwd` into
/// `etc/passwd`, which reads as "inside the project" — the exact bypass this
/// module exists to prevent. So an escape that climbs past the start is kept
/// visible, and `..` at the root is dropped because `/..` is `/`.
fn fold_components(path: &Path) -> PathBuf {
    let mut folded = PathBuf::new();
    let mut depth: usize = 0;
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if depth > 0 {
                    folded.pop();
                    depth -= 1;
                } else if !folded.has_root() {
                    folded.push("..");
                }
            }
            Component::RootDir | Component::Prefix(_) => {
                folded.push(component);
                depth = 0;
            }
            Component::Normal(name) => {
                folded.push(name);
                depth += 1;
            }
        }
    }
    folded
}

#[cfg(test)]
#[path = "../../test/paths.rs"]
mod tests;
