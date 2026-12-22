//! Permission checking for model-invoked tools.
//!
//! This crate decides whether a requested action (reading or writing a file,
//! running a command, reaching the network) is allowed under the active policy.
//! It knows nothing about HTTP, SQLite, or the chat wire format, so it can be
//! used by the binary, the TUI, or the tool dispatcher without pulling in
//! those dependencies.
//!
//! A [`Policy`] holds a set of [`Rule`]s. Each rule matches on an action kind
//! and a glob pattern, and grants or denies it. The first matching rule wins;
//! if no rule matches, the policy's default (deny) applies.
//!
//! Example:
//! ```
//! use permissions::{Action, Policy, Rule, Verdict};
//! let policy = Policy::new()
//!     .with_rule(Rule::allow_read("src/*.rs"));
//! assert_eq!(
//!     policy.allows(&Action::read_file("src/lib.rs")).unwrap(),
//!     Verdict::Allowed
//! );
//! ```

pub mod admin;
mod rules;

pub use admin::{
    AdminContext, AdminMode, AdminOperation, AdminOutcome, AdminReply, AdminRequest, AdminSettings,
};
pub use rules::{
    AccessGrant, Action, ActionKind, Approval, ApprovalRequest, Approver, BashVerdict, Command,
    CommandLine, Decision, DenyApprover, Invocation, PathRules, PathTarget, Policy,
    ProjectSettings, Rule, Settings, VAULT_DIR_SUFFIX, basic_command_rules, bounded_rules,
    default_session_rules, expand_tilde, home_dir, load_settings, load_user_approvals,
    parse_programs, path_for, record_access_grant, record_allowance, resolve_path,
    scoped_path_rules, skill_read_rules, user_approval_path, user_approval_root, vault_rules,
};

/// Result of a permission check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Verdict {
    Allowed,
    Ask,
    Denied,
}

impl Verdict {
    /// The stricter of two verdicts: deny wins over ask, ask over allow.
    pub fn combine(self, other: Verdict) -> Verdict {
        if self == Verdict::Denied || other == Verdict::Denied {
            Verdict::Denied
        } else if self == Verdict::Ask || other == Verdict::Ask {
            Verdict::Ask
        } else {
            Verdict::Allowed
        }
    }
}

#[cfg(test)]
#[path = "../test/permissions/mod.rs"]
mod tests;

/// Simple glob matcher supporting `*` (matches anything except `/`), `**`
/// (matches anything including `/`), and `**/` (zero or more directory
/// levels). Single characters match literally.
///
/// Matching is iterative and table-based: a command or URL can be hundreds of
/// kilobytes long, and a recursive matcher would overflow the stack (and an
/// un-memoized one could backtrack exponentially).
fn glob_matches(pattern: &str, text: &str) -> bool {
    let tokens = tokenize(pattern);
    let text = text.as_bytes();
    let mut current = vec![false; text.len() + 1];
    current[0] = true;

    for token in tokens {
        let mut next = vec![false; text.len() + 1];
        match token {
            Token::Literal(literal) => {
                for start in 0..=text.len() {
                    if current[start] && text[start..].starts_with(literal) {
                        next[start + literal.len()] = true;
                    }
                }
            }
            Token::AnySegment => {
                let mut active = false;
                for end in 0..=text.len() {
                    if current[end] {
                        active = true;
                    }
                    if active {
                        next[end] = true;
                    }
                    if end < text.len() && text[end] == b'/' {
                        active = false;
                    }
                }
            }
            Token::AnyPath => {
                let mut active = false;
                for end in 0..=text.len() {
                    if current[end] {
                        active = true;
                    }
                    if active {
                        next[end] = true;
                    }
                }
            }
            Token::AnyDirs => {
                let mut active = false;
                for end in 0..=text.len() {
                    if current[end] {
                        active = true;
                        next[end] = true;
                    }
                    if active && end < text.len() && text[end] == b'/' {
                        next[end + 1] = true;
                    }
                }
            }
        }
        if !next.iter().any(|matched| *matched) {
            return false;
        }
        current = next;
    }
    current[text.len()]
}

enum Token<'a> {
    Literal(&'a [u8]),
    /// `*`: any run of non-`/` bytes.
    AnySegment,
    /// `**`: any run of bytes, including `/`.
    AnyPath,
    /// `**/`: zero or more complete directory prefixes.
    AnyDirs,
}

fn tokenize(pattern: &str) -> Vec<Token<'_>> {
    let bytes = pattern.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'*' {
            let start = index;
            while index < bytes.len() && bytes[index] == b'*' {
                index += 1;
            }
            if index - start >= 2 {
                if index < bytes.len() && bytes[index] == b'/' {
                    tokens.push(Token::AnyDirs);
                    index += 1;
                } else {
                    tokens.push(Token::AnyPath);
                }
            } else {
                tokens.push(Token::AnySegment);
            }
        } else {
            let start = index;
            while index < bytes.len() && bytes[index] != b'*' {
                index += 1;
            }
            tokens.push(Token::Literal(&bytes[start..index]));
        }
    }
    tokens
}
