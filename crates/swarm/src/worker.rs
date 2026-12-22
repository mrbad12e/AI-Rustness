//! One worker attempt: one `chat::run_turn` on the worker's own session.
//!
//! A worker is a session plus a row (`docs/swarm-slice-c.md` §2). The row is created by
//! the scheduler; the session is created here, by the host's credentials, on the first
//! attempt of that role and then **reused**, which is the whole payoff: a worker that
//! takes a second task still holds its reading of the repository.
//!
//! What an attempt knows that an ordinary turn does not:
//!
//! - its **rules and mounts**, compiled from the task's capability and write scopes
//!   ([`crate::scope`]) and written onto the session for the duration, so a worker
//!   cannot keep a scope it no longer holds;
//! - its **tool list** ([`tools::worker_tools`]): `mailbox_send` in, and
//!   `mailbox_recv`/`spawn`/`subagent` out;
//! - an **output cap** and a **report clip**, both from [`crate::Limits`], because the
//!   measured failures were a child reaching a provider's 32,000-token ceiling and a
//!   looping child's 16,000-character answer becoming the leader's input.
//!
//! The `/tmp` isolation the plan asks for is the sandbox's own decision and is not
//! invented here: every command already runs under a private namespace, and a per
//! attempt tmpfs is a `tools::sandbox` change rather than a swarm one.

use std::sync::OnceLock;

use anyhow::{Context as _, Result};
use chat::{ChatObserver, SessionOptions};
use chat_protocol::ChatMessage;
use permissions::{Action, ActionKind, Policy, Rule, Verdict};
use store::{AttemptStatus, Store, SwarmTask};

use crate::limits::Limits;
use crate::plan::Capability;
use crate::scope::compile;

/// What the host must supply for a worker attempt.
///
/// It mirrors `chat::SubagentTarget`: this crate knows nothing about `~/.agents`, the
/// credential file or the provider list, so a target that names an endpoint, a key and
/// a persona is handed in rather than looked up here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerTarget {
    pub provider: String,
    pub base_url: String,
    pub model: String,
    /// The stored spelling (`openai`, `responses`, `anthropic`, `gemini`).
    pub dialect: String,
    pub api_key: String,
    /// The installed agent this worker runs as, or empty.
    pub agent: String,
    /// The persona text, or empty. It sits beside the code-owned worker prompt.
    pub persona: String,
    /// Machine-wide instructions from the host's administrator file.
    pub global_instructions: String,
    /// The named agent's rules, or empty when the task named none. The host reads
    /// `~/.agents/agents/<name>.json`; this crate never does, and bounds them with
    /// the orchestrator's denies before writing them on the session.
    pub permissions: Vec<Rule>,
}

/// What the host is asked to resolve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerSpec {
    pub run_id: String,
    pub project_root: String,
    pub role: String,
    pub agent: String,
    pub provider: String,
    pub model: String,
    /// The worker's existing session, when it has one already. A host may use it to
    /// keep the model the session was created with.
    pub session_id: String,
}

/// Resolves a worker's endpoint and credentials.
pub trait WorkerHost: Send + Sync {
    fn resolve(&self, spec: &WorkerSpec) -> Result<WorkerTarget, String>;
}

static HOST: OnceLock<Box<dyn WorkerHost>> = OnceLock::new();

/// Installs the host. First call wins, like every other process-wide handle: a test
/// that installed one must not change what a later turn sees.
pub fn set_worker_host(host: Box<dyn WorkerHost>) -> bool {
    HOST.set(host).is_ok()
}

/// The installed host, if any.
pub fn worker_host() -> Option<&'static (dyn WorkerHost + 'static)> {
    HOST.get().map(|host| host.as_ref())
}

/// The host a build without one uses: it refuses, because a default that invented a
/// provider would be the one thing this must never do.
pub struct NoWorkerHost;

impl WorkerHost for NoWorkerHost {
    fn resolve(&self, _spec: &WorkerSpec) -> Result<WorkerTarget, String> {
        Err(
            "no swarm worker host is installed, so this run cannot start a worker: \
             the binary installs one at startup"
                .to_string(),
        )
    }
}

/// What one attempt produced.
#[derive(Debug, Clone)]
pub struct AttemptOutcome {
    /// The answer, clipped to `Limits::max_report_chars`, with the clip announced.
    pub report: String,
    /// The answer's length before the clip, so "the cap never fired" and "the provider
    /// said nothing" stay distinguishable.
    pub output_chars: i64,
    pub status: AttemptStatus,
    /// Why it did not complete, when it did not.
    pub reason: String,
}

/// The code-owned worker prompt, beside the planner's at `coordinator.md`.
const WORKER_PROMPT: &str = "\
You are one worker of a swarm run. You were given one task, and you run it with tools.

- Read before you write. The task names what to produce; the repository is the truth.
- Each `bash` call is a fresh shell: a `cd` or an exported variable disappears with it.
- Report findings to the orchestrator with `mailbox_send` when they are worth keeping,
  then finish with a final answer that stands alone.
- Do not ask questions: nobody is watching this run. If a decision is genuinely open,
  take the most reasonable option and say which one you took and why.
- Stay inside your write scope. A write outside it is refused, and a refusal costs you
  a tool call from a bounded budget.";

/// The task as the worker reads it, plus what a wake and accepted dependency
/// evidence add.
fn task_message(task: &SwarmTask, wake_reason: Option<&str>, handoff: Option<&str>) -> String {
    let mut out = format!("# Task: {}\n\n{}", task.title, task.brief);
    if !task.acceptance.is_empty() {
        out.push_str("\n\nAcceptance criteria:\n");
        for criterion in &task.acceptance {
            out.push_str(&format!("- {criterion}\n"));
        }
    }
    if let Some(handoff) = handoff.filter(|text| !text.trim().is_empty()) {
        out.push_str("\n\n");
        out.push_str(handoff.trim());
    }
    if !task.write_scopes.is_empty() {
        out.push_str(&format!(
            "\nYou may write: {}.\n",
            task.write_scopes.join(", ")
        ));
    }
    match wake_reason {
        Some(reason) => out.push_str(&format!(
            "\nYou are resuming: {reason}. The repository may have changed since you last \
             looked, so re-read anything you are about to rely on.\n"
        )),
        None => out.push_str("\nStart now. Finish with a report that stands alone.\n"),
    }
    out
}

/// The tool names a worker attempt may use.
pub fn worker_tool_names() -> Vec<String> {
    let available: Vec<&str> = tools::tools()
        .iter()
        .map(|spec| spec.name.as_ref())
        .collect();
    tools::worker_tools(&available)
        .into_iter()
        .map(str::to_string)
        .collect()
}

/// Runs one attempt against a task and returns its outcome.
///
/// The caller has already decided that this attempt may start (the scheduler's
/// `Start`). This function owns everything after that: the session, the rules, the
/// turn, the clip, and the attempt row.
#[allow(clippy::too_many_arguments)]
pub async fn run_attempt(
    client: &reqwest::Client,
    store: &mut Store,
    run_id: &str,
    project_root: &str,
    task: &SwarmTask,
    worker_id: &str,
    attempt_id: &str,
    wake_reason: Option<&str>,
    handoff: Option<&str>,
    limits: &Limits,
    observer: &mut dyn ChatObserver,
    cancel: &chat::CancelToken,
) -> Result<AttemptOutcome> {
    let capability = task
        .capability
        .parse::<crate::Capability>()
        .with_context(|| format!("task {} names capability {:?}", task.id, task.capability))?;
    // One compile, two surfaces. A failure here is a plan the validator should have
    // refused; the attempt fails rather than running with an unset scope.
    let compiled = compile(
        capability,
        &task.write_scopes,
        std::path::Path::new(project_root),
    )
    .map_err(|error| anyhow::anyhow!("task {}: {error}", task.id))?;
    let run = store.get_run(run_id)?.context("missing worker run")?;
    // Row only: an attempt can start while the orchestrator's own turn is still
    // running, and `load_session` would repair that live transcript (see
    // `Store::load_session_row`).
    let parent = store.load_session_row(&run.orchestrator_session_id)?;
    let parent_policy = Policy::new().with_rules(parent.permissions.clone());
    let available = worker_tool_names();
    let worker = store
        .get_worker(worker_id)?
        .ok_or_else(|| anyhow::anyhow!("worker {worker_id} does not exist"))?;

    // Resolved once per attempt, not only when the session is created: a reused
    // worker must still be bound by the agent its task names, and the key belongs to
    // the provider the row records.
    let host = worker_host().unwrap_or(&NoWorkerHost);
    let target = host
        .resolve(&WorkerSpec {
            run_id: run_id.to_string(),
            project_root: project_root.to_string(),
            role: worker.role.clone(),
            agent: worker.agent.clone(),
            provider: worker.provider.clone(),
            model: worker.model.clone(),
            session_id: worker.session_id.clone(),
        })
        .map_err(|error| anyhow::anyhow!("resolving the worker's endpoint: {error}"))?;
    // The profile a task names is bounded by the orchestrator's denies, exactly as a
    // delegated sub-agent's is; an unnamed task keeps the capability rules alone.
    let agent_rules = if target.permissions.is_empty() {
        Vec::new()
    } else {
        permissions::bounded_rules(&parent.permissions, &target.permissions, project_root)
    };
    let (rules, tool_names) = attempt_policy(
        capability,
        compiled.rules(),
        &agent_rules,
        &parent_policy,
        &available,
    );
    let mounts = compiled.mounts();

    // The session is created once per role and reused: `set_worker_session` refuses a
    // second binding, so the reuse is the only path after the first attempt.
    let session_id = if worker.session_id.is_empty() {
        let prompt = format!(
            "{WORKER_PROMPT}\n\n# You are\n\nRole: {}\nProject root: {project_root}\n{}",
            worker.role,
            if target.persona.trim().is_empty() {
                String::new()
            } else {
                format!("\n{}", target.persona.trim())
            }
        );
        let options = SessionOptions {
            max_output_tokens: Some(limits.max_output_tokens_per_attempt),
            ..SessionOptions::default()
        };
        let session = store
            .create_session(store::NewSession {
                provider: &target.provider,
                base_url: &target.base_url,
                model: &target.model,
                dialect: &target.dialect,
                cwd: project_root,
                system_prompt: &prompt,
                options_json: &options.to_json(),
                context_window: 0,
                // Written on the row because an empty list means *unrestricted* to
                // `chat::run_turn`; a worker that means to be bounded must carry its
                // rules on the session, not merely hold them here.
                permissions: &rules,
                // The worker's session names its orchestrator as parent, so the
                // note bus, the `/sessions` picker and the mailbox all see the run
                // the worker belongs to. Without it a worker's `mailbox_send`
                // resolved to no run at all and every report was lost.
                parent_id: &run.orchestrator_session_id,
                agent: &format!("swarm-worker:{}", worker.role),
            })
            .context("creating the worker's session")?;
        store.set_worker_session(worker_id, &session.id)?;
        session.id
    } else {
        worker.session_id
    };

    // Replace both surfaces before building history, even for an empty grant set.
    store
        .update_permissions(&session_id, &rules)
        .context("replacing the worker's rules for this attempt")?;
    store
        .update_sandbox_grants(&session_id, &mounts)
        .context("replacing the worker's sandbox grants for this attempt")?;
    let loaded = store.load_session(&session_id)?;
    let mut session = loaded.session;
    let (mut history, mut next_seq) = chat::history_from_session(
        &session,
        &loaded.messages,
        &chat::PromptParts {
            launch_dir: project_root,
            global_instructions: &target.global_instructions,
            memory: "",
            handoff: "",
        },
    )
    .context("building the worker's history")?;

    // Every attempt is one new user message: the task, or the wake reason that
    // resumed it. Persisted first, so a crash leaves a transcript that matches what
    // the model saw. `first_seq` marks where this attempt's messages begin, so the
    // answer below is taken from this attempt only — a reused worker's session may
    // already hold an earlier task's assistant message, which must not be mistaken
    // for this one's report.
    let first_seq = next_seq;
    let message = task_message(task, wake_reason, handoff);
    store
        .append_message(&session.id, next_seq, &store::NewMessage::user(&message))
        .context("recording the worker's task message")?;
    history.push(ChatMessage::new(chat_protocol::Role::USER, message));
    next_seq += 1;

    store
        .set_attempt_session(attempt_id, &session.id)
        .context("recording the attempt's session")?;

    let mut options = SessionOptions::from_json(&session.options_json);
    options.max_output_tokens = Some(limits.max_output_tokens_per_attempt);

    let mut deny = permissions::DenyApprover;
    let report = chat::run_turn_with(
        client,
        &mut session,
        &target.api_key,
        &options,
        &mut history,
        &mut next_seq,
        store,
        observer,
        &mut deny,
        &tool_names,
        cancel,
        None,
    )
    .await;

    let (steps_note, cancelled, failure) = match &report {
        Ok(report) => (
            report.steps,
            report.cancelled,
            report.failure.clone().filter(|_| !report.cancelled),
        ),
        Err(error) => (0, false, Some(format!("{error:#}"))),
    };
    let _ = steps_note;

    // The answer is the last assistant message of this attempt, read from the store
    // so a resumed session's older answer cannot be mistaken for this one. Only
    // messages at or after this attempt's first message count: a reused worker's
    // session holds earlier tasks' answers, and those must not leak into this report.
    let answer = store
        .load_session(&session.id)?
        .messages
        .into_iter()
        .filter(|message| message.seq >= first_seq)
        .rev()
        .find(|message| message.role == "assistant")
        .and_then(|message| message.content)
        .unwrap_or_default();
    let output_chars = answer.chars().count() as i64;
    let (report_text, clipped) = clip_report(&answer, limits.max_report_chars);

    let (status, reason) = if cancelled {
        (
            AttemptStatus::Cancelled,
            "the run was cancelled".to_string(),
        )
    } else {
        match failure {
            Some(failure) => (AttemptStatus::Failed, failure),
            None => (AttemptStatus::Completed, String::new()),
        }
    };
    store.set_worker_cursor(worker_id, 0)?;
    store.finish_attempt(attempt_id, status, &reason, output_chars, &[])?;

    Ok(AttemptOutcome {
        report: if clipped { report_text } else { answer },
        output_chars,
        status,
        reason,
    })
}

/// The worker's report channel.
///
/// This is not a capability a profile or a parent grant: the run gives every worker
/// one way to report, and a profile that had to repeat it would silently break the
/// channel for every persona that forgot (`code-reviewer.json` did). An explicit
/// `deny` still wins, because the profile's rules are read first.
const RUN_CHANNEL_TOOLS: &[&str] = &["mailbox_send"];

/// The session rules and offered tools for one attempt.
///
/// Without a named agent this is the capability's compile output, narrowed by the
/// tools this build can offer and by the orchestrator's rules — the historical
/// behaviour. An agent replaces the *read surface* with its own profile, because
/// that profile is the policy a user wrote for the task and `bounded_rules` has
/// already put the orchestrator's denies in front of it. The capability still
/// decides which tools are offered, and a write or no-tool capability keeps the
/// compiled rules: a write scope and an agent's allow-list cannot both be honoured
/// by concatenation, so that combination stays fail-closed.
///
/// The orchestrator's tool rules narrow by **denying**, not by asking. A worker has
/// no approver, so an `ask` could never be honoured; `bounded_rules` reads a
/// delegated child's gate the same way, carrying only its denies. The capability's
/// own `deny_tool("*")` tail still refuses anything it does not name.
pub(crate) fn attempt_policy(
    capability: Capability,
    compiled: Vec<Rule>,
    agent: &[Rule],
    parent: &Policy,
    available: &[String],
) -> (Vec<Rule>, Vec<String>) {
    let agent = match capability {
        Capability::RepoReadonly | Capability::WebReadonly => agent,
        Capability::RepoWrite | Capability::NoTools => &[],
    };
    let agent_policy = Policy::new().with_rules(agent.to_vec());
    let mut rules = compiled;
    let mut offered = Vec::new();
    // Capability tool allows name individual tools. Remove unavailable ones from the
    // session as well as the offer; the trailing wildcard refuses forced calls.
    rules.retain(|rule| {
        if rule.kind != ActionKind::Tool || !rule.is_allow() {
            return true;
        }
        let name = &rule.pattern;
        // Only a refusal removes a tool. The orchestrator's default profile says
        // `ask_tool("*")` for everything it never named, and reading that as a
        // refusal stripped `mailbox_send` from every worker. An error stays
        // fail-closed.
        let parent_refuses = !matches!(
            parent.allows(&Action::tool(name)),
            Ok(Verdict::Allowed | Verdict::Ask)
        );
        // A tool the agent does not mention is left to the capability; only a rule it
        // states can narrow the offer.
        let agent_allows = agent.is_empty()
            || matches!(
                agent_policy.allows(&Action::tool(name)),
                Ok(Verdict::Allowed)
            );
        if available.contains(name) && !parent_refuses && agent_allows {
            offered.push(name.clone());
            true
        } else {
            false
        }
    });
    if !agent.is_empty() {
        // `Tool` is allowed when no rule matches, so the profile needs its own tail.
        let mut profile = agent.to_vec();
        // A profile narrows the capability; it does not own the run channel. Re-add
        // it behind the profile's rules, so an explicit deny there still wins.
        for name in RUN_CHANNEL_TOOLS {
            if offered.iter().any(|offered| offered == name) {
                profile.push(Rule::allow_tool(*name));
            }
        }
        profile.push(Rule::deny_tool("*"));
        rules = profile;
    }
    (rules, offered)
}

/// Clips a report to the orchestrator's budget, announcing the clip in the text.
///
/// A silent clip is the failure this exists to prevent: the leader cannot tell a
/// short answer from a truncated one, and either way it is the numbers it acts on.
fn clip_report(answer: &str, max: usize) -> (String, bool) {
    if answer.chars().count() <= max {
        return (answer.to_string(), false);
    }
    let mut clipped: String = answer.chars().take(max).collect();
    clipped.push_str(&format!(
        "\n\n[report clipped: {} of {} characters kept]",
        max,
        answer.chars().count()
    ));
    (clipped, true)
}
