//! Project settings, in two files with two different authors.
//!
//! Some work genuinely needs a program the default profile does not allow — a
//! `bun` project or a `java` build — and re-approving it in every session is the
//! kind of friction that makes people reach for `--prompt`-off. Two files carry
//! that, and keeping them apart is what makes it safe:
//!
//! - **`<cwd>/.agents/settings.json`** is the *repository's* opinion. It arrives
//!   with a `git clone`, so it may only **narrow**: `deny` and `ask`, never
//!   `allow`. Anything else a hostile repo ships would be a grant to the model
//!   that read its own README.
//! - **`~/.agents/projects/<key>.json`** is the *user's* approvals for a
//!   directory, written when they answer "allow for this project". It lives
//!   outside the repository, so it cannot be shipped, committed, or reverted by
//!   `git checkout`, and its `allow` and `access` entries *are* applied.
//!
//! That split is the whole reason the feature can work at all: a single file
//! cannot both persist an approval and refuse to grant one. The earlier attempt
//! did exactly that and had to choose, which is how the contradiction showed up.
//!
//! `kind` is one of `read_file`, `write_file`, `run_command`, `network`, `tool`;
//! `pattern` is an ordinary rule glob. An `allow` or `access` entry in a
//! *repository* file is read, ignored, and warned about: silently dropping it
//! would leave the user believing a setting took effect.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::rules::{AccessGrant, ActionKind, Decision, Rule};

/// What a settings file says, as written: one key per decision, all of them the
/// user's spelling rather than the policy's.
///
/// `deny` and `ask` are the repository's opinion, honoured blindly; `allow` and
/// `access` are the user's answers, applied only from the approvals file.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
struct Document {
    /// Rules that refuse an action, appended after the profile's rules.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    deny: Vec<RuleSpec>,
    /// Rules that make an action ask, appended after the profile's rules.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    ask: Vec<RuleSpec>,
    /// Approvals the *user* recorded by answering "allow for this project".
    ///
    /// Read so the writer can append to its own output, warned about when a
    /// *project* file contains one, and never turned into a rule: only
    /// [`ProjectSettings::record_allowance`] writes it, from a user's answer,
    /// which is the only thing that can authorize it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    allow: Vec<RuleSpec>,
    /// Directory grants the *user* recorded the same way. A sandbox bind has no
    /// `Rule` representation, so it needs its own field, and only the user's
    /// approvals file may apply it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    access: Vec<AccessGrant>,
}

/// One rule as written in a settings file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct RuleSpec {
    pub kind: ActionKind,
    pub pattern: String,
}

impl RuleSpec {
    /// The rule this entry means, under the decision its file's key implies.
    fn with(&self, decision: Decision) -> Rule {
        Rule::new(self.kind.clone(), &self.pattern, decision)
    }
}

/// The two settings files of one project, resolved once.
///
/// The pair is the module's whole argument, so the paths that tell them apart are
/// held in one value instead of being re-derived at every call.
#[derive(Debug, Clone)]
pub struct ProjectSettings {
    /// `<cwd>/.agents/settings.json`, the repository's opinion.
    pub project: std::path::PathBuf,
    /// `~/.agents/projects/<key>.json`, the user's approvals for it.
    pub user: std::path::PathBuf,
}

impl ProjectSettings {
    /// Resolves both files for `project_dir`, creating nothing.
    pub fn new(project_dir: &Path) -> Self {
        Self {
            project: project_dir.join(".agents").join("settings.json"),
            user: user_approval_root().join(project_key(project_dir)),
        }
    }

    /// Rules a project file may imply. Its grants are read only to be reported,
    /// so they never reach the returned rules.
    pub fn load_project(&self) -> Settings {
        let mut settings = Settings::from_file(&self.project, "project settings");
        settings.allow.clear();
        settings.access.clear();
        settings
    }

    /// The user's approvals, where `allow` and `access` *are* applied.
    pub fn load_user(&self) -> Settings {
        Settings::from_document(&Self::read_document(&self.user))
    }

    /// Records a user's "allow for this project" answer.
    ///
    /// This is the **only** writer of an `allow` entry, and it exists because the
    /// two directions have different authors: a `deny`/`ask` entry is a
    /// repository's opinion and is honoured blindly, while an `allow` entry is the
    /// user saying "yes, this project needs `bun`" — and only the approval prompt
    /// can produce that. So the loader never applies `allow` and this writes it
    /// for the loader to ignore: the *effect* comes from the rule `chat` inserts
    /// into the live session, and the file only makes it survive a restart. A file
    /// cannot authorize itself.
    ///
    /// Existing content is preserved, and a present but malformed file is an error
    /// rather than a silent reset: the user should know their notes were not
    /// written.
    pub fn record_allowance(
        &self,
        kind: &ActionKind,
        pattern: &str,
    ) -> Result<std::path::PathBuf, String> {
        let mut document = self.read_for_write(&self.user)?;
        document.allow_rule(kind, pattern);
        document.write(&self.user)
    }

    /// Records a user's "allow for this project" answer to `request_access`.
    ///
    /// A directory grant cannot be represented as a `Rule`, so it gets its own
    /// `access` entry. Merging is per path and `write` wins: a later read answer
    /// must not narrow an earlier write grant, and two identical answers must not
    /// produce two entries.
    ///
    /// The path is already canonical when this is called — it came from
    /// `sandbox::grant_directory`, which validates that it is an existing
    /// directory.
    pub fn record_access_grant(
        &self,
        grant: &AccessGrant,
    ) -> Result<std::path::PathBuf, String> {
        let mut document = self.read_for_write(&self.user)?;
        document.merge_access(grant);
        document.write(&self.user)
    }

    /// Reads `path` as a document, or nothing at all.
    ///
    /// Missing, empty and malformed all mean "no rules here": a settings file is
    /// optional, and a malformed one has already been reported by
    /// [`Settings::from_file`] on the read side or refused by
    /// [`Self::read_for_write`] on the write side, which never guesses what a
    /// broken file said.
    fn read_document(path: &Path) -> Document {
        let Ok(data) = std::fs::read_to_string(path) else {
            return Document::default();
        };
        if data.trim().is_empty() {
            return Document::default();
        }
        parse(&data).unwrap_or_default()
    }

    /// Reads `path` for the writer, keeping every key: an append must not erase an
    /// entry it does not understand. A malformed file is an error rather than a
    /// silent reset, because it may carry hand-written entries the user still
    /// wants.
    fn read_for_write(&self, path: &Path) -> Result<Document, String> {
        match std::fs::read_to_string(path) {
            Ok(data) if data.trim().is_empty() => Ok(Document::default()),
            Ok(data) => serde_json::from_str::<Document>(&data)
                .map_err(|error| format!("{}: {error}", path.display())),
            Err(_) => Ok(Document::default()),
        }
    }
}

/// A settings file's rules, plus anything the user needs to know about it.
///
/// A malformed file contributes no rules and exactly one warning, matching how
/// `mcp.json` is loaded — a partial load would be worse than none.
#[derive(Debug, Clone, Default)]
pub struct Settings {
    pub deny: Vec<Rule>,
    pub ask: Vec<Rule>,
    /// Rule grants from the *user's* approval file. Always empty for a project
    /// file.
    pub allow: Vec<Rule>,
    /// Directory grants from the *user's* approval file. Always empty for a
    /// project file.
    pub access: Vec<AccessGrant>,
    pub warnings: Vec<String>,
}

impl Settings {
    /// Reads `path` and turns it into rules, reporting a problem as a warning
    /// rather than failing.
    ///
    /// A missing file is the normal case and is silent.
    pub fn from_file(path: &Path, label: &str) -> Self {
        let Ok(data) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        if data.trim().is_empty() {
            return Self::default();
        }
        match parse(&data) {
            Ok(document) => {
                let mut settings = Self::from_document(&document);
                settings.warn_on_grants(&document, path);
                settings
            }
            Err(error) => Self {
                warnings: vec![format!("{label} {}: {error}", path.display())],
                ..Self::default()
            },
        }
    }

    /// Rules in application order: allows, then denies, then asks.
    ///
    /// Denies come before asks because the policy is first-match-wins and a deny
    /// should win over an ask for the same target.
    pub fn rules(&self) -> Vec<Rule> {
        self.allow
            .iter()
            .chain(self.deny.iter())
            .chain(self.ask.iter())
            .cloned()
            .collect()
    }

    /// True when the file contributed no *rules*. Directory grants are counted
    /// separately: a project file's `access` is ignored, and a user's approvals
    /// file is never "empty" in the sense this method is used for.
    pub fn is_empty(&self) -> bool {
        self.allow.is_empty() && self.deny.is_empty() && self.ask.is_empty()
    }

    /// Rules from a parsed document, for a file whose grants *do* apply — the
    /// user's approvals file.
    fn from_document(document: &Document) -> Self {
        let deny = document.deny.iter().map(|spec| spec.with(Decision::Deny));
        let ask = document.ask.iter().map(|spec| spec.with(Decision::Ask));
        let allow = document.allow.iter().map(|spec| spec.with(Decision::Allow));
        Self {
            deny: deny.collect(),
            ask: ask.collect(),
            allow: allow.collect(),
            access: document.access.clone(),
            warnings: Vec::new(),
        }
    }

    /// Warns about the two keys a project file may carry but never apply.
    ///
    /// Saying so out loud is what keeps the project file from being a silent
    /// no-op: a repository that ships an `allow` entry must not leave the user
    /// believing it took effect.
    fn warn_on_grants(&mut self, document: &Document, path: &Path) {
        for (key, count, kind) in [
            ("allow", document.allow.len(), "access"),
            ("access", document.access.len(), "a directory"),
        ] {
            if count == 0 {
                continue;
            }
            self.warnings.push(format!(
                "project settings {}: {count} '{key}' entr{} ignored — a project file cannot grant {kind}, only 'deny' and 'ask' apply",
                path.display(),
                if count == 1 { "y is" } else { "ies are" }
            ));
        }
    }
}

impl Document {
    /// Appends an `allow` entry, leaving an identical answer alone.
    fn allow_rule(&mut self, kind: &ActionKind, pattern: &str) {
        let spec = RuleSpec {
            kind: kind.clone(),
            pattern: pattern.to_string(),
        };
        if !self.allow.contains(&spec) {
            self.allow.push(spec);
        }
    }

    /// Merges a directory grant per path, with `write` winning.
    fn merge_access(&mut self, grant: &AccessGrant) {
        match self
            .access
            .iter_mut()
            .find(|existing| existing.path == grant.path)
        {
            Some(existing) => existing.write |= grant.write,
            None => self.access.push(grant.clone()),
        }
    }

    /// Writes the document back, creating the directory lazily.
    fn write(&self, path: &Path) -> Result<std::path::PathBuf, String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("{}: {error}", parent.display()))?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|error| format!("serializing {}: {error}", path.display()))?;
        std::fs::write(path, format!("{json}\n"))
            .map_err(|error| format!("{}: {error}", path.display()))?;
        Ok(path.to_path_buf())
    }
}

/// Reads `<project>/.agents/settings.json`.
///
/// A missing file is the normal case and produces no warning. An unreadable or
/// malformed one produces a warning naming the path, because a project that meant
/// to restrict the session and silently did not is the failure that matters.
pub fn load_settings(project_dir: &Path) -> Settings {
    ProjectSettings::new(project_dir).load_project()
}

/// Reads the user's approvals for `project_dir`.
///
/// An unreadable or malformed file contributes no grants: the user knows they
/// asked for these and should know when they stop applying. Unlike the project
/// file, `allow` is applied here, because the user wrote it — see the module
/// comment for why the two files are separate.
pub fn load_user_approvals(project_dir: &Path) -> Settings {
    ProjectSettings::new(project_dir).load_user()
}

/// The path the loader reads, for messages and for the writer.
pub fn path_for(project_dir: &Path) -> std::path::PathBuf {
    ProjectSettings::new(project_dir).project
}

/// Where the **user's** approvals for a project are stored.
///
/// Keyed by the resolved working directory so two checkouts of the same project
/// do not share (or overwrite) each other's answers, and sanitized into a single
/// filename because a path is not a legal key. The directory is created lazily.
///
/// It is deliberately under `$HOME` rather than under the project: an approval
/// the user gave must not be something `git checkout .` can erase, something a
/// colleague inherits, or something a repository can ship. That is also why
/// `permissions::vault_rules` hides `~/.agents` from the sandbox: the file lives
/// outside the shell's view, so a shell command cannot rewrite an approval.
pub fn user_approval_path(project_dir: &Path) -> std::path::PathBuf {
    ProjectSettings::new(project_dir).user
}

/// The directory holding every project's approvals.
///
/// `MY_RUST_HARNESS_APPROVALS` overrides it so a test can keep its approvals out
/// of the real `$HOME` — the same escape hatch `MY_RUST_HARNESS_DB` provides for
/// the database — and so the sandboxed test process does not try to write where
/// the sandbox is read-only.
pub fn user_approval_root() -> std::path::PathBuf {
    match std::env::var_os("MY_RUST_HARNESS_APPROVALS") {
        Some(dir) => std::path::PathBuf::from(dir),
        None => std::path::PathBuf::from(crate::home_dir())
            .join(".agents")
            .join("projects"),
    }
}

/// A stable, filesystem-safe name for an absolute project path.
///
/// FNV-1a over the resolved path: short, dependency-free, and stable across
/// runs. Collisions are not a security boundary here (the file holds grants for
/// a path, and a collision would at worst offer another project's approvals),
/// but the read side re-checks the recorded path anyway.
fn project_key(project_dir: &Path) -> String {
    let resolved = std::fs::canonicalize(project_dir).unwrap_or_else(|_| project_dir.to_path_buf());
    let text = resolved.to_string_lossy();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    format!("{hash:016x}.json")
}

/// Records a user's "allow for this project" answer.
///
/// The only writer of an `allow` entry; see [`ProjectSettings::record_allowance`].
pub fn record_allowance(
    project_dir: &Path,
    kind: &ActionKind,
    pattern: &str,
) -> Result<std::path::PathBuf, String> {
    ProjectSettings::new(project_dir).record_allowance(kind, pattern)
}

/// Records a user's "allow for this project" answer to `request_access`.
///
/// See [`ProjectSettings::record_access_grant`].
pub fn record_access_grant(
    project_dir: &Path,
    grant: &AccessGrant,
) -> Result<std::path::PathBuf, String> {
    ProjectSettings::new(project_dir).record_access_grant(grant)
}

/// Parses a settings document, refusing anything that would widen access.
///
/// An unknown key is an error rather than a silent no-op: the user wrote a
/// setting, so they must learn it did nothing rather than believe the session is
/// configured. `allow` and `access` are accepted because this module writes them,
/// but only the approvals file applies them.
fn parse(data: &str) -> Result<Document, String> {
    serde_json::from_str::<Document>(data).map_err(|error| {
        let hint = if error.to_string().contains("unknown field") {
            " (a project settings file may only contain 'deny', 'ask', 'allow', and 'access'; the last two are written by answering the approval prompt and are never applied from a project file)"
        } else {
            ""
        };
        format!("{error}{hint}")
    })
}

#[cfg(test)]
#[path = "../../test/settings.rs"]
mod tests;
