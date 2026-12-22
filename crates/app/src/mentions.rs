//! `@`-mention expansion and palette data for the binary.
//!
//! The tokenizer, the block formats, the suggestion ranking, and the project
//! walk live in the `mentions` crate. This module is the thin adapter that
//! supplies the installed agents and the configured MCP servers, so `@reviewer`
//! attaches a persona while `@src/main.rs` still attaches a file.
//!
//! It is also where `@mcp:<name>` becomes a permission grant. That cannot live in
//! `mentions` (which cannot see a session) nor in `crates/mcp` (which cannot see
//! the session row), so the adapter is the seam: it connects the server, attaches
//! what it listed, and prepends the resulting rules to the session.
//!
//! A third job is `@skill:<name>`. The skills directory lives in `commands`, which
//! `mentions` does not depend on, so the adapter is again the seam: it loads the
//! `SKILL.md`, seeds the palette with `@skill:` rows, and reports which skills a
//! message invoked so the turn path can run the turn under one.
//!
//! A fourth job is `@workflow:<name>`. Like skills, the workflows directory lives
//! in `commands`, so the adapter is again the seam: it loads workflow names and
//! descriptions, seeds the palette with `@workflow:` rows, and reports which
//! workflows a message invoked so the turn path can compose the recipe prompt.

use std::path::{Path, PathBuf};

use agents::AgentStore;
use commands::WorkflowStore;
use store::Session;

pub use mentions::{
    AgentInfo, Expanded, ImageRef, MAX_IMAGE_BYTES, McpInfo, MentionEntry, SkillInfo, ToolInfo,
    WorkflowInfo, collect_entries, expand_mentions_all, expand_mentions_full, expand_mentions_with,
};

/// Expands mentions relative to `base`, resolving `@<name>` against the
/// installed agents first.
///
/// A missing or unreadable agent directory only disables `@<agent>`; file and
/// directory mentions keep working, so this never fails the turn.
pub fn expand_with_installed_agents(text: &str, base: &Path) -> Expanded {
    expand_mentions_with(text, base, &installed_agents_for(base))
}

/// The installed orchestrator persona addressed by the reserved `@swarm-god`
/// mention.
pub const SWARM_GOD_AGENT: &str = "swarm-god";

/// If `text` starts with a leading `@swarm-god` mention, returns the goal text
/// after it (trimmed). Returns `None` when the text does not start with
/// `@swarm-god`. A reserved mention without a goal returns `Some("")`.
///
/// Called before generic `@`-expansion so `@swarm-god` never lands in the
/// agent-attachment path: it is its own entry point, and the installed
/// `swarm-god` persona is activated as the session's main agent rather than
/// delegated to as a child (a child could not delegate further).
pub fn swarm_god_goal(text: &str) -> Option<String> {
    let rest = text.trim_start();
    let rest = rest.strip_prefix("@swarm-god")?;
    // A bare `@swarm-god-other` is a different agent name, not this entry point:
    // after `@swarm-god` there must be whitespace (the goal separator) or end.
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    // Reserve the bare mention too; callers can report a missing goal locally.
    Some(rest.trim().to_string())
}

/// Loads the agents a mention may point at. Ordering is the store's (most
/// recently updated first), which is also the order the TUI palette shows.
pub fn installed_agents() -> Vec<AgentInfo> {
    installed_agents_for(&std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

pub fn installed_agents_for(base: &Path) -> Vec<AgentInfo> {
    let global = AgentStore::open();
    let project = AgentStore::for_project(base);
    match global.and_then(|store| {
        let mut agents = store.list()?;
        let mut project_agents = project.list().unwrap_or_default();
        for agent in &project_agents {
            agents.retain(|a| a.name != agent.name);
        }
        agents.append(&mut project_agents);
        Ok(agents)
    }) {
        Ok(agents) => agents.iter().map(AgentInfo::from_agent).collect(),
        Err(_) => Vec::new(),
    }
}

/// The installed skills a mention may point at, as `@skill:<name>` palette rows.
///
/// Loaded from `commands` (which owns the skills directory and the name
/// validation) rather than through a path here, so an invalid or unreadable
/// `SKILL.md` is skipped in exactly one place for both front ends.
pub fn installed_skills() -> Vec<SkillInfo> {
    installed_skills_for(&std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

pub fn installed_skills_for(base: &Path) -> Vec<SkillInfo> {
    let Ok(global) = commands::SkillStore::default() else {
        return Vec::new();
    };
    let project = commands::SkillStore::for_project(base);
    let mut skills = project.list().unwrap_or_default();
    let project_names: Vec<_> = skills.iter().map(|s| s.name.clone()).collect();
    skills.extend(
        global
            .list()
            .unwrap_or_default()
            .into_iter()
            .filter(|s| !project_names.contains(&s.name)),
    );
    skills
        .into_iter()
        .filter_map(|skill| {
            let store = if project_names.contains(&skill.name) {
                &project
            } else {
                &global
            };
            let instructions = store.read(&skill.name).ok()?;
            let path = store.skill_path(&skill.name).ok()?;
            Some(SkillInfo::new(
                skill.name,
                skill.description,
                instructions,
                path.display().to_string(),
            ))
        })
        .collect()
}

/// The installed workflows a mention may point at, as `@workflow:<name>` palette
/// rows.
///
/// Loaded from `commands` (which owns the workflows directory and the TOML) rather
/// than through a path here, so an invalid or unreadable workflow file is skipped
/// in exactly one place for both front ends. Only names and descriptions come
/// back: `mentions` cannot depend on `commands`, so it carries just the name and
/// leaves the recipe wording to `WorkflowInvocation::prompt`.
pub fn installed_workflows() -> Vec<WorkflowInfo> {
    let Ok(store) = WorkflowStore::default() else {
        return Vec::new();
    };
    match store.list() {
        Ok(workflows) => workflows
            .into_iter()
            .map(|workflow| WorkflowInfo::new(workflow.name, workflow.description))
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// The configured MCP servers, as names for the palette.
///
/// Read from the process hub rather than from disk so the palette and the turn
/// agree: a server whose manifest failed to load is absent from both, and its
/// warning has already been printed once.
pub fn configured_servers() -> Vec<MentionEntry> {
    match mcp::hub() {
        Some(hub) => hub
            .server_names()
            .into_iter()
            .map(|name| {
                let detail = hub
                    .server_config(&name)
                    .map(|config| format!("{} · {}", config.origin.label(), config.command_line()))
                    .unwrap_or_default();
                MentionEntry::mcp(name, detail)
            })
            .collect(),
        None => Vec::new(),
    }
}

/// Seeds the `@` palette: every installed agent, then every installed skill, then
/// every installed workflow, then a bounded walk of the current project.
pub fn palette_entries(base: &Path) -> Vec<MentionEntry> {
    let mut entries = collect_entries(
        base,
        &installed_agents_for(base),
        &installed_skills_for(base),
        &installed_workflows(),
        mentions::DEFAULT_WALK_LIMIT,
    );
    // Servers go in front of the walked paths: `@mcp:` is a small, deliberate list
    // and should not be ranked below a thousand equally-plausible file paths.
    let mut servers = configured_servers();
    servers.append(&mut entries);
    servers
}

/// Like [`palette_entries`], but relative to the current working directory.
pub fn palette_entries_here() -> Vec<MentionEntry> {
    palette_entries(&std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

/// Expands mentions and activates any MCP server the message names.
///
/// This is the whole `@mcp:<name>` behaviour, in one place, in this order:
///
/// 1. Connect each named server and list its tools (`hub.activate`).
/// 2. Build the `<mcp>` attachment from **that** listing, so the descriptions the
///    model reads are the descriptions the grant covers.
/// 3. Prepend one allow rule per tool to the session, and persist the row.
///
/// Session-scoped on purpose: nothing is restored afterwards. The rules stay for
/// the rest of the session, exactly like an "allow for this session" answer, and
/// because they are per-alias and written on the session row a resumed session
/// keeps them. `already_active` keeps a second mention from rewriting the row.
///
/// A server that fails to connect is reported and contributes no rules: the turn
/// still runs, with the built-ins it always had.
pub async fn expand_and_activate(
    text: &str,
    base: &Path,
    session: &mut Session,
    store: &mut store::Store,
) -> Expanded {
    let agents = installed_agents_for(base);
    let mut messages: Vec<String> = Vec::new();

    // The servers this message names, in order, without connecting anything yet.
    let named = mentioned_servers(text);

    let mut servers: Vec<McpInfo> = Vec::new();
    for name in &named {
        let Some(hub) = mcp::hub() else {
            messages.push(format!(
                "mcp: no MCP client is installed; '@mcp:{name}' does nothing"
            ));
            continue;
        };
        match hub.activate(name).await {
            Ok((activation, origin)) => {
                let info = server_info(hub, name);
                // A server whose tools are all denied by its own manifest is
                // reported rather than "activated": granting nothing while saying
                // otherwise is how a user comes to trust a server that cannot work.
                if !mcp::is_useful(&activation) {
                    messages.push(format!(
                        "mcp: '{name}' listed {} tool(s) but none are usable under its own \
                         permissions; not activated",
                        activation.aliases.len()
                    ));
                    continue;
                }
                if mcp::already_active(&session.permissions, &activation) {
                    messages.push(format!("mcp: '{name}' is already active in this session"));
                    servers.push(info);
                    continue;
                }
                // The rules are prepended as a **block, in order**. The obvious
                // `for rule { insert(0, rule) }` reverses them, which put a
                // manifest's `deny` behind the `allow` it exists to narrow — so
                // the deny could never fire. Found by running this against the
                // fake server and reading the persisted row back.
                //
                // `splice` keeps `activation.rules`' own order: narrowings first,
                // because the policy is first-match-wins.
                session
                    .permissions
                    .splice(0..0, activation.rules.iter().cloned());
                if let Err(error) = store.update_permissions(&session.id, &session.permissions) {
                    messages.push(format!(
                        "mcp: could not save the '{name}' activation: {error:#}"
                    ));
                }
                messages.push(mcp::activation_summary(name, &activation, origin.label()));
                servers.push(info);
            }
            Err(error) => messages.push(error),
        }
    }

    let mut expanded = expand_mentions_all(
        text,
        base,
        &agents,
        &servers,
        &installed_skills_for(base),
        &installed_workflows(),
    );
    // The activation lines travel with the expansion so the caller has one thing
    // to report instead of two independent channels.
    expanded.warnings.splice(0..0, messages);
    expanded
}

/// The names in `@mcp:<name>` mentions, in order, without duplicates.
///
/// Read straight from the tokenizer so this and the expander cannot disagree
/// about what counts as a mention.
fn mentioned_servers(text: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for mention in mentions::parse_mentions(text) {
        let Some(name) = mention.target.strip_prefix("mcp:") else {
            continue;
        };
        let name = name.trim_end_matches(':');
        if name.is_empty() || name.contains('/') {
            continue;
        }
        if !names.iter().any(|known| known == name) {
            names.push(name.to_string());
        }
    }
    names
}

/// The attachment for one activated server: where it came from, what it runs, and
/// every tool it listed.
fn server_info(hub: &mcp::McpHub, name: &str) -> McpInfo {
    let detail = match hub.server_config(name) {
        Some(config) => format!(
            "server '{name}' ({} config {}, runs: {})",
            config.origin.label(),
            config.source.display(),
            config.command_line()
        ),
        None => format!("server '{name}'"),
    };
    let tools = hub
        .tools()
        .into_iter()
        .filter(|spec| spec.name.starts_with(&format!("mcp__{}__", sanitize(name))))
        .map(|spec| {
            ToolInfo::new(
                spec.name.to_string(),
                spec.description.to_string(),
                Some(spec.parameters.to_string()),
            )
        })
        .collect();
    McpInfo::new(name, detail, tools)
}

/// The same byte-wise mapping the alias builder uses, so the prefix filter above
/// matches what `mcp::alias` produced.
fn sanitize(name: &str) -> String {
    name.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' => (byte + 32) as char,
            b'a'..=b'z' | b'0'..=b'9' | b'_' => byte as char,
            _ => '_',
        })
        .collect()
}
