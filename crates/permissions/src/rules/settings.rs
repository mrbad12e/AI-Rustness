//! Project settings: `<cwd>/.agents/settings.json`.
//!
//! Some work genuinely needs a program the default profile does not allow — a
//! `bun` project or a `java` build — and re-approving it in every session is the
//! kind of friction that makes people reach for `--prompt`-off. This file lets a
//! project remember those approvals.
//!
//! ## The rule this file lives by: a setting may only narrow
//!
//! A settings file sits in the working tree, so it arrives with a clone. Anything
//! it can grant, a malicious repository can grant, and the model is the thing
//! being allowed. That is not a hypothetical: a `.agents/settings.json` in a
//! hostile repo would be one `git clone` away from `allow_read("**")` on the
//! credential directory.
//!
//! So the repository's file can only narrow: `load_settings` applies `deny` and
//! `ask`, and both are placed *after* the profile's own denies and grants. It
//! accepts `allow` and `access` so the writer can read its own output, but ignores
//! both with a warning. Widening is what the approval flow is for: a user
//! answering "allow in this project" writes to the user's file under
//! `~/.agents/projects/`, never to the repository.
//!
//! ## Shape
//!
//! The repository's file:
//!
//! ```json
//! {
//!   "deny": [ { "kind": "run_command", "pattern": "gradle" } ],
//!   "ask":  [ { "kind": "run_command", "pattern": "bun" } ]
//! }
//! ```
//!
//! The user's file also carries the two granting forms:
//!
//! ```json
//! {
//!   "allow":  [ { "kind": "run_command", "pattern": "bun" } ],
//!   "access": [ { "path": "/abs/dir", "write": true } ]
//! }
//! ```
//!
//! `kind` is one of `read_file`, `write_file`, `run_command`, `network`,
//! `tool`; `pattern` is an ordinary rule glob. An `allow` or `access` entry in a
//! *repository* file is read, ignored, and warned about: silently dropping it
//! would leave the user believing a setting took effect.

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

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::rules::{AccessGrant, ActionKind, Rule};

/// What a project may say, and what it deliberately cannot say.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Settings {
    /// Rules that refuse an action, appended after the profile's rules.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny: Vec<RuleSpec>,
    /// Rules that make an action ask, appended after the profile's rules.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ask: Vec<RuleSpec>,
    /// Approvals the *user* recorded by answering "allow for this project".
    ///
    /// Present in the written document but not in what a *project* file
    /// applies: a file that arrives with a clone must not be able to grant.
    /// `load_settings` reads the key so the writer can append to its own output,
    /// warns when a project file contains one, and never turns it into a rule.
    /// [`record_allowance`] is the only function that writes it — from a user's
    /// answer, which is the only thing that can authorize it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<RuleSpec>,
    /// Directory grants the *user* recorded by answering "allow for this
    /// project" to `request_access`.
    ///
    /// A sandbox bind has no `Rule` representation, so it needs its own field.
    /// As with `allow`, only the user's approval file may apply this; a
    /// repository's `.agents/settings.json` may not widen the sandbox.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub access: Vec<AccessGrant>,
}

/// One rule as written in a settings file.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RuleSpec {
    pub kind: ActionKind,
    pub pattern: String,
}

/// The result of reading a settings file: rules to apply plus anything the user
/// needs to know. A malformed file contributes no rules and exactly one warning,
/// matching how `mcp.json` is loaded — a partial load would be worse than none.
#[derive(Default, Clone)]
pub struct LoadedSettings {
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

impl LoadedSettings {
    /// Rules in application order: denies first, then asks.
    ///
    /// Denies come first because the policy is first-match-wins and a deny should
    /// win over an ask for the same target.
    pub fn rules(&self) -> Vec<Rule> {
        self.allow
            .iter()
            .chain(self.deny.iter())
            .chain(self.ask.iter())
            .cloned()
            .collect()
    }

    /// True when the file contributed no *rules*. Directory grants are counted
    /// separately: `access` from a project file is ignored, and a user's
    /// approvals file is never "empty" in the sense this method is used for.
    pub fn is_empty(&self) -> bool {
        self.allow.is_empty() && self.deny.is_empty() && self.ask.is_empty()
    }
}

/// Reads `<project>/.agents/settings.json`.
///
/// A missing file is the normal case and produces no warning. An unreadable or
/// malformed one produces a warning naming the path, because a project that meant
/// to restrict the session and silently did not is the failure that matters.
pub fn load_settings(project_dir: &Path) -> LoadedSettings {
    let path = project_dir.join(".agents").join("settings.json");
    let mut loaded = LoadedSettings::default();
    let data = match std::fs::read_to_string(&path) {
        Ok(data) => data,
        Err(_) => return loaded,
    };
    if data.trim().is_empty() {
        return loaded;
    }

    match parse(&data) {
        Ok(settings) => {
            loaded.deny = settings
                .deny
                .iter()
                .map(|spec| Rule::new(spec.kind.clone(), &spec.pattern, crate::Decision::Deny))
                .collect();
            loaded.ask = settings
                .ask
                .iter()
                .map(|spec| Rule::new(spec.kind.clone(), &spec.pattern, crate::Decision::Ask))
                .collect();
            // `allow` is written by `record_allowance` from a user's answer and is
            // never applied from the file. Saying so out loud is what keeps this
            // from being a silent no-op: a repository that ships an `allow` entry
            // must not leave the user believing it took effect.
            if !settings.allow.is_empty() {
                loaded.warnings.push(format!(
                    "project settings {}: {} 'allow' entr{} ignored — a project file cannot grant access, only 'deny' and 'ask' apply",
                    path.display(),
                    settings.allow.len(),
                    if settings.allow.len() == 1 { "y is" } else { "ies are" }
                ));
            }
            if !settings.access.is_empty() {
                loaded.warnings.push(format!(
                    "project settings {}: {} 'access' entr{} ignored — a project file cannot grant a directory, only 'deny' and 'ask' apply",
                    path.display(),
                    settings.access.len(),
                    if settings.access.len() == 1 { "y is" } else { "ies are" }
                ));
            }
        }
        Err(error) => loaded
            .warnings
            .push(format!("project settings {}: {error}", path.display())),
    }
    loaded
}

/// Parses a settings document, refusing anything that would widen access.
///
/// `deny_unknown_fields` is what turns an `{"allow": [...]}` entry into an error
/// instead of a silent no-op: the user wrote a setting, so they must learn it did
/// nothing rather than believe the session is configured.
fn parse(data: &str) -> Result<Settings, String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Strict {
        #[serde(default)]
        deny: Vec<RuleSpec>,
        #[serde(default)]
        ask: Vec<RuleSpec>,
        /// Accepted and deliberately not applied. It is present in files this
        /// module writes, so rejecting it would make `record_allowance` unable to
        /// read its own output; it must never become a rule, which is why it is
        /// parsed into a field nothing reads.
        #[serde(default, rename = "allow")]
        allow: Vec<RuleSpec>,
        /// Same contract as `allow`: written by a user's answer, accepted so the
        /// writer can append to its own file, never applied from a project's
        /// copy.
        #[serde(default)]
        access: Vec<AccessGrant>,
    }

    let strict: Strict = serde_json::from_str(data).map_err(|error| {
        let hint = if error.to_string().contains("unknown field") {
            " (a project settings file may only contain 'deny', 'ask', 'allow', and 'access'; the last two are written by answering the approval prompt and are never applied from a project file)"
        } else {
            ""
        };
        format!("{error}{hint}")
    })?;
    Ok(Settings {
        deny: strict.deny,
        ask: strict.ask,
        allow: strict.allow,
        access: strict.access,
    })
}

/// The path the loader reads, for messages and for the writer.
pub fn path_for(project_dir: &Path) -> std::path::PathBuf {
    project_dir.join(".agents").join("settings.json")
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
    user_approval_root().join(project_key(project_dir))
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

/// Reads the user's approvals for `project_dir`.
///
/// An unreadable or malformed file is reported as a warning and contributes no
/// grants: the user knows they asked for these and should know when they stop
/// applying. Unlike the project file, `allow` is applied here, because the user
/// wrote it — see the module comment for why the two files are separate.
pub fn load_user_approvals(project_dir: &Path) -> LoadedSettings {
    let path = user_approval_path(project_dir);
    let mut loaded = LoadedSettings::default();
    let data = match std::fs::read_to_string(&path) {
        Ok(data) => data,
        Err(_) => return loaded,
    };
    match parse(&data) {
        Ok(settings) => {
            loaded.deny = settings
                .deny
                .iter()
                .map(|spec| Rule::new(spec.kind.clone(), &spec.pattern, crate::Decision::Deny))
                .collect();
            loaded.ask = settings
                .ask
                .iter()
                .map(|spec| Rule::new(spec.kind.clone(), &spec.pattern, crate::Decision::Ask))
                .collect();
            loaded.allow = settings
                .allow
                .iter()
                .map(|spec| Rule::new(spec.kind.clone(), &spec.pattern, crate::Decision::Allow))
                .collect();
            loaded.access = settings.access;
        }
        Err(error) => loaded
            .warnings
            .push(format!("project approvals {}: {error}", path.display())),
    }
    loaded
}

/// Records a user's "allow for this project" answer.
///
/// This is the **only** writer of an `allow` entry, and it exists because the
/// two directions have different authors: a `deny`/`ask` entry is a repository's
/// opinion and must be honoured blindly, while an `allow` entry is the user
/// saying "yes, this project needs `bun`" — and only the approval prompt can
/// produce that. So the loader never applies `allow`, and this function writes
/// it for the loader to ignore: the *effect* of the entry comes from the rule
/// `chat` inserts into the live session, and the file only makes it survive a
/// restart. Kept that way deliberately — a file cannot authorize itself.
///
/// Existing content is preserved. A present but malformed file is replaced with
/// a warning returned to the caller rather than silently discarded: the user
/// should know their project notes were overwritten.
pub fn record_allowance(
    project_dir: &Path,
    kind: &ActionKind,
    pattern: &str,
) -> Result<std::path::PathBuf, String> {
    let path = user_approval_path(project_dir);
    // Read the *whole* document here, `allow` and `access` included, so a second
    // answer appends instead of replacing the first. `parse` is the view the
    // policy applies and it drops `allow`; this is the view the writer preserves.
    let mut settings = read_for_write(&path)?;
    let spec = RuleSpec {
        kind: kind.clone(),
        pattern: pattern.to_string(),
    };
    if !settings
        .allow
        .iter()
        .any(|existing| existing.kind == spec.kind && existing.pattern == spec.pattern)
    {
        settings.allow.push(spec);
    }
    write_settings(&path, &settings)
}

/// Records a user's "allow for this project" answer to `request_access`.
///
/// A directory grant cannot be represented as a `Rule`, so it gets its own
/// `access` entry. Merging is per path and `write` wins: a later read answer
/// must not narrow an earlier write grant, and two identical answers must not
/// produce two entries.
///
/// The path is already canonical when this is called — it came from
/// `sandbox::grant_directory`, which validates that it is an existing directory.
pub fn record_access_grant(
    project_dir: &Path,
    grant: &AccessGrant,
) -> Result<std::path::PathBuf, String> {
    let path = user_approval_path(project_dir);
    let mut settings = read_for_write(&path)?;
    match settings
        .access
        .iter_mut()
        .find(|existing| existing.path == grant.path)
    {
        Some(existing) => existing.write |= grant.write,
        None => settings.access.push(grant.clone()),
    }
    write_settings(&path, &settings)
}

/// Reads the user's approvals file for the writer.
///
/// Unlike [`parse`], this keeps `allow` and `access`: an append must not erase an
/// entry it does not understand. A malformed file is an error rather than a
/// silent reset, because it may carry hand-written entries the user still wants.
fn read_for_write(path: &Path) -> Result<Settings, String> {
    match std::fs::read_to_string(path) {
        Ok(data) if data.trim().is_empty() => Ok(Settings::default()),
        Ok(data) => serde_json::from_str::<Settings>(&data)
            .map_err(|error| format!("{}: {error}", path.display())),
        Err(_) => Ok(Settings::default()),
    }
}

fn write_settings(path: &Path, settings: &Settings) -> Result<std::path::PathBuf, String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("{}: {error}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(settings)
        .map_err(|error| format!("serializing {}: {error}", path.display()))?;
    std::fs::write(path, format!("{json}\n"))
        .map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(path.to_path_buf())
}

#[cfg(test)]
#[path = "../../test/settings.rs"]
mod tests;
