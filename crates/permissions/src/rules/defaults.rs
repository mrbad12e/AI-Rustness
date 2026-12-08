use super::*;

/// The rule set installed on a new interactive session: a "builder" profile.
///
/// The built-in tools are the preferred way to work. Reads and the TODO list are
/// allowed, whole-file writes and edits ask first, and shell commands are gated
/// per program so the shell replacements for the built-ins (`sed`, `cat`,
/// `grep`, `find`, `ls`, ...) are denied while `git` and the basic shell
/// commands (`cd`, `pwd`, `echo`, `printf`, `test`, ...) remain usable. Builds
/// and language runtimes (`cargo`, `rustc`, `python3`, `python`) are deliberately
/// not allowlisted; they ask first, like any other unlisted program. Network
/// access is allowed for the `web_fetch`/`web_search` tools; the shell itself
/// stays network-isolated, so `bash` cannot reach the internet.
///
/// `cwd` is the launch directory. Its absolute form and `/tmp` are part of the
/// read/write grant, because the sandbox already makes both writable: the old
/// leading `deny_read("/**")` matched *every* absolute path, so `write_file` to
/// `/tmp/x` was denied while `bash` could write it. `..` and paths outside the
/// directory (such as `/etc`) stay denied. The one read granted outside both
/// roots is the installed-skills directory (`<home>/.agents/skills/**`), because
/// a skill is an instruction a session is expected to follow; it is added to the
/// read scope only, and never to the write scope.
///
/// The read/write patterns are matched against the raw argument the model
/// supplied, so the traversal denies must precede the scoped allows: order is
/// load-bearing because the first match wins. `chat::run_turn` hands this policy
/// the *resolved* path (see [`resolve_path`]), not the raw one, so `~` and
/// symlinks are judged in the form the filesystem will use.
pub fn default_session_rules(cwd: &str) -> Vec<Rule> {
	// Installed skills are instructions, not project files, so they sit outside
	// the launch directory and are granted here — before the blanket `/**` deny
	// below, which would otherwise be the rule that decides them. Read only: a
	// skill is an input (see `skill_read_rules` for why not `~/.agents/**`).
	let skills = skill_read_rules(&home_dir());
	// The credential file has to be refused even for the skills directory that
	// the rule below is about to open, so this precedes it.
	let (vault_read, vault_write) = vault_rules();
	let mut rules = vec![
		// ---- the vault, before anything that grants access ----
		//
		// `deny_read("/**")` below refuses these paths anyway, so on their own
		// they would be redundant. What they add is *staying* correct: the
		// first-match-wins order means this deny still decides the credential
		// after the scoped grants, the skills rule, and any `request_access`
		// approval for the home directory have widened what is allowed.
		vault_read[0].clone(),
		vault_read[1].clone(),
		vault_write[0].clone(),
		vault_write[1].clone(),
		// ---- tool axis ----
		Rule::allow_tool("read_file"),
		Rule::allow_tool("read_lines"),
		Rule::allow_tool("list_dir"),
		Rule::allow_tool("find_files"),
		Rule::allow_tool("grep"),
		Rule::ask_tool("str_replace"),
		Rule::ask_tool("write_file"),
		Rule::allow_tool("bash"),
		// Background jobs are `bash` with a longer clock, not a new capability:
		// the same command axis (`Action::run_command`) inspects the job, and the
		// child is spawned through the same sandbox. Asking first would mean a
		// `--prompt` run could never use them at all, since it has no approver and
		// fails closed — which is how they were discovered to be missing here.
		// `background_poll`/`background_kill` only read or reap a job this session
		// already started.
		Rule::allow_tool("background_exec"),
		Rule::allow_tool("background_poll"),
		Rule::allow_tool("background_kill"),
		Rule::allow_tool("todo_add"),
		Rule::allow_tool("todo_list"),
		Rule::allow_tool("todo_toggle"),
		Rule::allow_tool("todo_rename"),
		Rule::allow_tool("todo_remove"),
		// Asking a question touches no file, so the tool axis is the whole
		// decision; both decision tools are allowed outright.
		Rule::allow_tool("decision_ask"),
		Rule::allow_tool("multiple_ask"),
		Rule::allow_tool("decision_list"),
		Rule::allow_tool("recall"),
		Rule::allow_tool("note_add"),
		Rule::allow_tool("note_search"),
		Rule::allow_tool("memory_add"),
		Rule::allow_tool("memory_search"),
		// Delegation is not a new capability: the sub-agent's own calls are
		// checked against the rules below, so allowing the tool does not widen
		// what this session may touch. Asking first made every delegation open a
		// prompt, which is exactly what a user delegating work to avoid.
		Rule::allow_tool("subagent"),
		// Listing agents is read-only discovery of personas; it touches no
		// project file, so it does not warrant the blanket `ask_tool("*")`
		// prompt below.
		Rule::allow_tool("list_subagents"),
		// Web research is part of the leader's work: an external scouter or
		// scraper has nothing to do if the session cannot fetch a page. Only the
		// harness's HTTP tools get this; `bash` is still sandboxed, with no
		// network unless the session approved one.
		Rule::allow_tool("web_fetch"),
		Rule::allow_tool("web_search"),
		// A future tool has to be named; do not let it inherit "allow".
		Rule::ask_tool("*"),
		// The target axis for web tools. A sub-agent's own rules must repeat
		// this: allows are not inherited from the parent (see `bounded_rules`).
		Rule::allow_network("**"),
		// ---- read targets ----
		Rule::deny_read("**/.."),
		Rule::deny_read("**/../**"),
	];
	// The skills grant comes after the vault deny, so `~/.agents/credential/`
	// stays closed even though its parent directory is otherwise readable. The
	// deny is not redundant with `deny_read("/**")` below: it is the rule that
	// still decides the file after the scoped grants and any `request_access`
	// approval for the home directory have widened what is allowed.
	let (read_scope, write_scope) = scoped_path_rules(cwd);
	rules.extend(skills);
	rules.extend(read_scope);
	rules.extend([
		Rule::deny_read("/**"),
		Rule::allow_read("**"),
		Rule::allow_read("todo:todos"),
		// ---- write targets (the tool axis asks before these run) ----
		Rule::deny_write("**/.."),
		Rule::deny_write("**/../**"),
	]);
	rules.extend(write_scope);
	rules.extend([
		Rule::deny_write("/**"),
		Rule::allow_write("**"),
		Rule::allow_write("todo:todos"),
	]);
	rules.extend([
		// ---- bash programs: use the built-in instead of these ----
		Rule::deny_command("sed"),
		Rule::deny_command("awk"),
		Rule::deny_command("cat"),
		Rule::deny_command("grep"),
		Rule::deny_command("find"),
		Rule::deny_command("ls"),
		Rule::deny_command("touch"),
		Rule::deny_command("more"),
		Rule::deny_command("less"),
		Rule::deny_command("nl"),
		// ---- basic shell programs ----
		// Bounded output filters. `read_lines` still serves a file better, but
		// `| tail -5` on build output is ordinary pipeline trimming, and asking
		// for it was a prompt per command.
		Rule::allow_command("head"),
		Rule::allow_command("tail"),
		Rule::allow_command("wc"),
		Rule::allow_command("sort"),
		Rule::allow_command("uniq"),
		Rule::allow_command("cut"),
		Rule::allow_command("tr"),
		// Version control stays usable; builds and language runtimes do not.
		Rule::allow_command("git"),
		Rule::allow_command("cd"),
		Rule::allow_command("pwd"),
		Rule::allow_command("echo"),
		Rule::allow_command("printf"),
		Rule::allow_command("test"),
		Rule::allow_command("true"),
		Rule::allow_command("false"),
		Rule::allow_command("["),
		// Everything else asks; the user can approve it for the session. This
		// includes `cargo`, `rustc`, `python3`, and `python` — a language runtime
		// can execute arbitrary code, so it is not part of the basic profile.
		Rule::ask_command("*"),
	]);
	rules
}

/// The user's home directory as a rule prefix, empty when it cannot be found.
///
/// Read here and passed down explicitly: a rule set that quietly consulted the
/// environment would make `default_session_rules` depend on the machine it runs
/// on (see `skill_read_rules`, its one caller). An empty result is the honest
/// answer for "unknown", the same way `scoped_path_rules("")` yields no rules.
pub fn home_dir() -> String {
	std::env::home_dir()
		.map(|home| home.to_string_lossy().to_string())
		.unwrap_or_default()
}

/// The credential directory inside the agents directory, relative to its parent.
///
/// Named once and used by both [`vault_rules`] and the sandbox mask, so the rules
/// and the paths they protect cannot drift apart. The provider keys
/// (`config.json`) and the last-used model (`active.json`) both live in here,
/// which is what makes one path worth denying and one directory worth masking.
pub const VAULT_DIR_SUFFIX: &str = ".agents/credential";

/// Deny rules that protect the provider credentials, as `(read, write)`.
///
/// `~/.agents/credential/config.json` holds the API keys (`ProviderConfig.key`).
/// It is the one file a session must never read or modify, and a *deny* is what
/// says so independently of what else is allowed: the scoped grants, a
/// `request_access` approval for the home directory, and the skills read rule all
/// sit above the blanket allows, so without these a narrower accident (a symlink,
/// a grant of `~`, a new allow rule) becomes a credential leak.
/// `policy_for_session` places them ahead of the grants for that reason.
///
/// The whole `credential/` directory is denied, not just the file: `active.json`
/// sits beside it and a future credential file should not need a second rule.
/// Matching `**/` rather than an absolute path covers every spelling at once —
/// `~/.agents/...` after expansion, a home that is not `/home/<user>`, and a
/// checkout that happens to contain `.agents/credential/` of its own. Denying
/// every occurrence costs nothing real: a project's own credential directory is
/// sensitive by the same convention.
///
/// Two read patterns cover the directory bounds: the directory itself, and
/// anything inside it. The second is not redundant — `list_dir` needs the exact
/// form to enumerate, and `read_file` needs the subtree form to open a file in it.
pub fn vault_rules() -> (Vec<Rule>, Vec<Rule>) {
	let exact = format!("**/{VAULT_DIR_SUFFIX}");
	let under = format!("**/{VAULT_DIR_SUFFIX}/**");
	(
		vec![Rule::deny_read(exact.clone()), Rule::deny_read(under.clone())],
		vec![Rule::deny_write(exact), Rule::deny_write(under)],
	)
}

/// Read access to the installed skills: `<home>/.agents/skills` and its subtree.
///
/// Skills are instructions a session may be told to follow, and they live in
/// `~/.agents/skills/<name>/SKILL.md` — outside the launch directory, so the
/// scoped grant below does not reach them and every read fell through to the
/// blanket `deny_read("/**")`. A model could see `/skill list` work and still
/// be unable to read the file it named.
///
/// This is the **narrow** half of `~/.agents`, and deliberately not the whole
/// directory:
///
/// - `~/.agents/credential/config.json` holds the provider API keys
///   (`ProviderConfig.key`), which is the one thing a delegated session must
///   never be able to read — it would turn any prompt-injected sentence into a
///   working credential. `vault_rules` denies the whole `credential/` directory
///   on top of this narrow grant.
/// - `~/.agents/memory/*.md` already reaches a session through
///   `PromptParts.memory`, so a rule for it would only widen the policy.
/// - `~/.agents/agents/*.json` carries the personas' own rule lists.
///
/// Read only: a skill is an input, and nothing in the harness edits one except
/// the user's editor (`commands::edit_skill_command`).
///
/// `home` is a parameter rather than read from the environment so the rule is
/// testable and `scoped_path_rules` keeps its explicit-input contract. An empty
/// or root `home` yields **no** rules: it must not decay into the relative
/// `.agents/skills/**`, which any project could then reach by creating that
/// directory.
///
/// Two rules, mirroring `scoped_path_rules` for the launch directory: the
/// directory itself and its subtree. The bare directory is what `list_dir` needs
/// to enumerate the installed skills — a child told "skills live in `<dir>`" will
/// look there first, and with only the `/**` form that listing was denied while
/// the files inside it were readable.
pub fn skill_read_rules(home: &str) -> Vec<Rule> {
	let home = home.trim().trim_end_matches('/');
	if home.is_empty() {
		return Vec::new();
	}
	let skills = format!("{home}/.agents/skills");
	vec![
		Rule::allow_read(skills.clone()),
		Rule::allow_read(format!("{skills}/**")),
	]
}

/// The absolute spelling of the launch directory and `/tmp`, as `(read, write)`.
///
/// `default_session_rules` installs these immediately before its blanket `/**`
/// denies, so a path the sandbox already makes available is not refused just
/// because the model wrote it absolutely. Delegation re-adds the same pair for
/// the child (see `bounded_rules`), because the child shares the parent's `cwd`
/// and sandbox: the inherited blanket deny would otherwise refuse a path the
/// child can already reach through `bash`.
///
/// An **empty** `cwd` means "unknown project" and yields no rules. It must not
/// decay into `/`, which would allow every absolute path.
pub fn scoped_path_rules(cwd: &str) -> (Vec<Rule>, Vec<Rule>) {
	if cwd.is_empty() {
		return (Vec::new(), Vec::new());
	}
	let trimmed = cwd.trim_end_matches('/');
	// Launching from `/` makes the whole filesystem the project, so the subtree
	// pattern must not become the unreachable `//**`.
	let (root, subtree) = if trimmed.is_empty() {
		("/".to_string(), "/**".to_string())
	} else {
		(trimmed.to_string(), format!("{trimmed}/**"))
	};
	(
		vec![
			Rule::allow_read(root.clone()),
			Rule::allow_read(subtree.clone()),
			Rule::allow_read("/tmp"),
			Rule::allow_read("/tmp/**"),
		],
		vec![
			Rule::allow_write(root),
			Rule::allow_write(subtree),
			Rule::allow_write("/tmp"),
			Rule::allow_write("/tmp/**"),
		],
	)
}

