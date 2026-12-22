//! Manifest management for installed MCP servers: writing, removing, and
//! validating the per-file JSON under a `.agents/mcp/` directory. Takes the
//! target directory explicitly (never reads `$HOME`) so tests stay hermetic.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use permissions::{Decision, Rule};

use crate::config::{McpManifestFile, validate_server_name};

/// Write one manifest file: `<mcp_dir>/<name>.json`. Refuses to overwrite an
/// existing file unless `force` is set. Returns the path written.
///
/// Rules:
/// * `name` must satisfy `validate_server_name` (the same rule `load` applies
///   to file stems, so a written manifest can always be read back).
/// * `command` must be non-blank.
/// * Creates `mcp_dir` (and parents) if missing.
/// * Existing file without `force` -> error naming the path.
/// * Writes `serde_json::to_string_pretty` + a trailing newline.
/// * **The narrowings of an existing manifest survive a `force` overwrite.** This
///   function does not know what rules the user meant, so it must not write an
///   empty list over rules it cannot restore: `permissions` here used to be a
///   hardcoded `Vec::new()`, which meant every `/mcp add` erased the deny rules a
///   hand-written manifest had, and the narrowing half of the trust model was
///   unreachable for anything installed by the tool.
pub fn write_manifest(
    mcp_dir: &Path,
    name: &str,
    command: &str,
    args: &[String],
    env: &BTreeMap<String, String>,
    force: bool,
) -> Result<PathBuf, String> {
    validate_server_name(name)?;
    if command.trim().is_empty() {
        return Err(format!("manifest '{name}': command must not be blank"));
    }

    fs::create_dir_all(mcp_dir)
        .map_err(|error| format!("could not create {dir}: {error}", dir = mcp_dir.display()))?;

    let path = mcp_dir.join(format!("{name}.json"));
    if path.is_file() && !force {
        return Err(format!(
            "manifest '{name}' already exists at {path}; use --force to overwrite",
            path = path.display()
        ));
    }
    // Read the old narrowings before the overwrite, so a re-install cannot
    // silently widen a server the user had narrowed. An unreadable old file is
    // not a reason to fail the write the caller asked for — it simply has no
    // rules to preserve.
    let preserved = if path.is_file() {
        preserved_permissions(&path)
    } else {
        Vec::new()
    };

    let file = McpManifestFile {
        command: command.to_string(),
        args: args.to_vec(),
        env: env.clone(),
        permissions: preserved,
    };
    let body = serde_json::to_string_pretty(&file)
        .map_err(|error| format!("could not serialize manifest '{name}': {error}"))?;
    fs::write(&path, format!("{body}\n"))
        .map_err(|error| format!("could not write {path}: {error}", path = path.display()))?;

    Ok(path)
}

/// The narrowings already declared at `path`, or none when the file cannot be
/// read or parsed.
///
/// Only `Deny`/`Ask` are kept, matching [`crate::config::load`]: a write must
/// never be the thing that introduces a grant into a repository-controlled file.
fn preserved_permissions(path: &Path) -> Vec<Rule> {
    let Ok(data) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(file) = serde_json::from_str::<McpManifestFile>(data.trim()) else {
        return Vec::new();
    };
    file.permissions
        .into_iter()
        .filter(|rule| rule.decision != Decision::Allow)
        .collect()
}

/// Write one manifest file with an explicit narrowing rule set. Only `Deny` and
/// `Ask` rules are kept; an `Allow` in a manifest is dropped so this writer can
/// never introduce a grant into a repository-controlled file.
pub fn write_manifest_rules(
    mcp_dir: &Path,
    name: &str,
    command: &str,
    args: &[String],
    env: &BTreeMap<String, String>,
    permissions: &[Rule],
    force: bool,
) -> Result<PathBuf, String> {
    validate_server_name(name)?;
    if command.trim().is_empty() {
        return Err(format!("manifest '{name}': command must not be blank"));
    }
    fs::create_dir_all(mcp_dir)
        .map_err(|error| format!("could not create {dir}: {error}", dir = mcp_dir.display()))?;
    let path = mcp_dir.join(format!("{name}.json"));
    if path.is_file() && !force {
        return Err(format!(
            "manifest '{name}' already exists at {path}; use --force to overwrite",
            path = path.display()
        ));
    }
    let file = McpManifestFile {
        command: command.to_string(),
        args: args.to_vec(),
        env: env.clone(),
        permissions: permissions
            .iter()
            .filter(|rule| rule.decision != Decision::Allow)
            .cloned()
            .collect(),
    };
    let body = serde_json::to_string_pretty(&file)
        .map_err(|error| format!("could not serialize manifest '{name}': {error}"))?;
    fs::write(&path, format!("{body}\n"))
        .map_err(|error| format!("could not write {path}: {error}", path = path.display()))?;
    Ok(path)
}

/// Remove one manifest file: `<mcp_dir>/<name>.json`. Errors naming the path
/// when absent.
pub fn remove_manifest(mcp_dir: &Path, name: &str) -> Result<PathBuf, String> {
    let path = mcp_dir.join(format!("{name}.json"));
    if !path.is_file() {
        return Err(format!(
            "no manifest named '{name}' at {path}",
            path = path.display()
        ));
    }
    fs::remove_file(&path)
        .map_err(|error| format!("could not remove {path}: {error}", path = path.display()))?;
    Ok(path)
}

/// Validate a single env value against its declared format.
///
/// Rules:
/// * blank required value -> error (a default satisfies the requirement without
///   prompting, so an explicitly blank answer is refused).
/// * `filepath`: value must exist and be a regular file.
/// * `boolean`: accepts `true/false/1/0` (case-insensitive).
/// * `number`: must parse as an `f64`.
/// * `is_secret` and value starts with `{` or `[`: parse as JSON and report a
///   malformed-JSON secret precisely.
pub fn validate_env_value(name: &str, value: &str, format: &str) -> Result<(), String> {
    if value.trim().is_empty() {
        return Err(format!(
            "environment variable '{name}' is required and must not be blank"
        ));
    }

    match format {
        "filepath" => {
            let metadata = fs::metadata(value).map_err(|error| {
                format!("environment variable '{name}': file '{value}' does not exist ({error})")
            })?;
            if !metadata.is_file() {
                return Err(format!(
                    "environment variable '{name}': '{value}' is not a regular file"
                ));
            }
        }
        "boolean" => {
            let lower = value.trim().to_ascii_lowercase();
            if !matches!(lower.as_str(), "true" | "false" | "1" | "0") {
                return Err(format!(
                    "environment variable '{name}': expected a boolean (true/false/1/0), got '{value}'"
                ));
            }
        }
        "number" => {
            value.trim().parse::<f64>().map_err(|_| {
                format!("environment variable '{name}': expected a number, got '{value}'")
            })?;
        }
        _ => {}
    }

    // A secret offered as a JSON object/array is malformed: the manifest stores
    // plaintext strings, so report it precisely instead of writing garbage.
    if value.starts_with('{') || value.starts_with('[') {
        serde_json::from_str::<serde_json::Value>(value).map_err(|error| {
            format!(
                "environment variable '{name}': secret looks like JSON but is malformed ({error})"
            )
        })?;
    }

    Ok(())
}
