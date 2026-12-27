/// One row in `/help` and the TUI command picker. `arguments` is the inline
/// usage hint (for example `[on|off]`) and is empty for zero-argument commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandSpec {
    pub name: &'static str,
    pub arguments: &'static str,
    pub description: &'static str,
}

/// Single source of truth for command names, usage hints, help text, and the
/// TUI picker.
pub const COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        name: "/decide",
        arguments: "<n>",
        description: "answer the pending decision by its number (see decision_list)",
    },
    CommandSpec {
        name: "/compact",
        arguments: "",
        description: "summarize older messages to free context",
    },
    CommandSpec {
        name: "/memory",
        arguments: "[list|edit <id> [text]|remove <id>|path]",
        description: "show, edit, or prune the curated memory files injected into every session",
    },
    CommandSpec {
        name: "/dream",
        arguments: "",
        description: "curate old notes into memory (one model request)",
    },
    CommandSpec {
        name: "/memorize",
        arguments: "<task>",
        description: "consolidate and prune memory against this session's work (one model request)",
    },
    CommandSpec {
        name: "/clear",
        arguments: "",
        description: "write HANDOFF.md for the next session, then start fresh",
    },
    CommandSpec {
        name: "/rewind",
        arguments: "",
        description: "jump back to an earlier turn in the TUI",
    },
    CommandSpec {
        name: "/stream",
        arguments: "[on|off]",
        description: "toggle response streaming",
    },
    CommandSpec {
        name: "/thinking",
        arguments: "[on|off]",
        description: "turn reasoning on or off",
    },
    CommandSpec {
        name: "/effort",
        arguments: "[none|minimal|low|medium|high|xhigh|max|default]",
        description: "set reasoning effort level",
    },
    CommandSpec {
        name: "/history",
        arguments: "",
        description: "show recent turns",
    },
    CommandSpec {
        name: "/sessions",
        arguments: "",
        description: "switch sessions from this launch directory in the TUI",
    },
    CommandSpec {
        name: "/goal",
        arguments: "<objective>",
        description: "route read-only tasks to local worker processes for this turn",
    },
    CommandSpec {
        name: "/init",
        arguments: "",
        description: "explore the repository and create AGENTS.md",
    },
    CommandSpec {
        name: "/doctor",
        arguments: "",
        description: "check the sandbox, providers, database, MCP manifests, and model reachability",
    },
    CommandSpec {
        name: "/embed",
        arguments: "[notes|memory|transcript|all] [--rebuild]",
        description: "index the semantic search layer (needs [embedding] in .agents/config.toml)",
    },
    CommandSpec {
        name: "/export",
        arguments: "[json|markdown] [<path>]",
        description: "save this transcript to a file (JSON is lossless, Markdown is readable)",
    },
    CommandSpec {
        name: "/import",
        arguments: "<path>",
        description: "start a new session from an exported transcript",
    },
    CommandSpec {
        name: "/review",
        arguments: "[path]",
        description: "review code in the given path (or the current directory)",
    },
    CommandSpec {
        name: "/loop",
        arguments: "[<iterations>] <task>",
        description: "work autonomously until the task reports done or the cap is reached",
    },
    CommandSpec {
        name: "/skill",
        arguments: "<skill-name> [<task>|show|edit|remove]",
        description: "add, run, or manage project/global skills; /skill add asks where to store it",
    },
    CommandSpec {
        name: "/workflow",
        arguments: "<name> [<task>|show|edit|remove]",
        description: "save a reviewed command recipe from this conversation and replay it",
    },
    CommandSpec {
        name: "/agents",
        arguments: "[<name>|add|remove|show|edit]",
        description: "manage and switch assistant agents",
    },
    CommandSpec {
        name: "/mcp",
        arguments: "<search|inspect|add|list|remove> <name>",
        description: "discover and install MCP servers from the Official MCP Registry",
    },
    CommandSpec {
        name: "/schedule",
        arguments: "[list|add <name> [mode=.. every=.. task=\"..\" rules=<path>]|remove|enable|disable|run|log <name>]",
        description: "list, create, run, or inspect scheduled jobs (added by --schedule-add)",
    },
    CommandSpec {
        name: "/cost",
        arguments: "[total|prices]",
        description: "show tokens spent this session (or in the database) and their estimated cost",
    },
    CommandSpec {
        name: "/admin",
        arguments: "[status|history]",
        description: "show whether administrative requests are enabled, and their audit trail",
    },
    CommandSpec {
        name: "/new",
        arguments: "",
        description: "start a fresh conversation session",
    },
    CommandSpec {
        name: "/help",
        arguments: "",
        description: "list commands",
    },
    CommandSpec {
        name: "/quit",
        arguments: "",
        description: "exit the chat",
    },
    CommandSpec {
        name: "/provider",
        arguments: "",
        description: "switch provider and choose a model",
    },
    CommandSpec {
        name: "/models",
        arguments: "",
        description: "list models from the current provider",
    },
];

/// One word the palette offers after a command name, with the usage hint for
/// whatever follows it.
///
/// Commands whose argument is a fixed set of verbs are unusable from memory
/// (nobody remembers whether `/mcp` takes `find` or `search`), so the palette
/// completes the verbs instead of only the command name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubcommandSpec {
    pub name: &'static str,
    /// Inline usage hint for this subcommand, e.g. `<name>`; empty when none.
    pub arguments: &'static str,
    pub description: &'static str,
}

pub const MCP_SUBCOMMANDS: &[SubcommandSpec] = &[
    SubcommandSpec {
        name: "search",
        arguments: "<term>",
        description: "find servers in the Official MCP Registry",
    },
    SubcommandSpec {
        name: "inspect",
        arguments: "<name>",
        description: "show a server's packages, env vars, and whether it can run here",
    },
    SubcommandSpec {
        name: "add",
        arguments: "<name> [--global]",
        description: "install a server into .agents/mcp (or --global for ~/.agents/mcp), then health-check it",
    },
    SubcommandSpec {
        name: "list",
        arguments: "",
        description: "show the servers configured in both trees",
    },
    SubcommandSpec {
        name: "remove",
        arguments: "<name>",
        description: "delete a server's manifest",
    },
];

pub const WORKFLOW_SUBCOMMANDS: &[SubcommandSpec] = &[
    SubcommandSpec {
        name: "list",
        arguments: "",
        description: "show every saved recipe and its description",
    },
    SubcommandSpec {
        name: "add",
        arguments: "<name>",
        description: "draft a recipe from this conversation's bash calls, review it, then save",
    },
    SubcommandSpec {
        name: "show",
        arguments: "<name>",
        description: "print a recipe's exact saved steps",
    },
    SubcommandSpec {
        name: "edit",
        arguments: "<name>",
        description: "open the recipe's TOML in $EDITOR, then re-validate it",
    },
    SubcommandSpec {
        name: "remove",
        arguments: "<name>",
        description: "delete a saved recipe after a confirmation",
    },
    SubcommandSpec {
        name: "invoke",
        arguments: "<name> [<task>]",
        description: "run a recipe as reviewed context for one ordinary turn",
    },
];

/// The `/schedule` verbs, in the order the command's own usage message names them.
///
/// The argument form is `key=value` rather than bare positionals because a job has
/// four optional settings and only one of them (`task`) is free text: `every=30`
/// cannot be mistaken for a task, while `add nightly 30` can.
pub const SCHEDULE_SUBCOMMANDS: &[SubcommandSpec] = &[
    SubcommandSpec {
        name: "list",
        arguments: "",
        description: "show every job, its next run, and its last three runs",
    },
    SubcommandSpec {
        name: "add",
        arguments: "<name> [mode=propose|apply] [every=<minutes>] [task=\"...\"] [rules=<path>]",
        description: "create a job (defaults: the dream pass, propose-only, daily)",
    },
    SubcommandSpec {
        name: "remove",
        arguments: "<name>",
        description: "delete a job and its run history",
    },
    SubcommandSpec {
        name: "enable",
        arguments: "<name>",
        description: "allow a job to run again",
    },
    SubcommandSpec {
        name: "disable",
        arguments: "<name>",
        description: "stop a job from being due; its history is kept",
    },
    SubcommandSpec {
        name: "run",
        arguments: "<name>",
        description: "run a job now, whether or not it is due (needs the model)",
    },
    SubcommandSpec {
        name: "log",
        arguments: "<name> [<runs>]",
        description: "show every recorded run with its full summary or proposal",
    },
];

/// The `/cost` verbs. Three, because they answer three different questions: what
/// did this conversation cost, what has this database cost, and what rates is the
/// arithmetic using.
pub const COST_SUBCOMMANDS: &[SubcommandSpec] = &[
    SubcommandSpec {
        name: "total",
        arguments: "",
        description: "every request recorded in this database, not just this session",
    },
    SubcommandSpec {
        name: "prices",
        arguments: "",
        description: "the price table in effect and which config files supplied it",
    },
];

pub fn subcommands(command: &str) -> &'static [SubcommandSpec] {
    match command {
        "/mcp" => MCP_SUBCOMMANDS,
        "/schedule" => SCHEDULE_SUBCOMMANDS,
        "/cost" => COST_SUBCOMMANDS,
        "/workflow" => WORKFLOW_SUBCOMMANDS,
        _ => &[],
    }
}

pub fn help_text() -> String {
    let usages: Vec<String> = COMMANDS
        .iter()
        .map(|spec| {
            if spec.arguments.is_empty() {
                spec.name.to_string()
            } else {
                format!("{} {}", spec.name, spec.arguments)
            }
        })
        .collect();
    let width = usages.iter().map(String::len).max().unwrap_or(0);
    let rows: Vec<String> = COMMANDS
        .iter()
        .zip(usages)
        .map(|(spec, usage)| format!("  {usage:<width$}  {}", spec.description))
        .collect();
    format!("Commands:\n{}", rows.join("\n"))
}
