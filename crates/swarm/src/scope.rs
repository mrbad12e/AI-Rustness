//! Write scopes, compiled once into both surfaces that must agree.
//!
//! A task's `write_scopes` are the *capacity* of a worker: `src/components/**` must
//! mean the same thing to `write_file` and to `bash`. Those are two different
//! mechanisms — a permission `Rule` the file tools consult, and a `bwrap`/seatbelt
//! mount the shell runs inside — and the shell bypasses the policy entirely
//! (`allows_bash` reads the command string, never the child it starts). So the value
//! is compiled here, once, and both consumers read the result:
//!
//! ```text
//! let plan = scope::compile(capability, &task.write_scopes, &root)?;
//! let rules  = plan.rules();   // sessions.permissions for this attempt
//! let mounts = plan.mounts();  // the sandbox's extra binds
//! ```
//!
//! Refusals are the fail-closed reading v1 already takes with `Candidates`: a scope
//! that is absolute, contains `..`, or resolves outside the project root is refused
//! rather than normalised, because the worktree may not exist yet and no canonical
//! path is available to compare against.

use std::path::{Component, Path, PathBuf};

use permissions::{basic_command_rules, AccessGrant, Rule};

use crate::plan::Capability;

/// One checked scope: the pattern as proposed, and the directory a mount covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    /// The glob as it was accepted, relative to the project root.
    pub pattern: String,
    /// The literal directory in front of the first glob metacharacter, absolute.
    ///
    /// A pattern with no literal prefix (`**`, `*.rs`) covers the whole project,
    /// which is honest rather than convenient: that scope *is* the project.
    pub dir: PathBuf,
}

/// The result of compiling one task's capability and scopes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compiled {
    pub root: PathBuf,
    pub capability: Capability,
    pub scopes: Vec<Scope>,
}

/// Why a scope was refused. The codes are the ones the validator reports, so the
/// compile failure and the plan audit cannot drift.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeError {
    pub code: &'static str,
    pub detail: String,
}

impl std::fmt::Display for ScopeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.code, self.detail)
    }
}

impl ScopeError {
    fn new(code: &'static str, detail: impl Into<String>) -> Self {
        Self {
            code,
            detail: detail.into(),
        }
    }
}

/// Compiles a capability and its scopes against the project root.
///
/// `RepoWrite` with no scopes is a refusal, not "the whole project": the empty list
/// comes from a plan that never said what it would touch, and reading it as unlimited
/// is the widening this whole slice exists to remove.
pub fn compile(
    capability: Capability,
    scopes: &[String],
    root: &Path,
) -> Result<Compiled, ScopeError> {
    let root = root.to_path_buf();
    if !capability.writes() {
        if !scopes.is_empty() {
            return Err(ScopeError::new(
                "write-without-scope",
                format!(
                    "capability {capability} declares write scopes ({}), so it is not read-only",
                    scopes.join(", ")
                ),
            ));
        }
        return Ok(Compiled {
            root,
            capability,
            scopes: Vec::new(),
        });
    }
    if scopes.is_empty() {
        return Err(ScopeError::new(
            "write-without-scope",
            format!("capability {capability} needs at least one write scope"),
        ));
    }
    let mut compiled = Vec::with_capacity(scopes.len());
    for scope in scopes {
        compiled.push(check_scope(scope, &root)?);
    }
    Ok(Compiled {
        root,
        capability,
        scopes: compiled,
    })
}

/// Checks one scope and derives the directory a mount can bind.
fn check_scope(scope: &str, root: &Path) -> Result<Scope, ScopeError> {
    let trimmed = scope.trim();
    if trimmed.is_empty() {
        return Err(ScopeError::new(
            "write-scope-escape",
            "a write scope is empty",
        ));
    }
    let path = Path::new(trimmed);
    if path.is_absolute() {
        return Err(ScopeError::new(
            "write-scope-escape",
            format!("write scope {trimmed:?} is absolute; it must be relative to the project root"),
        ));
    }
    if path.components().any(|component| {
        matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) {
        return Err(ScopeError::new(
            "write-scope-escape",
            format!("write scope {trimmed:?} escapes the project root"),
        ));
    }
    let dir = literal_prefix(trimmed);
    let joined = if dir.is_empty() {
        root.to_path_buf()
    } else {
        root.join(&dir)
    };
    if !joined.starts_with(root) {
        return Err(ScopeError::new(
            "write-scope-escape",
            format!("write scope {trimmed:?} escapes the project root"),
        ));
    }
    Ok(Scope {
        pattern: trimmed.to_string(),
        dir: joined,
    })
}

/// The path components before the first glob metacharacter, as a relative path.
///
/// `src/components/**` → `src/components`; `**` and `*.rs` → empty, because nothing
/// in front of them is literal. Splitting on the separator rather than scanning the
/// string keeps a component such as `a[1]` from being mistaken for a character class.
fn literal_prefix(pattern: &str) -> PathBuf {
    let mut prefix = PathBuf::new();
    for component in pattern.split(['/', '\\']) {
        if component.is_empty() || component.contains(['*', '?', '[', ']', '{', '}']) {
            break;
        }
        prefix.push(component);
    }
    prefix
}

impl Compiled {
    /// The permission rules a worker attempt's session gets.
    ///
    /// Prepended to whatever else the session holds, because the policy is
    /// first-match-wins: a workspace allow placed after a `/**` deny would never
    /// decide anything.
    ///
    /// The read surface is the same shape the default profile uses — the bare
    /// root, the absolute subtree, a blanket `/**` deny, then a relative `**`
    /// allow behind it. The bare root is what `list_dir(root)` needs; the
    /// relative twin is what lets a model name `src/main.rs`, since glob matching
    /// is textual. Putting the twin *behind* the deny is what keeps it from also
    /// matching `/etc/passwd`. The shell surface is the shared
    /// [`basic_command_rules`], so a worker without a named agent can run
    /// `git diff` and the basic shell commands instead of having every command
    /// refused by the default-deny command axis.
    pub fn rules(&self) -> Vec<Rule> {
        let root = self.root.display().to_string();
        let mut rules = match self.capability {
            Capability::RepoWrite => {
                let mut rules = Vec::new();
                if self.scopes.iter().any(|scope| scope.dir == self.root) {
                    // A scope that covers the root is a write bind of the whole
                    // project; the pattern would be an allow of `root/**`, which is
                    // the same thing said less clearly.
                    rules.push(Rule::allow_write(format!("{root}/**")));
                    rules.push(Rule::allow_read(format!("{root}/**")));
                } else {
                    for scope in &self.scopes {
                        rules.push(Rule::allow_write(format!(
                            "{root}/{}",
                            scope.pattern.trim_start_matches('/')
                        )));
                        rules.push(Rule::allow_read(format!(
                            "{root}/{}",
                            scope.pattern.trim_start_matches('/')
                        )));
                    }
                    // Reading is not scoped: a writer must see what it is editing.
                    rules.push(Rule::allow_read(format!("{root}/**")));
                }
                rules.push(Rule::allow_tool("write_file"));
                rules.push(Rule::allow_tool("str_replace"));
                rules.push(Rule::allow_tool("read_file"));
                rules.push(Rule::allow_tool("read_lines"));
                rules.push(Rule::allow_tool("list_dir"));
                rules.push(Rule::allow_tool("find_files"));
                rules.push(Rule::allow_tool("grep"));
                rules.push(Rule::allow_tool("bash"));
                rules.extend(basic_command_rules());
                rules
            }
            Capability::RepoReadonly => {
                let mut rules = vec![
                    Rule::allow_read(root.clone()),
                    Rule::allow_read(format!("{root}/**")),
                    // The blanket deny precedes the relative twin: `**` also
                    // matches an absolute path, so the order is what keeps
                    // `/etc/passwd` out while `src/main.rs` stays readable.
                    Rule::deny_read("/**"),
                    Rule::allow_read("**"),
                    Rule::allow_tool("read_file"),
                    Rule::allow_tool("read_lines"),
                    Rule::allow_tool("list_dir"),
                    Rule::allow_tool("find_files"),
                    Rule::allow_tool("grep"),
                    Rule::allow_tool("bash"),
                    Rule::allow_tool("mailbox_send"),
                ];
                rules.extend(basic_command_rules());
                rules
            }
            Capability::WebReadonly => vec![
                Rule::allow_tool("web_search"),
                Rule::allow_tool("web_fetch"),
                Rule::allow_tool("mailbox_send"),
            ],
            Capability::NoTools => Vec::new(),
        };
        // Unmatched tools are allowed even on a default-deny policy.
        rules.push(Rule::deny_tool("*"));
        rules
    }

    /// The sandbox mounts the attempt's `bash` runs inside.
    ///
    /// Only writes produce a mount: the project root is already bound read-only by
    /// [`crate::scope`]'s counterpart in `tools::sandbox`, so a read-only capability
    /// adds nothing. Each scope's literal directory is bound read-write, and `/tmp`
    /// is the attempt's own tmpfs (the sandbox owns that decision, not this value).
    pub fn mounts(&self) -> Vec<AccessGrant> {
        if !self.capability.writes() {
            return Vec::new();
        }
        let mut mounts: Vec<AccessGrant> = Vec::new();
        for scope in &self.scopes {
            let path = scope.dir.display().to_string();
            if mounts.iter().any(|grant| grant.path == path) {
                continue;
            }
            mounts.push(AccessGrant::write(path));
        }
        mounts
    }
}

/// Whether two write scopes overlap, by glob-prefix.
///
/// Two scopes overlap when one's literal directory is the other's or inside it. It is
/// deliberately a prefix test rather than a full glob intersection: the cases that
/// matter are directory scopes, and a refusal the validator can *prove* is the only
/// kind worth making.
pub fn overlap(a: &str, b: &str) -> Option<String> {
    let left = literal_prefix(a.trim());
    let right = literal_prefix(b.trim());
    if left.starts_with(&right) {
        return Some(if right.as_os_str().is_empty() {
            format!("the whole project (via {b:?})")
        } else {
            right.display().to_string()
        });
    }
    if right.starts_with(&left) {
        return Some(if left.as_os_str().is_empty() {
            format!("the whole project (via {a:?})")
        } else {
            left.display().to_string()
        });
    }
    None
}
