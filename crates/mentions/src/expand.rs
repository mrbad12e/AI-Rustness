//! Expand mentions into file, directory, agent, skill, and workflow attachments.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::token::{Mention, can_start_mention, parse_mentions, trim_punctuation};

/// Per-file cap; larger files are attached with a truncation marker.
const MAX_FILE_BYTES: usize = 256 * 1024;
/// Total attachment budget per user message.
const MAX_TOTAL_BYTES: usize = 1024 * 1024;

/// An agent `@<name>` may resolve to: only what an attachment needs, so this
/// crate stays independent of the agent store and of any transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentInfo {
    pub name: String,
    pub description: String,
    pub system_prompt: String,
}

impl AgentInfo {
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        system_prompt: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            system_prompt: system_prompt.into(),
        }
    }

    pub fn from_agent(agent: &agents::Agent) -> Self {
        Self {
            name: agent.name.clone(),
            description: agent.description.clone(),
            system_prompt: agent.system_prompt.clone(),
        }
    }
}

/// An installed skill `@skill:<name>` may resolve to. Carries the already-read
/// `SKILL.md`: this crate cannot depend on `commands`, where the skills directory
/// and its name validation live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillInfo {
    pub name: String,
    pub description: String,
    /// `SKILL.md` contents, front matter included.
    pub instructions: String,
    /// Absolute `SKILL.md` path, so the model can read the skill's sibling files.
    pub path: String,
}

impl SkillInfo {
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        instructions: impl Into<String>,
        path: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            instructions: instructions.into(),
            path: path.into(),
        }
    }

    /// The same skill with the text to work on replaced.
    pub fn with_instructions(mut self, instructions: impl Into<String>) -> Self {
        self.instructions = instructions.into();
        self
    }

    /// Kept close to `commands::SkillInvocation::prompt`: `@skill:` and `/skill:`
    /// must not teach the model two different things. Scoped explicitly because a
    /// skill is a procedure, not a permission grant.
    pub fn prompt(&self, task: &str) -> String {
        let mut out = format!(
            "The user invoked the skill `{}` with the task below. Follow the skill's \
             instructions while you do it: they describe how this kind of work is done here, so \
             they take precedence over your general habits for it. They do not grant any \
             capability — this session's permission rules and the project's AGENTS.md still \
             apply, and a tool they suggest may still be denied.\n\n\
             <skill name=\"{name}\" path=\"{path}\">\n",
            self.name,
            name = self.name,
            path = self.path,
        );
        out.push_str(&defuse_block_close(&self.instructions, BLOCK_CLOSERS));
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str("</skill>\n\nTask:\n");
        out.push_str(task.trim());
        let directory = Path::new(&self.path)
            .parent()
            .unwrap_or_else(|| Path::new(&self.path));
        out.push_str(&format!(
            "\n\nThe skill's directory is `{}`; read files beside it with `read_file` if the \
             instructions refer to them. If the task needs no work beyond answering, answer it \
             directly. If it means reading many files, you may delegate it with the `subagent` \
             tool, passing these instructions on in the child's task.",
            directory.display()
        ));
        out
    }
}

/// One tool of an MCP server, as the model should see it in an attachment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolInfo {
    /// The alias the model calls (`mcp__<server>__<tool>`), not the server's own
    /// name, so the quoted name is one the model can actually call.
    pub name: String,
    pub description: String,
    /// The tool's input schema, already rendered as JSON.
    pub schema: Option<String>,
}

impl ToolInfo {
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        schema: Option<String>,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            schema,
        }
    }
}

/// An MCP server the caller has already connected and listed: this crate reads no
/// `mcp.json` and spawns nothing, which is what lets the block be tested without a
/// child process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpInfo {
    pub name: String,
    /// One line about where the server came from and what it runs.
    pub detail: String,
    pub tools: Vec<ToolInfo>,
}

impl McpInfo {
    pub fn new(name: impl Into<String>, detail: impl Into<String>, tools: Vec<ToolInfo>) -> Self {
        Self {
            name: name.into(),
            detail: detail.into(),
            tools,
        }
    }
}

/// An installed workflow `@workflow:<name>` may resolve to. Names only: the caller
/// owns `WorkflowStore` and composes the prompt with `WorkflowInvocation::prompt`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowInfo {
    pub name: String,
    pub description: String,
}

impl WorkflowInfo {
    pub fn new(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
        }
    }
}

/// An image a mention pointed at, reported rather than read. The bytes are the
/// caller's to read, cap and store, exactly as `@skill:` hands over the skill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageRef {
    /// Resolved path, so the caller reads the same file the mention touched.
    pub path: PathBuf,
    /// The mention as typed, for the caption and warnings.
    pub display: String,
    /// `image/png`, `image/jpeg`, `image/gif`, `image/webp`.
    pub mime: String,
    /// Size on disk at expansion time, for the caller's cap and its report.
    pub bytes: u64,
}

/// The most image bytes one mention may carry, so base64 (a third larger) stays
/// under the usual 20 MB request ceiling. Never truncated: a half PNG is not a
/// smaller picture.
pub const MAX_IMAGE_BYTES: u64 = 8 * 1024 * 1024;

/// The result of expanding every mention in one user message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expanded {
    /// The message with attachment blocks appended after the original text.
    pub text: String,
    /// Problems worth telling the user about. The raw token is never dropped, so
    /// the model still sees what was typed.
    pub warnings: Vec<String>,
    /// Skill invocation errors that must stop the turn before a model request.
    pub skill_errors: Vec<String>,
    /// MCP servers this message named, in the order they were mentioned. Reported
    /// rather than acted on: only the caller can turn a name into a session grant.
    pub mcp_servers: Vec<String>,
    /// Skills this message invoked, in the order they were mentioned.
    ///
    /// A skill mention is an invocation, not an attachment: the token is removed
    /// from `text`, so what remains is the task, and the caller runs the turn under
    /// `SkillInfo::prompt`.
    pub skills: Vec<SkillInfo>,
    /// Workflows this message invoked, in the order they were mentioned. Names
    /// only: the caller loads the recipe from `commands::WorkflowStore`. The token
    /// is removed from `text` exactly like `@skill:`.
    pub workflows: Vec<String>,
    /// Images this message attached, in the order they were mentioned. The caller
    /// reads the bytes; `text` already carries an `[image attached: …]` line so a
    /// model without vision still knows one was offered.
    pub images: Vec<ImageRef>,
}

/// Expands mentions relative to the current working directory, without agents.
pub fn expand_mentions(text: &str) -> Expanded {
    let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    expand_mentions_with(text, &base, &[])
}

/// Expands mentions relative to `base`, resolving `@<name>` against `agents`
/// before falling back to the filesystem.
pub fn expand_mentions_in(text: &str, base: &Path) -> Expanded {
    expand_mentions_with(text, base, &[])
}

/// Expands mentions relative to `base` with an agent list. An agent wins over a
/// path so a bare `@reviewer` reaches the persona; agent names cannot contain `/`
/// or `.`, so a real path never looks like one, and the file stays reachable as
/// `@./reviewer` (with a warning).
pub fn expand_mentions_with(text: &str, base: &Path, agents: &[AgentInfo]) -> Expanded {
    expand_mentions_full(text, base, agents, &[])
}

/// Expands mentions with both an agent list and the configured MCP servers.
///
/// `@mcp:<name>` is not connected here: this function can only attach what it is
/// given, so an unknown server warns. The caller connects it and adds its tools to
/// the session.
pub fn expand_mentions_full(
    text: &str,
    base: &Path,
    agents: &[AgentInfo],
    servers: &[McpInfo],
) -> Expanded {
    expand_mentions_all(text, base, agents, servers, &[], &[])
}

/// Expands mentions with agents, MCP servers, installed skills and workflows.
///
/// Order inside the loop matters: the `mcp:`, `skill:` and `workflow:` namespaces
/// are handled before anything touches the filesystem, so they can never be
/// mistaken for files and never depend on what the cwd contains.
pub fn expand_mentions_all(
    text: &str,
    base: &Path,
    agents: &[AgentInfo],
    servers: &[McpInfo],
    skills: &[SkillInfo],
    workflows: &[WorkflowInfo],
) -> Expanded {
    let mut expanded = text.to_string();
    let mut warnings = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut remaining = MAX_TOTAL_BYTES;
    let mut mcp_servers: Vec<String> = Vec::new();
    let mut invoked: Vec<SkillInfo> = Vec::new();
    let mut skill_errors = Vec::new();
    let skill_names: Vec<String> = skills.iter().map(|skill| skill.name.clone()).collect();
    let mut invoked_workflows: Vec<String> = Vec::new();
    let mut images: Vec<ImageRef> = Vec::new();

    for mention in parse_mentions(text) {
        // A namespace, never a path: handled before the filesystem so `@mcp:x`
        // cannot resolve to a file named `mcp:x`.
        if let Some(name) = mcp_target(&mention.target) {
            if seen.insert(format!("mcp:{name}")) {
                match servers.iter().find(|server| server.name == name) {
                    Some(server) => {
                        if let Some(block) = attach_mcp(server, &mut remaining, &mut warnings) {
                            expanded.push_str("\n\n");
                            expanded.push_str(&block);
                        }
                        mcp_servers.push(server.name.clone());
                    }
                    None => warnings.push(format!(
                        "no MCP server named '{name}' (from {}); see ~/.agents/mcp/ or .agents/mcp/",
                        mention.raw
                    )),
                }
            }
            continue;
        }

        // A skill is not attached: it is the instruction set for the turn. Its token
        // is removed so what remains reads as the task.
        if let Some(name) = skill_target(&mention.target) {
            if seen.insert(format!("skill:{name}")) {
                let matches = match_skill_names(&skill_names, name);
                if matches.len() == 1 {
                    let skill = skills
                        .iter()
                        .find(|skill| skill.name == matches[0])
                        .unwrap();
                    if !invoked.iter().any(|known| known.name == skill.name) {
                        invoked.push(skill.clone());
                    }
                    expanded = expanded.replacen(&mention.raw, "", 1);
                } else {
                    let error = if matches.is_empty() {
                        format!(
                            "no skill named '{name}'; see {}/<name>/SKILL.md or run /skill list",
                            skill_directory_hint()
                        )
                    } else {
                        format!(
                            "'{name}' matches {} skills: {}. Use the full name.",
                            matches.len(),
                            matches.join(", ")
                        )
                    };
                    warnings.push(error.clone());
                    skill_errors.push(error);
                }
            }
            continue;
        }

        // The recipe block is composed by the caller, which already defuses
        // `</workflow>`; here the token goes and the name is reported.
        if let Some(name) = workflow_target(&mention.target) {
            if seen.insert(format!("workflow:{name}")) {
                match workflows.iter().find(|workflow| workflow.name == name) {
                    Some(_) => {
                        invoked_workflows.push(name.to_string());
                        expanded = expanded.replacen(&mention.raw, "", 1);
                    }
                    None => warnings.push(format!(
                        "no workflow named '{name}' (from {}); see {}/<name>.toml or run /workflow list",
                        mention.raw,
                        workflow_directory_hint()
                    )),
                }
            }
            continue;
        }

        if let Some(block) = resolve_mention(
            &mention,
            base,
            agents,
            &mut seen,
            &mut remaining,
            &mut images,
            &mut warnings,
        ) {
            expanded.push_str("\n\n");
            expanded.push_str(&block);
        }
    }

    if invoked.len() > 1 {
        skill_errors
            .push("Only one skill may run per turn; invoke skills in separate turns.".to_string());
    }
    Expanded {
        text: expanded,
        warnings,
        skill_errors,
        mcp_servers,
        skills: invoked,
        workflows: invoked_workflows,
        images,
    }
}

/// The server name in an `mcp:<name>` target, or `None` when the target is
/// something else. A `/` would make it a path, so it is rejected explicitly.
fn mcp_target(target: &str) -> Option<&str> {
    let name = target.strip_prefix("mcp:")?.trim_end_matches(':');
    if name.is_empty() || name.contains('/') {
        return None;
    }
    Some(name)
}

/// Resolves skill names by exact match, unique case-insensitive prefix, then substring.
pub fn match_skill_names(names: &[String], skill: &str) -> Vec<String> {
    let needle = skill.to_ascii_lowercase();
    if names.iter().any(|name| name == skill) {
        return vec![skill.to_string()];
    }
    let prefix: Vec<String> = names
        .iter()
        .filter(|name| name.to_ascii_lowercase().starts_with(&needle))
        .cloned()
        .collect();
    if !prefix.is_empty() {
        return prefix;
    }
    names
        .iter()
        .filter(|name| name.to_ascii_lowercase().contains(&needle))
        .cloned()
        .collect()
}

/// The skill name in a `skill:<name>` target, under the same rules as
/// [`mcp_target`].
fn skill_target(target: &str) -> Option<&str> {
    let name = target.strip_prefix("skill:")?.trim_end_matches(':');
    if name.is_empty() || name.contains('/') {
        return None;
    }
    Some(name)
}

/// The workflow name in a `workflow:<name>` target, under the same rules as
/// [`skill_target`].
fn workflow_target(target: &str) -> Option<&str> {
    let name = target.strip_prefix("workflow:")?.trim_end_matches(':');
    if name.is_empty() || name.contains('/') {
        return None;
    }
    Some(name)
}

/// Where skills live, for the warning text. `commands::skill_dir` owns the real
/// path, so `HOME` overrides do not make this hint wrong.
fn skill_directory_hint() -> &'static str {
    "~/.agents/skills"
}

/// Where workflows live, for the warning text; see [`skill_directory_hint`].
fn workflow_directory_hint() -> &'static str {
    "~/.agents/workflows"
}

/// Renders `<mcp name="…">` for an activated server: which tools the model now
/// has, and where they came from. Tool descriptions are the server's own,
/// untrusted text, so they are defused like every other attachment body.
fn attach_mcp(
    server: &McpInfo,
    remaining: &mut usize,
    warnings: &mut Vec<String>,
) -> Option<String> {
    if *remaining == 0 {
        warnings.push(format!(
            "attachment budget exhausted; skipped MCP server '{}'",
            server.name
        ));
        return None;
    }

    let mut body = String::new();
    if !server.detail.is_empty() {
        body.push_str(&server.detail);
        body.push('\n');
    }
    for tool in &server.tools {
        body.push_str(&format!("- {} — {}", tool.name, tool.description));
        if let Some(schema) = &tool.schema {
            body.push_str(&format!("\n  input: {schema}"));
        }
        body.push('\n');
    }
    if server.tools.is_empty() {
        body.push_str("(this server listed no tools)\n");
    }

    let limit = MAX_FILE_BYTES.min(*remaining);
    let truncated = body.len() > limit;
    *remaining -= body.len().min(limit);

    let mut block = format!("<mcp name=\"{}\">\n", escape_attribute(&server.name));
    block.push_str(&defuse_block_close(
        &body[..body.len().min(limit)],
        BLOCK_CLOSERS,
    ));
    if truncated {
        block.push_str(&format!("[truncated after {} bytes]\n", limit));
    }
    block.push_str("</mcp>");
    Some(block)
}

/// Resolves one mention to an attachment block.
fn resolve_mention(
    mention: &Mention,
    base: &Path,
    agents: &[AgentInfo],
    seen: &mut HashSet<String>,
    remaining: &mut usize,
    images: &mut Vec<ImageRef>,
    warnings: &mut Vec<String>,
) -> Option<String> {
    let path = resolve_path(&mention.target, base);

    if let Some(agent) = match_agent(&mention.target, agents) {
        if path.is_some() {
            warnings.push(format!(
                "attached agent '{}' for {}; a file with that name also exists (use @./{} for the file)",
                agent.name, mention.raw, mention.target
            ));
        }
        let identity = format!("agent:{}", agent.name);
        if !seen.insert(identity) {
            return None;
        }
        return attach_agent(agent, remaining, warnings);
    }

    let Some(path) = path else {
        warnings.push(format!(
            "no file, directory, or agent at '{}' (from {})",
            mention.target, mention.raw
        ));
        return None;
    };

    let identity = format!(
        "path:{}",
        fs::canonicalize(&path)
            .unwrap_or_else(|_| path.clone())
            .display()
    );
    if !seen.insert(identity) {
        return None;
    }

    if path.is_dir() {
        return attach_directory(&path, &mention.target, warnings);
    }

    // An image is the one attachment that is not text: inlining it would attach
    // mojibake, so it is reported for the caller to turn into a message part.
    if let Some(mime) = image_mime(&path) {
        let bytes = fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
        if bytes > MAX_IMAGE_BYTES {
            warnings.push(format!(
                "'{}' is {} kB, over the {} MB image limit; skipped",
                mention.target,
                bytes / 1024,
                MAX_IMAGE_BYTES / (1024 * 1024)
            ));
            return None;
        }
        images.push(ImageRef {
            path: path.clone(),
            display: mention.target.clone(),
            mime: mime.to_string(),
            bytes,
        });
        return Some(format!("[image attached: {}]", mention.target));
    }

    attach_file(&path, &mention.target, remaining, warnings)
}

/// The image mime type for a path, judged by its first bytes, not its extension: a
/// `.png` holding prose is a text file, and a mislabelled part is rejected by the
/// provider with an error that names neither the file nor the reason.
fn image_mime(path: &Path) -> Option<&'static str> {
    use std::io::Read;
    let mut prefix = [0u8; 12];
    let mut file = fs::File::open(path).ok()?;
    let read = file.read(&mut prefix).ok()?;
    let prefix = &prefix[..read];
    if prefix.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        return Some("image/png");
    }
    if prefix.starts_with(&[0xff, 0xd8, 0xff]) {
        return Some("image/jpeg");
    }
    if prefix.starts_with(b"GIF87a") || prefix.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if prefix.starts_with(b"RIFF") && prefix.len() >= 12 && &prefix[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    None
}

/// Finds an agent by exact name, then by a case-insensitive match.
fn match_agent<'a>(target: &str, agents: &'a [AgentInfo]) -> Option<&'a AgentInfo> {
    let target = trim_punctuation(target);
    if target.is_empty() {
        return None;
    }
    agents
        .iter()
        .find(|agent| agent.name == target)
        .or_else(|| {
            agents
                .iter()
                .find(|agent| agent.name.eq_ignore_ascii_case(target))
        })
}

fn resolve_path(target: &str, base: &Path) -> Option<PathBuf> {
    let mut candidate = if let Some(rest) = target.strip_prefix("~/") {
        std::env::var("HOME")
            .map(|home| PathBuf::from(home).join(rest))
            .unwrap_or_else(|_| PathBuf::from(target))
    } else {
        PathBuf::from(target)
    };
    if !candidate.is_absolute() {
        candidate = base.join(candidate);
    }
    candidate.exists().then_some(candidate)
}

fn attach_agent(
    agent: &AgentInfo,
    remaining: &mut usize,
    warnings: &mut Vec<String>,
) -> Option<String> {
    if *remaining == 0 {
        warnings.push(format!(
            "attachment budget exhausted; skipped agent '{}'",
            agent.name
        ));
        return None;
    }
    let prompt = agent.system_prompt.trim();
    if prompt.is_empty() {
        warnings.push(format!(
            "agent '{}' has an empty system prompt; skipped",
            agent.name
        ));
        return None;
    }

    let limit = MAX_FILE_BYTES.min(*remaining);
    let truncated = prompt.len() > limit;
    let mut block = format!(
        "<agent name=\"{}\" description=\"{}\" run=\"subagent\">\n",
        agent.name,
        escape_attribute(&agent.description)
    );
    // The persona is the *sub-agent's* instructions: naming an agent in a prompt
    // delegates the turn to it. Having the current model play the persona made
    // `@explorer` a no-op label on the same model and context window.
    block.push_str(&format!(
        "Delegate this request to a sub-agent instead of doing it yourself: call the \
         subagent tool with agent=\"{name}\" and a self-contained task written for it. The \
         sub-agent runs the instructions below as its own system prompt, does the work in its \
         own session, and reports back.\n\
         If this session has no subagent tool (a sub-agent cannot delegate again), adopt the \
         instructions below for this turn instead.\n\n\
         <instructions>\n",
        name = agent.name
    ));
    // The wrapper's own tags stay live: a `</agent>` in the prompt cannot end the
    // block early.
    block.push_str(&defuse_block_close(
        &prompt[..prompt.len().min(limit)],
        BLOCK_CLOSERS,
    ));
    block.push('\n');
    if truncated {
        block.push_str(&format!("[truncated after {} bytes]\n", limit));
    }
    block.push_str("</instructions>\n</agent>");
    *remaining -= prompt.len().min(limit);
    Some(block)
}

fn attach_file(
    path: &Path,
    display: &str,
    remaining: &mut usize,
    warnings: &mut Vec<String>,
) -> Option<String> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) => {
            warnings.push(format!("could not read '{}': {}", display, error));
            return None;
        }
    };
    if bytes.contains(&0) {
        warnings.push(format!("'{}' looks like a binary file; skipped", display));
        return None;
    }
    if *remaining == 0 {
        warnings.push(format!(
            "attachment budget exhausted; skipped '{}'",
            display
        ));
        return None;
    }

    let limit = MAX_FILE_BYTES.min(*remaining);
    let truncated = bytes.len() > limit;
    let slice = &bytes[..bytes.len().min(limit)];
    *remaining -= slice.len();

    let mut block = format!("<file path=\"{}\">\n", escape_attribute(display));
    // A file whose text contains `</file>` would otherwise end its own block, and
    // the rest of the file would read as prose from the harness.
    block.push_str(&defuse_block_close(
        &String::from_utf8_lossy(slice),
        BLOCK_CLOSERS,
    ));
    if !block.ends_with('\n') {
        block.push('\n');
    }
    if truncated {
        block.push_str(&format!("[truncated after {} bytes]\n", slice.len()));
    }
    block.push_str("</file>");
    Some(block)
}

fn attach_directory(path: &Path, display: &str, warnings: &mut Vec<String>) -> Option<String> {
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) => {
            warnings.push(format!("could not list '{}': {}", display, error));
            return None;
        }
    };

    let mut names: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
            if is_dir { format!("{}/", name) } else { name }
        })
        .collect();
    names.sort();

    let mut block = format!("<directory path=\"{}\">\n", escape_attribute(display));
    if !names.is_empty() {
        // A file name may itself contain `</directory>`; a listing is untrusted text.
        block.push_str(&defuse_block_close(&names.join("\n"), BLOCK_CLOSERS));
        block.push('\n');
    }
    block.push_str("</directory>");
    Some(block)
}

/// Keeps a path or description from closing the tag attribute early.
fn escape_attribute(value: &str) -> String {
    value.replace('&', "&amp;").replace('"', "&quot;")
}

/// Keeps attached content from closing the block that carries it: an agent prompt
/// containing `</agent>` would otherwise end the delegation wrapper early, and the
/// rest would read as a fresh instruction from the harness.
fn defuse_block_close(text: &str, closing_tags: &[&str]) -> String {
    let mut out = text.to_string();
    for tag in closing_tags {
        out = out.replace(&format!("</{tag}>"), &format!("&lt;/{tag}>"));
    }
    out
}

/// Every `</…>` that could end a block early, in one place so a new block kind
/// cannot forget one.
const BLOCK_CLOSERS: &[&str] = &["agent", "instructions", "file", "directory", "mcp", "skill"];

/// Whether `text` may start a mention at `index`, so callers highlight exactly what
/// the tokenizer would expand.
pub fn is_mention_start(text: &str, index: usize) -> bool {
    can_start_mention(text[..index].chars().next_back())
}
