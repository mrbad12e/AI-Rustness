//! Delegation: running one self-contained task in its own session and reporting the
//! answer back into the caller's turn.
//!
//! The feature is a *host* (this crate's [`SubagentHost`] plus a [`SubagentTarget`]) and
//! a *runner* ([`run_subagent`]). The host lives in the binary because the decisions need
//! state this crate does not own: the provider table, the agent definitions and the API
//! keys. This crate owns the conversation: the child's system prompt, the nested tool
//! loop, the transcript, and the report.
//!
//! Two properties are structural rather than prompt-level, because a model can argue
//! with a prompt:
//!
//! 1. **No recursion.** A sub-agent's request carries no `subagent` tool. The depth
//!    counter is the second lock on the same door, covering a host that hands back a
//!    tool list of its own.
//! 2. **Deny stays denied.** The child's rules are the union of the parent's and the
//!    sub-agent's own, and a parent deny wins over an agent allow. Otherwise naming a
//!    permissive agent would be a privilege escalation available to a model.

use std::cell::Cell;
use std::sync::OnceLock;

use anyhow::{Context, Result};
use chat_protocol::{ChatMessage, ChatObserver, SessionOptions, SubagentEvent, SubagentInfo};
use permissions::Rule;
use serde_json::Value;
use store::{NewSession, Session, Store};

use crate::cancel::CancelToken;
use crate::turn::{ApprovalFlow, run_turn_with};

/// How deep delegation may nest.
///
/// One: a user turn is depth 0 and its sub-agent is depth 1. The `subagent` tool is not
/// offered to a child at all, so this is the backstop against a host handing back a
/// wider tool list — a nested turn runs on the same thread, so depth is stack depth too.
pub const MAX_SUBAGENT_DEPTH: u8 = 1;

thread_local! {
    /// Delegation depth of the turn running on this thread.
    ///
    /// Thread-local rather than a parameter threaded through `run_turn` and every UI
    /// call site: depth describes the call stack, which is what a thread-local is for.
    static DEPTH: Cell<u8> = const { Cell::new(0) };
}

/// The delegation depth of the turn running on this thread: `0` for a user turn.
pub fn current_depth() -> u8 {
    DEPTH.with(Cell::get)
}

/// Runs `body` one delegation level deeper. The counter is restored on unwind too,
/// so a panicking child cannot leave the parent looking like a sub-agent.
pub(crate) fn deeper<R>(body: impl FnOnce(u8) -> R) -> R {
    struct Reset(u8);
    impl Drop for Reset {
        fn drop(&mut self) {
            DEPTH.with(|depth| depth.set(self.0));
        }
    }
    let previous = DEPTH.with(|depth| {
        let next = depth.get().saturating_add(1);
        depth.set(next);
        next
    });
    let _reset = Reset(previous - 1);
    body(previous)
}

/// Where a sub-agent's session should point, and what it should call itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentTarget {
    pub provider: String,
    pub base_url: String,
    /// Empty when the host has no key for `provider` (an unauthenticated
    /// local server, or a provider whose key the host could not read).
    pub api_key: String,
    pub model: String,
    /// Per-agent fallback chain; None inherits process-wide fallbacks.
    pub fallbacks: Option<Vec<crate::FallbackTarget>>,
    /// The wire format the child's provider speaks.
    ///
    /// Carried rather than inherited: a child on a *different* provider must speak that
    /// provider's protocol. The host resolves it from the credentials file, so this
    /// crate still knows nothing about `~/.agents`.
    pub dialect: chat_protocol::Dialect,
    /// The installed agent to record on the session row.
    pub agent: String,
    /// The instructions the sub-agent runs under.
    pub system_prompt: String,
    /// Machine-wide instructions from the host's administrator file.
    pub global_instructions: String,
    /// Where the installed skills are, and which ones exist, as one line for the child's
    /// prompt; empty to omit it.
    ///
    /// Supplied by the host because skills live in `~/.agents`, which this crate knows
    /// nothing about, and a prompt built from ambient state would not be testable. It is
    /// separate from `permissions` on purpose: a read grant nothing is told about is a
    /// capability nothing uses, and a child cannot run the `/skill` command.
    pub skills: String,
    /// The rules that bound what it may do, already combined with the parent's.
    pub permissions: Vec<Rule>,
    /// Thinking override from the installed agent; `None` keeps the parent's.
    pub thinking: Option<bool>,
    /// Effort override from the installed agent; a per-call `effort` argument
    /// wins over this.
    pub effort: Option<chat_protocol::ThinkingEffort>,
}

/// What the binary answers when a model delegates.
///
/// The trait is small on purpose: the runner passes what the model asked for and
/// what the parent session already had, and the host decides provider, model,
/// persona, key, and the combined rule set.
pub trait SubagentHost: Send + Sync {
    /// Resolves one delegation request. `Err` is reported to the parent model as a
    /// failed tool result instead of failing the turn: an unknown agent name is a
    /// mistake the model can fix, not a reason to lose the conversation.
    fn resolve(&self, request: &SubagentRequest, parent: &Session) -> Result<SubagentTarget>;
}

/// The host used when the binary installed none: delegation is unavailable.
///
/// Failing here rather than falling back to an unrestricted child is the point: a host
/// that cannot be consulted must not be replaced by a default that grants more than the
/// parent had.
pub struct NoSubagentHost;

impl SubagentHost for NoSubagentHost {
    fn resolve(&self, _request: &SubagentRequest, _parent: &Session) -> Result<SubagentTarget> {
        anyhow::bail!(
            "delegation is not available in this build: the harness installs the sub-agent host \
             at startup, and nothing did. Use the tools directly instead."
        )
    }
}

static HOST: OnceLock<Box<dyn SubagentHost>> = OnceLock::new();

/// Installs the process-wide sub-agent host. Only the first call has an effect,
/// mirroring `tools::set_knowledge_db`.
pub fn set_subagent_host(host: impl SubagentHost + 'static) -> bool {
    HOST.set(Box::new(host)).is_ok()
}

#[cfg(test)]
tokio::task_local! {
    pub(crate) static TEST_HOST: &'static dyn SubagentHost;
}

fn subagent_host() -> &'static dyn SubagentHost {
    #[cfg(test)]
    if let Ok(host) = TEST_HOST.try_with(|host| *host) {
        return host;
    }
    HOST.get().map_or(&NoSubagentHost, |host| &**host)
}

/// One parsed `subagent` tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentRequest {
    /// The self-contained prompt the child receives.
    pub task: String,
    /// The installed agent to run as, verified by the host.
    pub agent: String,
    /// Which lane the child may work in. Narrower than the parent's tool list.
    pub scope: tools::SubagentScope,
    pub model: Option<String>,
    pub provider: Option<String>,
    /// A per-call override; `default` and `off` explicitly clear the inherited level, so
    /// keep the parsed spelling rather than collapsing it to an enum.
    pub effort: Option<String>,
    /// Explicit opt-in for a background job. Absent or false keeps the ordinary
    /// synchronous delegation path. A non-boolean value is a parse error.
    pub background: bool,
}

impl SubagentRequest {
    /// The child's options: the parent's whole set, overridden only where the request
    /// names something.
    ///
    /// Cloned rather than rebuilt: a child on the same provider inherits everything the
    /// parent's row carries (reasoning adapter, output cap, retry budget), and a field
    /// added to [`SessionOptions`] later must not silently stop at the delegation.
    pub(crate) fn child_options(&self, parent: &SessionOptions) -> Result<SessionOptions> {
        let mut options = parent.clone();
        if let Some(level) = &self.effort {
            options.set_effort(level).map_err(anyhow::Error::msg)?;
        }
        Ok(options)
    }

    /// Parses the tool arguments. `task` is required: a delegation with no prompt would
    /// start a session that only knows its own instructions.
    pub fn parse(args: &Value) -> Result<Self> {
        let field = |key: &str| {
            args.get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        };
        let task = field("task").ok_or_else(|| {
            anyhow::anyhow!("subagent: 'task' is required and must describe the whole job")
        })?;
        let agent = field("agent").ok_or_else(|| {
            anyhow::anyhow!("subagent: 'agent' is required; choose a name from list_subagents")
        })?;
        let scope = match args.get("scope").and_then(Value::as_str) {
            Some(raw) => tools::SubagentScope::parse(raw).ok_or_else(|| {
                anyhow::anyhow!("subagent: 'scope' must be one of all, repo, web (got '{raw}')")
            })?,
            None => tools::SubagentScope::All,
        };
        let background = match args.get("background") {
            None => false,
            Some(Value::Bool(flag)) => *flag,
            Some(_) => anyhow::bail!("subagent: 'background' must be true or false"),
        };
        Ok(Self {
            task,
            agent,
            scope,
            model: field("model"),
            provider: field("provider"),
            effort: args
                .get("effort")
                .map(|value| {
                    let level = value
                        .as_str()
                        .ok_or_else(|| anyhow::anyhow!("subagent: effort must be a string"))?;
                    SessionOptions::default()
                        .set_effort(level)
                        .map_err(anyhow::Error::msg)?;
                    Ok::<_, anyhow::Error>(level.to_owned())
                })
                .transpose()?,
            background,
        })
    }
}

/// Numeric snapshot before appending the reply. Uses the context gauge for messages and
/// the same four-character heuristic for serialized schemas.
#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub(crate) struct PromptSample {
    system: usize,
    notes: usize,
    schemas: usize,
    history: usize,
}

impl PromptSample {
    pub(crate) fn measure(
        messages: &[ChatMessage],
        guidance: &str,
        body: &Value,
        note_chars: usize,
    ) -> Self {
        // with_prompt has already restored the original system message.
        let (system, notes, history) = match messages.split_first() {
            Some((first, rest)) if first.is_system() => {
                let base = context::estimate_tokens(&messages[..1]);
                let notes = (note_chars / 4).min(base);
                (base - notes + guidance.chars().count() / 4, notes, rest)
            }
            _ => (0, 0, messages),
        };
        Self {
            system,
            notes,
            schemas: body
                .get("tools")
                .map_or(0, |tools| tools.to_string().chars().count() / 4),
            history: context::estimate_tokens(history),
        }
    }
}

/// Observed replies, not UI events: hidden reasoning still counts. No text is retained.
#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub(crate) struct RequestMetrics {
    requests: u64,
    chars: usize,
    totals: chat_protocol::UsageTotals,
    reasoning_reports: u64,
    reasoning_tokens: u64,
    adapters: Vec<String>,
    prompt_total: PromptSample,
    history_first: usize,
    history_last: usize,
    calls_per_reply: Vec<usize>,
}

impl RequestMetrics {
    pub(crate) fn record(
        &mut self,
        session: &Session,
        text: Option<&str>,
        usage: Option<chat_protocol::TokenUsage>,
        prompt: PromptSample,
        calls: usize,
    ) {
        if self.requests == 0 {
            self.history_first = prompt.history;
        }
        self.history_last = prompt.history;
        self.prompt_total.system += prompt.system;
        self.prompt_total.notes += prompt.notes;
        self.prompt_total.schemas += prompt.schemas;
        self.prompt_total.history += prompt.history;
        self.calls_per_reply.push(calls);
        let dialect = crate::Dialect::parse(&session.dialect);
        let adapter = if dialect == crate::Dialect::OpenAi {
            crate::dialect::openai::adapter_name(
                &session.base_url,
                &session.model,
                SessionOptions::from_json(&session.options_json).reasoning_adapter,
            )
        } else {
            dialect.as_str().to_owned()
        };
        if !self.adapters.contains(&adapter) {
            self.adapters.push(adapter);
        }
        self.requests += 1;
        self.chars += text.unwrap_or_default().chars().count();
        if let Some(usage) = usage {
            if usage.is_reported() {
                self.totals.add(usage);
            }
            if let Some(tokens) = usage.reasoning {
                self.reasoning_reports += 1;
                self.reasoning_tokens = self.reasoning_tokens.saturating_add(tokens);
            }
        }
    }

    pub(crate) fn summary(&self, options: &SessionOptions, elapsed: std::time::Duration) -> String {
        let effort = match (options.thinking, options.effort) {
            (false, _) => "off".to_owned(),
            (true, None) => "default".to_owned(),
            (true, Some(level)) => format!("{level:?}").to_ascii_lowercase(),
        };
        let covered = |count, value: String| match count {
            0 => "N/A".to_owned(),
            n if n == self.requests => value,
            n => format!("{value} ({n}/{} replies)", self.requests),
        };
        let adapter = if self.adapters.is_empty() {
            "N/A".to_owned()
        } else {
            self.adapters.join(",")
        };
        let detail = if self.requests == 0 {
            "prompt token estimates: N/A; tool calls per reply: N/A".to_owned()
        } else {
            let prompt = &self.prompt_total;
            format!(
                "prompt token estimates (sum): instructions {}; notes {}; tool schemas {}; \
                 history {} (first {} → last {}); tool calls per reply: {:?}",
                prompt.system,
                prompt.notes,
                prompt.schemas,
                prompt.history,
                self.history_first,
                self.history_last,
                self.calls_per_reply,
            )
        };
        format!(
            "adapter: {adapter}; effort: {effort}; duration: {:.2}s; completed requests: {}; \
             reasoning chars: {}; tokens in/out: {}; reasoning tokens: {}\n{detail}",
            elapsed.as_secs_f64(),
            self.requests,
            self.chars,
            covered(
                self.totals.requests,
                format!("{}/{}", self.totals.input, self.totals.output)
            ),
            covered(self.reasoning_reports, self.reasoning_tokens.to_string()),
        )
    }

    pub(crate) fn unexpected_reasoning(&self, options: &SessionOptions) -> bool {
        !options.thinking && (self.chars > 0 || self.reasoning_tokens > 0)
    }
}

/// The result of one delegation, for the parent's `[tool result: …]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentReport {
    /// Per-run counts and adapter information, never the reasoning itself.
    pub diagnostics: String,
    pub session_id: String,
    pub agent: String,
    pub model: String,
    pub provider: String,
    /// The sub-agent's final message, empty when it produced none.
    pub answer: String,
    /// How many tool calls the child executed.
    pub steps: usize,
    /// `true` when the turn was cancelled before the child finished. The child
    /// wrote a `[tool error: …] cancelled before this tool ran` result for
    /// every tool call it did not run.
    pub cancelled: bool,
    /// Set when the run stopped early (a request failed, or the user cancelled
    /// it). The answer is still reported, with this caveat attached.
    pub stopped: Option<String>,
    /// What the leader's notes already established for this run, so the parent
    /// model sees earlier findings alongside this child's answer.
    pub run_notes: Vec<NoteDigest>,
    /// How many notes the run actually has: `run_notes` holds at most `RUN_NOTES_SHOWN`,
    /// fetched with a probe of `RUN_NOTES_PROBE` so the report can admit when more exist.
    pub run_note_total: usize,
}

impl SubagentReport {
    /// Renders the text the parent model reads. The session id is included so a human can
    /// `--resume` it: the child's transcript is the evidence for the answer.
    pub fn to_tool_text(&self) -> String {
        let who = if self.agent.is_empty() {
            "a sub-agent".to_string()
        } else {
            format!("sub-agent '{}'", self.agent)
        };
        let mut out = format!(
            "{who} finished after {} tool call(s) using {}/{} (session {}).",
            self.steps, self.provider, self.model, self.session_id
        );
        if !self.diagnostics.is_empty() {
            out.push('\n');
            out.push_str(&self.diagnostics);
        }
        if self.cancelled {
            out.push_str(
                "\n\n[stopped: cancelled by the user at the next tool boundary; every tool call \
                 it did not run has a result row]",
            );
        } else if let Some(stopped) = &self.stopped {
            out.push_str(&format!("\n\n[stopped: {stopped}]"));
            // A rate limit is the common way a delegation stops early, and the parent model
            // has no other way to know that trying again is reasonable rather than
            // pointless. Left unsaid, it reads like a permanent failure and the work is
            // silently dropped.
            if crate::retry::is_retryable_failure(stopped) {
                out.push_str(
                    "\n\n[retryable: this failure is temporary (a rate limit, a server error, a \
                     dropped connection, or a stream that died before it answered). Re-issue the \
                     same `subagent` call — with the same task — if you still need this result; \
                     another attempt will usually get through. Do not re-issue it if the answer \
                     above is already enough.]",
                );
            }
        }
        out.push_str("\n\n");
        if self.answer.is_empty() {
            // A run that stopped early has a reason in the caveat above, and it would be
            // misleading to suggest the work "may have been done".
            out.push_str(if self.stopped.is_some() {
                "(the sub-agent produced no final message: it stopped before it could answer, so \
                 there is no report to read. The reason is in the caveat above; its session has \
                 whatever it did manage before stopping.)"
            } else {
                "(the sub-agent produced no final message; read its session with --resume if \
                 the work may have been done anyway)"
            });
        } else {
            out.push_str(&self.answer);
        }
        // The run's recorded findings follow the answer: the leader reads the report, then
        // what the delegation tree already established, without spending a `note_search`.
        if !self.run_notes.is_empty() {
            out.push_str("\n\n");
            out.push_str(&render_run_notes(&self.run_notes, self.run_note_total));
        }
        out
    }
}

/// Everything validated and resolved before a child session exists.
///
/// Foreground delegation prepares and runs in one call. Background delegation
/// prepares on the parent turn, reserves a job, and hands this owned value to a
/// worker thread behind a start gate. No references into the parent turn live
/// here. Deliberately no `Debug`: `api_key` and `prompt` must not be logged.
pub(crate) struct PreparedDelegation {
    pub(crate) target: SubagentTarget,
    pub(crate) parent_id: String,
    pub(crate) cwd: String,
    pub(crate) run_id: String,
    pub(crate) tool_names: Vec<&'static str>,
    pub(crate) options: SessionOptions,
    pub(crate) note_block: String,
    pub(crate) prompt: String,
    pub(crate) api_key: String,
    pub(crate) fallbacks: Option<Vec<crate::FallbackTarget>>,
    pub(crate) task: String,
}

fn root_run_id(parent: &Session) -> String {
    if parent.parent_id.is_empty() {
        parent.id.clone()
    } else {
        parent.parent_id.clone()
    }
}

fn normalize_task(task: &str) -> String {
    task.split(char::is_whitespace)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Validates a delegation once and builds the owned inputs a child needs.
///
/// `background` selects the final read-only allowlist for a background worker;
/// foreground delegation keeps the existing lane-scoped list. Validation includes
/// depth, the installed host and its target, the filtered tool list, options and
/// prompt construction, but does not create a session or call a provider.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_delegation(
    parent_options: &SessionOptions,
    parent: &Session,
    parent_api_key: &str,
    parent_tools: &[String],
    request: &SubagentRequest,
    run_id: String,
    established: &[NoteDigest],
    established_total: usize,
    background: bool,
) -> Result<PreparedDelegation> {
    let depth = current_depth();
    if depth >= MAX_SUBAGENT_DEPTH {
        anyhow::bail!(
            "subagent: already {} level(s) deep; a sub-agent may not delegate to another one",
            depth
        );
    }

    let target = subagent_host()
        .resolve(request, parent)
        .context("resolving the sub-agent")?;

    // The tool list is computed from what the parent actually had, minus the excluded
    // tools, then narrowed to the requested lane (or, for background work, to the
    // conservative read-only allowlist): the child cannot gain a capability by being
    // delegated to, and a web researcher is not handed the repository.
    let refs: Vec<&str> = parent_tools.iter().map(String::as_str).collect();
    let tool_names = if background {
        tools::background_subagent_tools(&refs)
    } else {
        tools::subagent_tools_scoped(&refs, request.scope)
    };
    if tool_names.is_empty() {
        anyhow::bail!(
            "subagent: this session has no tools a sub-agent could use in the '{}' lane, so the \
             delegation would have nothing to work with",
            request.scope.label()
        );
    }

    let note_block = render_run_notes(established, established_total);
    let prompt = compose_subagent_prompt(parent, &target, &tool_names, request, &note_block);
    let mut options = request.child_options(parent_options)?;
    // The agent definition may set thinking and effort. An explicit effort in the
    // request wins; otherwise the agent's profile applies.
    if let Some(thinking) = target.thinking {
        options.thinking = thinking;
    }
    if request.effort.is_none()
        && let Some(level) = target.effort
    {
        options.effort = Some(level);
        options.thinking = true;
    }
    let cwd = if parent.cwd.trim().is_empty() {
        crate::launch_dir()
    } else {
        parent.cwd.clone()
    };
    // A same-provider child borrows the parent's key: the host has no access to
    // it (keys live in the config file, and this one may have been supplied on the
    // command line or belong to a provider that is no longer saved).
    let api_key = if target.api_key.is_empty() {
        parent_api_key.to_string()
    } else {
        target.api_key.clone()
    };
    let fallbacks = target.fallbacks.clone();
    Ok(PreparedDelegation {
        target,
        parent_id: parent.id.clone(),
        cwd,
        run_id,
        tool_names,
        options,
        note_block,
        prompt,
        api_key,
        fallbacks,
        task: normalize_task(&request.task),
    })
}

/// Reads the root run's note snapshot from the parent store, then prepares.
pub(crate) fn prepare_delegation_from_store(
    parent_options: &SessionOptions,
    store: &Store,
    parent: &Session,
    parent_api_key: &str,
    parent_tools: &[String],
    request: &SubagentRequest,
    background: bool,
) -> Result<PreparedDelegation> {
    let run_id = root_run_id(parent);
    let established_hits = store
        .notes_in_run(&run_id, RUN_NOTES_PROBE)
        .unwrap_or_default();
    // The probe may return one more than the digest renders; that is how the child is
    // told (in `render_run_notes`) that its brief was clipped.
    let established_total = established_hits.len();
    let established: Vec<NoteDigest> = digests(&established_hits);
    prepare_delegation(
        parent_options,
        parent,
        parent_api_key,
        parent_tools,
        request,
        run_id,
        &established,
        established_total,
        background,
    )
}

/// Runs one foreground delegation and returns its report.
///
/// `parent_api_key` is the key the parent's turn authenticated with, which a child on the
/// same provider reuses (the store holds no keys). The child is a real session row,
/// created here so it survives the turn: the parent model only sees the report, but the
/// full transcript stays readable with `--resume`.
#[allow(clippy::too_many_arguments)]
pub async fn run_subagent(
    client: &reqwest::Client,
    parent_options: &SessionOptions,
    store: &mut Store,
    parent: &Session,
    parent_api_key: &str,
    parent_tools: &[String],
    request: &SubagentRequest,
    observer: &mut dyn ChatObserver,
    approval: ApprovalFlow<'_>,
    cancel: &CancelToken,
) -> Result<SubagentReport> {
    let prepared = prepare_delegation_from_store(
        parent_options,
        store,
        parent,
        parent_api_key,
        parent_tools,
        request,
        false,
    )?;
    run_prepared(
        client,
        prepared,
        store,
        observer,
        approval,
        cancel,
        &mut |_| {},
    )
    .await
}

/// Runs one prepared delegation in the given store and returns its report.
///
/// Foreground callers create the session in the parent's store. A background
/// worker passes its own store connection and uses `on_session` to publish the new
/// child session id before the child turn starts.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_prepared(
    client: &reqwest::Client,
    prepared: PreparedDelegation,
    store: &mut Store,
    observer: &mut dyn ChatObserver,
    approval: ApprovalFlow<'_>,
    cancel: &CancelToken,
    on_session: &mut dyn FnMut(&str),
) -> Result<SubagentReport> {
    let PreparedDelegation {
        target,
        parent_id,
        cwd,
        run_id,
        tool_names,
        options,
        note_block,
        prompt,
        api_key,
        fallbacks,
        task,
    } = prepared;
    let mut session = store
        .create_session(NewSession {
            provider: &target.provider,
            base_url: &target.base_url,
            model: &target.model,
            dialect: target.dialect.as_str(),
            cwd: &cwd,
            system_prompt: &prompt,
            options_json: &options.to_json(),
            // The child starts with nothing known about the window; the parent's
            // number belongs to a possibly different model.
            context_window: 0,
            // Written on the row because an empty rule list means *unrestricted*
            // to `chat::run_turn`; a delegation that means to restrict must put
            // its rules on the session, not merely hold them here.
            permissions: &target.permissions,
            parent_id: &parent_id,
            agent: &target.agent,
        })
        .context("creating the sub-agent's session")?;
    on_session(&session.id);

    let mut history = crate::initial_history(
        &session,
        &crate::PromptParts {
            launch_dir: &cwd,
            // Machine-wide instructions apply to every session, including children.
            global_instructions: &target.global_instructions,
            // The child of a different project would otherwise carry this one's
            // curated memory into its prompt. Memory belongs to a directory.
            memory: "",
            // A handoff describes the *leader's* work in progress; a child is given
            // a self-contained task instead, and handing it the parent's history
            // summary would invite it to redo or second-guess that work.
            handoff: "",
        },
    );
    let mut next_seq = 1;

    // Child-scoped identity: the observer owns exactly one `SubagentInfo` for
    // this run. Emit the start even if the nested run then fails.
    let info = SubagentInfo {
        id: session.id.clone(),
        agent: target.agent.clone(),
        provider: target.provider.clone(),
        model: target.model.clone(),
        task,
    };
    observer.subagent_started(&info);
    let mut child_observer = DelegationObserver::new(observer, info.clone());

    // The child's nested turn captures its own grant snapshot from its session row and
    // passes it to each tool call, so the parent's grants stay intact without a save
    // and restore around the await.
    let mut deny = permissions::DenyApprover;
    let counter = StepCounter {
        note_chars: if note_block.is_empty() {
            0
        } else {
            2 + note_block.chars().count()
        },
        ..StepCounter::default()
    };
    let child_names: Vec<String> = tool_names.iter().map(|s| s.to_string()).collect();
    let started = std::time::Instant::now();
    let outcome = deeper(|depth| {
        // A nested run has no user to ask, so a run that somehow starts at the cap
        // fails closed rather than inheriting the parent's approver.
        let approval = if depth >= MAX_SUBAGENT_DEPTH {
            &mut deny as ApprovalFlow<'_>
        } else {
            approval
        };
        // `run_turn_with` wants `&[String]` while `tool_names` is `Vec<&'static str>`;
        // the owned copy is borrowed here, not moved.
        Box::pin(run_turn_with(
            client,
            &mut session,
            &api_key,
            &options,
            &mut history,
            &mut next_seq,
            store,
            &mut child_observer,
            approval,
            &child_names,
            cancel,
            Some(counter),
            fallbacks.as_deref(),
        ))
    })
    .await;
    let elapsed = started.elapsed();
    let diagnostics = match outcome
        .as_ref()
        .ok()
        .and_then(|report| report.metrics.as_ref())
    {
        Some(metrics) => {
            let mut summary = metrics.summary(&options, elapsed);
            if metrics.unexpected_reasoning(&options) {
                let warning = "provider returned reasoning despite effort off";
                child_observer.warning(&format!("{warning}: {summary}"));
                summary.push_str(&format!("\n[warning: {warning}]"));
            }
            summary
        }
        None => format!(
            "duration: {:.2}s; request metrics unavailable",
            elapsed.as_secs_f64()
        ),
    };

    // `run_turn_with` returns `Ok` for a failed model request — the reason is in
    // `TurnReport::failure` — so the report is built from whatever the child managed to
    // say, plus that failure when there is one.
    let (steps, cancelled, stopped) = match &outcome {
        Ok(report) => (
            report.steps,
            report.cancelled,
            // A cancelled run already carries the better `cancelled` caveat, and its
            // "failure" would be the cancellation itself.
            report.failure.clone().filter(|_| !report.cancelled),
        ),
        Err(error) => (0, false, Some(format!("{:#}", error))),
    };

    // One close signal, here, where the counts are known: `Finished` is the trait's only
    // "this child is done" call, so a UI cannot be closed twice or left running. A bail
    // before `subagent_started` never reaches this, which is correct — no child existed.
    observer.subagent_finished(&info, steps, stopped.as_deref());
    // The child's OWN notes, as a digest on the report. Re-queried after the run because
    // the child was writing during it: `established` above is what it inherited, this is
    // what it contributed. Without it the leader must call `note_search` to learn what the
    // child found.
    //
    // Notes are tagged with the ROOT run id, so the run filter is the attribution — a
    // session filter would silently drop untagged notes, which `notes_in_run` keeps.
    let run_note_hits = store
        .notes_in_run(&run_id, RUN_NOTES_PROBE)
        .unwrap_or_default();
    let run_note_total = run_note_hits.len();
    let run_notes: Vec<NoteDigest> = digests(&run_note_hits);
    let report = SubagentReport {
        diagnostics,
        session_id: session.id.clone(),
        agent: target.agent,
        model: session.model.clone(),
        provider: session.provider.clone(),
        answer: final_answer(&history),
        steps,
        cancelled,
        stopped,
        run_notes,
        run_note_total,
    };
    Ok(report)
}

/// What one run of the tool loop produced.
pub struct TurnReport {
    pub(crate) metrics: Option<RequestMetrics>,
    pub steps: usize,
    /// `true` when the run stopped because the user cancelled it. The turn wrote a
    /// `[tool error: …] cancelled before this tool ran` result for every call it did not
    /// run, so the transcript stays replayable.
    pub cancelled: bool,
    /// Why the run stopped before the model finished its answer, when it did.
    ///
    /// The loop treats a failed model request as "stop this turn", not as an `Err`: the
    /// transcript is still valid and an interactive user can resume. That leaves the
    /// *reason* nowhere to go — `observer.error` shows it but writes no message row — so
    /// it is carried here. A delegation depends on this: without it a child whose
    /// provider answered `429` returned `Ok` with an empty answer and no way to tell a
    /// rate limit from a crash.
    pub failure: Option<String>,
}

/// Counts the tool calls one delegated run makes.
///
/// Reported rather than enforced: a fixed cap cut off legitimate exploration mid-batch
/// and turned the rest of the run into budget errors. An interactive turn is stopped by
/// the user, and a child is bounded by its own context window and the per-command
/// timeout. The depth cap still prevents recursion.
#[derive(Debug, Clone, Copy, Default)]
pub struct StepCounter {
    steps: usize,
    pub(crate) note_chars: usize,
}

impl StepCounter {
    /// Records one tool call that is about to run.
    pub(crate) fn record(&mut self) {
        self.steps += 1;
    }

    /// Tool calls recorded so far.
    pub fn steps(&self) -> usize {
        self.steps
    }
}

/// The last assistant message that carried text, which is the child's answer.
///
/// Scanning backwards matters: the newest row after a tool-heavy run is a `tool` result,
/// and its text is not an answer.
fn final_answer(history: &[ChatMessage]) -> String {
    history
        .iter()
        .rev()
        .filter(|message| message.is_assistant())
        .filter_map(|message| message.content.as_deref())
        .map(str::trim)
        .find(|content| !content.is_empty())
        .unwrap_or_default()
        .to_string()
}

/// A note reduced to what fits in the established-notes block: a subject and the first
/// body line, both hard-capped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteDigest {
    pub subject: String,
    pub first_line: String,
}

/// How many notes of a run the digest shows, and how many it asks the store for.
///
/// The render caps at `RUN_NOTES_SHOWN`, but `run_subagent` asks for `RUN_NOTES_PROBE` so
/// the 9th hit is a sentinel: if it comes back, the digest can say more notes exist
/// instead of silently clipping them.
const RUN_NOTES_SHOWN: usize = 8;
const RUN_NOTES_PROBE: usize = RUN_NOTES_SHOWN + 1;

/// Projects stored notes onto the digest's two fields.
///
/// The hit count is needed *before* the notes become digests, because it is what tells
/// `render_run_notes` its input was clipped.
fn digests(hits: &[store::NoteHit]) -> Vec<NoteDigest> {
    hits.iter()
        .map(|hit| NoteDigest {
            subject: hit.note.subject.clone(),
            first_line: hit
                .note
                .body
                .lines()
                .next()
                .unwrap_or_default()
                .trim()
                .to_string(),
        })
        .collect()
}

/// Renders the "already established this run" block from a run's live notes.
///
/// `total` is how many notes the run actually has (the caller fetches
/// `RUN_NOTES_PROBE` so a 9th hit proves truncation). Returns an empty string when
/// there are no notes. Caps (hard): max `RUN_NOTES_SHOWN` notes, subject ≤40 chars,
/// first body line ≤90 chars, truncating with `…`.
///
/// When `total > RUN_NOTES_SHOWN` a final line admits the clipping as a lower bound —
/// the probe only ever fetches `RUN_NOTES_PROBE` — and points at `note_search` with
/// `"scope":"run"`.
pub(crate) fn render_run_notes(notes: &[NoteDigest], total: usize) -> String {
    if notes.is_empty() {
        return String::new();
    }
    let mut out = String::from("Already established this run:\n");
    for note in notes.iter().take(RUN_NOTES_SHOWN) {
        let subject = if note.subject.trim().is_empty() {
            "->".to_string()
        } else {
            truncate(&note.subject, 40)
        };
        let first_line = truncate(&note.first_line, 90);
        out.push_str(&format!("  • {subject} — {first_line}\n"));
    }
    if total > RUN_NOTES_SHOWN {
        let more = total - RUN_NOTES_SHOWN;
        let noun = if more == 1 { "note" } else { "notes" };
        out.push_str(&format!(
            "… at least {more} more {noun} in this run, not shown here. Call note_search with \"scope\":\"run\" to read them.\n"
        ));
    }
    out
}

fn truncate(text: &str, max: usize) -> String {
    let taken: String = text.chars().take(max).collect();
    if taken.chars().count() < text.chars().count() {
        let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    } else {
        taken
    }
}

/// Builds the child's system prompt: its persona (if any), then the delegation framing
/// that tells it what it is and how to answer.
pub(crate) fn compose_subagent_prompt(
    parent: &Session,
    target: &SubagentTarget,
    tool_names: &[&str],
    request: &SubagentRequest,
    note_block: &str,
) -> String {
    let mut prompt = target.system_prompt.trim().to_string();
    if prompt.is_empty() {
        prompt.push_str(
            "You are a sub-agent: a coding assistant that was given one self-contained task by \
             another assistant.",
        );
    }
    prompt.push_str(&format!(
        "\n\n<!-- harness:subagent -->\n\
         You are running as a sub-agent for the session {} ({}). Another assistant delegated \
         one task to you and is waiting for your report; it sees nothing you do except your \
         final message, and you see none of its conversation.\n\n\
         Work in `{}` and use the tools you were given. Do not ask questions: nobody will \
         answer them, so decide and continue. Do not try to delegate further.\n\n\
         Your last message is your entire report. Say what you found or changed, name the \
         files and line numbers that matter, and mention anything you could not do. Keep it \
         to what the delegating assistant needs to continue; do not paste whole files.",
        parent.id,
        if parent.model.is_empty() {
            "unknown model".to_string()
        } else {
            parent.model.clone()
        },
        if parent.cwd.trim().is_empty() {
            crate::launch_dir()
        } else {
            parent.cwd.clone()
        },
    ));
    if !request.task.is_empty() {
        // Restated in the system prompt as well as the user message: a model that opts to
        // "read the instructions" should find the task there too.
        prompt.push_str(&format!("\n\nYour task:\n{}", request.task));
    }
    // What an earlier sub-agent (or the leader) already established for this run, placed
    // after the task restatement and before the tool list.
    if !note_block.is_empty() {
        prompt.push_str("\n\n");
        prompt.push_str(note_block);
    }
    prompt.push_str(
        "\n\nGroup independent tool calls in the same reply when possible. Wait for results \
         before issuing dependent calls, and follow any required ordering. If you must read \
         project instructions first, wait for that result before choosing other calls. \
         Each call is still subject to permission checks.",
    );
    prompt.push_str(&format!(
        "\n\nYour lane: {}. {}",
        request.scope.description(),
        match request.scope {
            tools::SubagentScope::Web =>
                "Use the web tools; local files and the shell are unavailable.",
            tools::SubagentScope::Repo =>
                "Use the local file and shell tools; the web is unavailable.",
            tools::SubagentScope::All => "Both local and web tools are available.",
        }
    ));
    // Per-tool triggers are added at request time from the filtered list.
    prompt.push_str(
        "\n\nKnowledge handoff: notes are shared with the leader and siblings. \
        Your TODO list belongs to this sub-session. Leave memory promotion to the leader.\n",
    );
    // A skill lives at an absolute path outside the launch directory, so a child told to
    // follow one by name cannot find it by guessing. The host supplies this line because
    // `~/.agents` is the binary's business, not this crate's. Omitted when none exist.
    let skills = target.skills.trim();
    if !skills.is_empty() {
        prompt.push_str(&format!("\n\n{skills}"));
    }
    prompt.push_str(&format!(
        "\n\nTools available to you: {}.",
        tool_names.join(", ")
    ));
    // A denied tool once cost a whole delegation: the child re-issued `bash ls` four times
    // in three seconds and the burst tripped the provider's rate limit before it reached
    // the task. The refusal message says this too, but saying it up front is cheaper than
    // one wasted request.
    prompt.push_str(
        "\n\nTool refusals are final. If a tool answers `permission denied` or `not allowed`, do \
         not call it again with different arguments in the hope it will work: the refusal is a \
         policy decision for this session and will not change. Switch to a tool in the list above, \
         and if the task genuinely needs the denied one, say so in your report and carry on with \
         what you can do.",
    );
    prompt
}

/// Forwards the child's output to the parent's observer, labelled.
///
/// The label matters: without it a sub-agent's reasoning and tool calls appear in the
/// parent's transcript as if the parent had done them.
///
/// Streaming blocks are bracketed start-to-end: the first delta opens the block with a
/// one-time attribution header, and `*_end` closes it. Later deltas pass through raw so
/// the label is never repeated before every token. A block that was never announced
/// (non-streamed `assistant()`, or an `*_end` with no preceding delta) never gets an end.
pub(crate) struct DelegationObserver<'a> {
    inner: &'a mut dyn ChatObserver,
    info: SubagentInfo,
    /// Whether the current assistant streamed block has announced its header.
    assistant_announced: bool,
    /// Whether the current thinking streamed block has announced its header.
    thinking_announced: bool,
    /// The assistant text accumulated during the current streamed block, so a single
    /// `Message` can be emitted at `assistant_end` rather than per delta.
    assistant_text: String,
}

/// Which streamed block an attribution header belongs to.
#[derive(Clone, Copy)]
enum Block {
    Assistant,
    Thinking,
}

impl<'a> DelegationObserver<'a> {
    pub(crate) fn new(inner: &'a mut dyn ChatObserver, info: SubagentInfo) -> Self {
        Self {
            inner,
            info,
            assistant_announced: false,
            thinking_announced: false,
            assistant_text: String::new(),
        }
    }

    /// Emits the one-time attribution header for the given block kind, then marks it
    /// announced so later deltas pass through raw.
    fn announce(&mut self, block: Block) {
        let already = match block {
            Block::Assistant => self.assistant_announced,
            Block::Thinking => self.thinking_announced,
        };
        if already {
            return;
        }
        // Read the label before borrowing the flag back mutably: holding a `&mut` into
        // one field across a call that borrows `*self` is what the borrow checker rejects.
        let label = self.info.bracket();
        self.inner.attribution(&label);
        match block {
            Block::Assistant => self.assistant_announced = true,
            Block::Thinking => self.thinking_announced = true,
        }
    }
}

impl ChatObserver for DelegationObserver<'_> {
    fn thinking(&mut self, text: &str) {
        self.inner
            .thinking(&format!("{} {}", self.info.bracket(), text));
    }

    fn thinking_delta(&mut self, text: &str) {
        self.announce(Block::Thinking);
        self.inner.thinking_delta(text);
    }

    fn thinking_end(&mut self) {
        if self.thinking_announced {
            self.inner.attribution_end();
            self.thinking_announced = false;
        }
        self.inner.thinking_end();
    }

    fn assistant(&mut self, text: &str) {
        self.inner
            .assistant(&format!("{} {}", self.info.bracket(), text));
        self.assistant_text.push_str(text);
    }

    fn assistant_delta(&mut self, text: &str) {
        self.announce(Block::Assistant);
        self.inner.assistant_delta(text);
        self.assistant_text.push_str(text);
    }

    fn assistant_end(&mut self) {
        if self.assistant_announced {
            self.inner.attribution_end();
            self.assistant_announced = false;
        }
        self.inner.assistant_end();
        let text = std::mem::take(&mut self.assistant_text);
        let text = text.trim().to_string();
        if !text.is_empty() {
            self.inner.subagent_event(&SubagentEvent::message(text));
        }
    }

    fn tool_call(&mut self, name: &str, arguments: &str) {
        self.inner.tool_call(&self.info.tool_label(name), arguments);
        self.inner.subagent_event(&SubagentEvent::tool_call(
            name,
            tool_call_detail(name, arguments),
        ));
    }

    fn tool_result(&mut self, name: &str, text: &str, is_error: bool) {
        self.inner
            .tool_result(&self.info.tool_label(name), text, is_error);
    }

    fn error(&mut self, text: &str) {
        self.warn(text);
    }

    fn warning(&mut self, text: &str) {
        self.warn(text);
    }

    fn info(&mut self, text: &str) {
        self.inner
            .info(&format!("{} {}", self.info.bracket(), text));
    }
}

impl DelegationObserver<'_> {
    /// A child's error is a warning to the parent: the run continues, and the
    /// parent's transcript has to show it came from the child.
    fn warn(&mut self, text: &str) {
        let labelled = format!("{} {}", self.info.bracket(), text);
        self.inner.warning(&labelled);
        self.inner.subagent_event(&SubagentEvent::warning(labelled));
    }
}

/// A single line bounded at 120 characters with all newlines collapsed, used
/// for a `ToolCall` event's `detail`. The `chat` crate does not depend on
/// `tui`, so this is a local helper instead of reusing the tool-view table.
fn tool_call_detail(name: &str, arguments: &str) -> String {
    let value: Option<serde_json::Value> = serde_json::from_str(arguments).ok();
    let detail = match (name, value.as_ref()) {
        ("bash", Some(value)) => value
            .get("command")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        (_, Some(value)) => value
            .get("path")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        _ => arguments.to_string(),
    };
    let collapsed: String = detail
        .chars()
        .filter(|c| *c != '\n' && *c != '\r')
        .collect();
    let mut out: String = collapsed.chars().take(120).collect();
    if out.len() < collapsed.len() {
        out.push_str("…");
    }
    out
}

/// The JSON schema the parent model fills in, re-exported so a test can assert
/// that the tool the model is offered is the one this module parses.
pub fn tool_spec() -> Option<&'static tools::ToolSpec> {
    tools::tools().iter().find(|spec| spec.name == "subagent")
}
