//! Turning mentions into the attachment blocks the model sees.
//!
//! `@file` appends `<file path="…">…</file>`, `@dir` appends a sorted
//! `<directory path="…">` listing, and `@agent` appends the agent's definition as
//! `<agent name="…">…</agent>` so the model can adopt that persona for the turn.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::token::{Mention, can_start_mention, parse_mentions, trim_punctuation};

/// Per-file cap; larger files are attached with a truncation marker.
const MAX_FILE_BYTES: usize = 256 * 1024;
/// Total attachment budget per user message.
const MAX_TOTAL_BYTES: usize = 1024 * 1024;

/// An agent the tokenizer may resolve `@<name>` to. Carries only what an
/// attachment needs, so this crate stays independent of the agent store's file
/// layout and of any transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentInfo {
    pub name: String,
    pub description: String,
    pub system_prompt: String,
}

impl AgentInfo {
    pub fn new(name: impl Into<String>, description: impl Into<String>, system_prompt: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            system_prompt: system_prompt.into(),
        }
    }

    /// Copies the fields a mention needs out of an agent definition.
    pub fn from_agent(agent: &agents::Agent) -> Self {
        Self {
            name: agent.name.clone(),
            description: agent.description.clone(),
            system_prompt: agent.system_prompt.clone(),
        }
    }
}

/// An installed skill the tokenizer may resolve `@skill:<name>` to.
///
/// Like [`McpInfo`], this carries the already-read `SKILL.md` rather than a path:
/// `mentions` deliberately does not depend on `commands` (where the skills
/// directory and its name validation live), so the caller loads the skill and
/// hands it over. Keeping the read out of here is also what lets the block be
/// tested without touching a home directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillInfo {
    pub name: String,
    pub description: String,
    /// The `SKILL.md` contents, front matter included.
    pub instructions: String,
    /// The absolute `SKILL.md` path, so the model can read sibling files a skill
    /// ships with (scripts, references) and the user can see what was loaded.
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

    /// The user message the model receives when this skill is mentioned.
    ///
    /// Kept deliberately close to `commands::SkillInvocation::prompt`, because the
    /// two surfaces (`@skill:<name>` and `/skill:<name>`) must not teach the model
    /// two different things about what a skill is. Ordered instructions-then-task
    /// because the task is the last thing read, and scoped explicitly: a skill is
    /// a *procedure*, not a permission grant, so it cannot override the session's
    /// rules or the project's `AGENTS.md`.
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
        out
    }
}

/// One tool of an MCP server, as the model should see it in an attachment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolInfo {
    /// The alias the model calls (`mcp__<server>__<tool>`), not the server's own
    /// name: the alias is what appears in the tool list, so quoting anything else
    /// would name a tool the model cannot call.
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

/// An MCP server the caller has already connected and listed.
///
/// The crate deliberately does not read `mcp.json` or spawn anything: connecting
/// is the caller's job (it owns the async runtime and the config directory), and
/// keeping it out of here is what lets these blocks be tested without a child
/// process.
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

/// An installed workflow recipe the tokenizer may resolve `@workflow:<name>` to.
///
/// Like [`McpInfo`]-minus-tools, this carries only the name and description:
/// `mentions` deliberately does not depend on `commands` (where `WorkflowStore`
/// and the `~/.agents/workflows` TOML live), so the caller hands the names over
/// and composes the recipe prompt. `WorkflowInvocation::prompt()` in `commands`
/// is the single place the wording lives, and the task is context-only, never
/// interpolated into a command.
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

/// An image a mention pointed at, reported rather than read.
///
/// This crate must not carry binary content: the bytes are the caller's to read,
/// cap and store, exactly as `@skill:` hands over the skill instead of running it.
/// The placeholder text already says the image was attached, so a caller that
/// refuses it (too large, provider without vision) has to say so rather than
/// silently leaving the claim in the transcript.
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

/// The most image bytes one mention may carry.
///
/// Chosen so base64 (which inflates by a third) stays under the provider's usual
/// 20 MB request ceiling with room for the conversation. An image over this is
/// refused with its size, never truncated: a half PNG is not a smaller picture.
pub const MAX_IMAGE_BYTES: u64 = 8 * 1024 * 1024;

/// The result of expanding every mention in one user message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expanded {
    /// The message with attachment blocks appended after the original text.
    pub text: String,
    /// Problems worth telling the user about. The raw token is never dropped, so
    /// the model still sees what was typed.
    pub warnings: Vec<String>,
    /// MCP servers this message named, in the order they were mentioned.
    ///
    /// Reported rather than acted on: this crate cannot touch a session, so the
    /// caller is what turns a name into a permission grant. That keeps the crate
    /// dependent on `agents` alone and makes the grant happen in one place, next
    /// to the session row it writes.
    pub mcp_servers: Vec<String>,
    /// Skills this message invoked, in the order they were mentioned. Empty in the
    /// common case of a message that names none.
    ///
    /// A skill mention is an *invocation*, not an attachment: the caller runs the
    /// turn under the skill (see `SkillInfo::prompt`) instead of sending the text
    /// as an ordinary prompt. Reported here so the turn path can decide that
    /// without parsing the message a second time. The token itself is removed from
    /// `text`, so what remains is the task.
    pub skills: Vec<SkillInfo>,
    /// Workflows this message invoked, in the order they were mentioned. Empty in
    /// the common case of a message that names none. Names only: the caller loads
    /// the workflow from `commands::WorkflowStore` and composes
    /// `WorkflowInvocation { workflow, task: expanded.text }.prompt()`, because
    /// `mentions` cannot depend on `commands` where the store and the TOML live.
    /// The token is removed from `text` exactly like `@skill:`, so what remains is
    /// the task context.
    pub workflows: Vec<String>,
    /// Images this message attached, in the order they were mentioned.
    ///
    /// Empty in the common case. The caller reads the bytes and turns them into
    /// message parts; the text already carries an `[image attached: …]` line so a
    /// model that cannot see images at least knows one was offered.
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

/// Expands mentions relative to `base` with an agent list.
///
/// An agent is resolved before a path so a bare `@reviewer` reaches the persona;
/// agent names cannot contain `/` or `.`, so a real path never looks like one.
/// When both exist the file is still reachable as `@./reviewer`, and a warning
/// says so.
pub fn expand_mentions_with(text: &str, base: &Path, agents: &[AgentInfo]) -> Expanded {
    expand_mentions_full(text, base, agents, &[])
}

/// Expands mentions with both an agent list and the configured MCP servers.
///
/// `@mcp:<name>` is deliberately **not** connected here: this function can only
/// attach what it is given, so an unknown server warns and attaches nothing. The
/// caller connects the server and adds its tools to the session; what the model
/// reads from this block is the server's identity and the tools the caller just
/// listed for it.
///
/// `@skill:<name>` and `@workflow:<name>` are reported rather than attached, for
/// the same reason: both are invocations the caller has to run, and `mentions`
/// carries only their names because it cannot depend on `commands` where the
/// store and the TOML live.
pub fn expand_mentions_full(
    text: &str,
    base: &Path,
    agents: &[AgentInfo],
    servers: &[McpInfo],
) -> Expanded {
    expand_mentions_all(text, base, agents, servers, &[], &[])
}

/// Expands mentions with agents, MCP servers, installed skills, and installed
/// workflows.
///
/// This is the one place a mention is turned into anything. Order inside the
/// loop matters: the `mcp:`, `skill:` and `workflow:` namespaces are handled
/// before anything touches the filesystem, so `@skill:x` and `@workflow:x` can
/// never be mistaken for a file named `skill:x` or `workflow:x` and cannot depend
/// on what the cwd happens to contain. "resolve before the filesystem fallback,
/// never fall through to a path interpretation" is the security requirement.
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
    let mut invoked_workflows: Vec<String> = Vec::new();
    let mut images: Vec<ImageRef> = Vec::new();

    for mention in parse_mentions(text) {
        // `mcp:<name>` is a namespace, never a path: handled before anything
        // touches the filesystem so `@mcp:x` cannot be mistaken for a file named
        // `mcp:x` and cannot depend on what the cwd happens to contain.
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

        // `skill:<name>` is the same shape of namespace. A skill is not attached:
        // it *is* the instruction set for the turn. Its token is removed from the
        // message instead, so what remains reads as the task the skill is run
        // with, and the caller wraps that in the skill's instructions.
        if let Some(name) = skill_target(&mention.target) {
            if seen.insert(format!("skill:{name}")) {
                match skills.iter().find(|skill| skill.name == name) {
                    Some(skill) => {
                        invoked.push(skill.clone());
                        expanded = expanded.replacen(&mention.raw, "", 1);
                    }
                    None => warnings.push(format!(
                        "no skill named '{name}' (from {}); see {}/<name>/SKILL.md or run /skill list",
                        mention.raw,
                        skill_directory_hint()
                    )),
                }
            }
            continue;
        }

        // `workflow:<name>` is the same shape of namespace. The recipe block is
        // composed by the caller (`WorkflowInvocation::prompt`), which already
        // defuses `</workflow>`; this crate only reports the name and removes the
        // token so the remaining text is the task context.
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

    Expanded {
        text: expanded,
        warnings,
        mcp_servers,
        skills: invoked,
        workflows: invoked_workflows,
        images,
    }
}

/// The server name in an `mcp:<name>` target, or `None` when the target is
/// something else. A trailing `/` would make it a path, so it is rejected
/// explicitly.
fn mcp_target(target: &str) -> Option<&str> {
    let name = target.strip_prefix("mcp:")?.trim_end_matches(':');
    if name.is_empty() || name.contains('/') {
        return None;
    }
    Some(name)
}

/// The skill name in a `skill:<name>` target, under the same rules as
/// [`mcp_target`]: a namespace, never a path.
fn skill_target(target: &str) -> Option<&str> {
    let name = target.strip_prefix("skill:")?.trim_end_matches(':');
    if name.is_empty() || name.contains('/') {
        return None;
    }
    Some(name)
}

/// The workflow name in a `workflow:<name>` target, under the same rules as
/// [`skill_target`]: a namespace, never a path.
fn workflow_target(target: &str) -> Option<&str> {
    let name = target.strip_prefix("workflow:")?.trim_end_matches(':');
    if name.is_empty() || name.contains('/') {
        return None;
    }
    Some(name)
}

/// Where skills live, for the warning text. This crate cannot know the home
/// directory (`commands::skill_dir` owns that), so the message names the layout
/// instead of an absolute path that would be wrong when `HOME` is overridden.
fn skill_directory_hint() -> &'static str {
    "~/.agents/skills"
}

/// Where workflows live, for the warning text. This crate cannot know the home
/// directory (`commands::WorkflowStore` owns that), so the message names the
/// layout instead of an absolute path.
fn workflow_directory_hint() -> &'static str {
    "~/.agents/workflows"
}

/// Renders `<mcp name="…">` for an activated server: enough for the model to know
/// which tools it now has, and where they came from.
///
/// The tool descriptions are the server's own text and are therefore untrusted —
/// they are passed through `defuse_block_close` like every other attachment body
/// so a description cannot end the block and speak as the harness.
fn attach_mcp(server: &McpInfo, remaining: &mut usize, warnings: &mut Vec<String>) -> Option<String> {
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
    block.push_str(&defuse_block_close(&body[..body.len().min(limit)], BLOCK_CLOSERS));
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
    // mojibake, so it is reported for the caller to turn into a message part. The
    // extension is a hint only — the magic bytes decide, so a `.png` that is really
    // a text file still attaches as text.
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

/// The image mime type for a path, judged by its first bytes.
///
/// The extension is not trusted: a `.png` that contains prose is a text file, and
/// a `.txt` that starts with the PNG signature is a picture. Both happen, and the
/// provider rejects a mislabelled part with an error that names neither the file
/// nor the reason.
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
    // The persona is included, but as the *sub-agent's* instructions: the point of
    // naming an agent in a prompt is to delegate the turn to it, not to have the
    // current model pretend to be it. Doing the work in the mentioned persona was
    // the earlier behaviour and it made `@explorer` a no-op label on the same
    // model and the same context window.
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
    // The persona's copy is neutralised before the wrapper is closed around it, so
    // the wrapper's own tags stay live and a `</agent>` in the prompt cannot end the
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

fn attach_directory(
    path: &Path,
    display: &str,
    warnings: &mut Vec<String>,
) -> Option<String> {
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
            if is_dir {
                format!("{}/", name)
            } else {
                name
            }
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

/// Keeps attached content from closing the block that carries it.
///
/// The blocks are text a model reads, not XML it parses, but a closing tag *inside*
/// the body defeats the only structure the block has: an agent prompt containing
/// `</agent>` would end the delegation wrapper early, and everything after it would
/// read as a fresh instruction from the harness instead of as that agent's own
/// text. Escaping the `<` keeps the body visible while leaving the wrapper the last
/// thing that closes the block.
fn defuse_block_close(text: &str, closing_tags: &[&str]) -> String {
    let mut out = text.to_string();
    for tag in closing_tags {
        out = out.replace(&format!("</{tag}>"), &format!("&lt;/{tag}>"));
    }
    out
}

/// Every `</…>` that could end a block early, closed in one place so a new block
/// kind cannot forget one.
const BLOCK_CLOSERS: &[&str] = &["agent", "instructions", "file", "directory", "mcp", "skill"];

/// Whether `text` may start a mention at `index`. Exposed so callers highlight
/// exactly what the tokenizer would expand.
pub fn is_mention_start(text: &str, index: usize) -> bool {
    can_start_mention(text[..index].chars().next_back())
}