//! Running scheduled jobs, with the safety property enforced in code and not only
//! in the database.
//!
//! The design rule: a `propose` job never runs a turn with tools. It sends one
//! tool-less request, and whatever the model says is stored as a proposal in the
//! `schedule_runs` table — never applied to the working tree. That is a structural
//! guarantee, not a prompt instruction: instructions can be argued with by a model,
//! a missing `tools` field cannot.
//!
//! `apply` jobs run a normal tool-calling turn, which is why the store refuses to
//! create one without an explicit permission rule set.

use anyhow::{Context, Result};
use store::{Kind, Mode, Schedule, Store};

/// Summary of what one scheduled run did, for logging and for the run row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOutcome {
    pub status: &'static str,
    pub summary: String,
    pub proposal: String,
}

/// Execute one due job.
///
/// Returns the outcome that was recorded. Errors are returned *and* the run row is
/// finished as `failed`, so a human reading the log never sees a run stuck as
/// `running` unless the process actually died.
pub async fn run_schedule(
    client: &reqwest::Client,
    store: &mut Store,
    schedule: &Schedule,
    api_key: &str,
) -> Result<RunOutcome> {
    let run_id = store.start_run(&schedule.id)?;

    let result = match schedule.kind {
        Kind::Dream => run_dream_job(client, store, schedule, api_key).await,
        Kind::Task => match schedule.mode {
            Mode::Propose => propose(client, store, schedule, api_key).await,
            Mode::Apply => apply(client, store, schedule, api_key).await,
        },
    };

    let outcome = match result {
        Ok(outcome) => outcome,
        Err(error) => {
            let message = format!("{:#}", error);
            // Record the failure before returning it, so the log is complete.
            store
                .finish_run(&run_id, "failed", "", &message, "", None)
                .context("recording a failed run")?;
            store.advance_schedule(&schedule.id)?;
            return Err(error);
        }
    };

    store.finish_run(
        &run_id,
        outcome.status,
        &outcome.summary,
        "",
        &outcome.proposal,
        None,
    )?;
    store.advance_schedule(&schedule.id)?;
    Ok(outcome)
}

/// `dream` jobs ignore the mode: the pass only writes curated memory, never the
/// working tree, so there is nothing to propose.
async fn run_dream_job(
    client: &reqwest::Client,
    store: &mut Store,
    schedule: &Schedule,
    api_key: &str,
) -> Result<RunOutcome> {
    let session = ensure_session(store, schedule)?;
    let project = project_dir(schedule);
    let mut observer = SilentObserver;
    let report = app::dream::run_dream(
        client,
        &session,
        api_key,
        store,
        &project,
        store::SETTLE_HOURS,
        &mut observer,
    )
    .await?;
    Ok(RunOutcome {
        status: "ok",
        summary: format!(
            "curated {} note(s): {} promoted, {} merged, {} discarded",
            report.considered, report.promoted, report.merged, report.discarded
        ),
        proposal: if report.failed.is_empty() {
            String::new()
        } else {
            report.failed.join("\n")
        },
    })
}

/// Propose-only run: one tool-less request, output stored as a proposal.
async fn propose(
    client: &reqwest::Client,
    store: &mut Store,
    schedule: &Schedule,
    api_key: &str,
) -> Result<RunOutcome> {
    let session = ensure_session(store, schedule)?;
    // `complete_responses` sends `{model, input, max_output_tokens}` and no `tools`
    // field at all, so this run cannot execute anything even if asked to.
    let input = format!(
        "You are running as an unattended scheduled job named '{}'. This run may only \
         PROPOSE changes; nothing you write is applied automatically.\n\n\
         Task:\n{}\n\n\
         Inspect the project with the tool results included in this prompt if any, and \
         reply with a concise proposal: what you would change and why, with the exact \
         edits or commands a human should run. Do not claim anything was executed.",
        schedule.name,
        schedule.task
    );
    let reply = chat::complete_responses(client, &session, api_key, &input)
        .await
        .context("requesting the proposal")?;
    let proposal = reply.trim().to_string();
    if proposal.is_empty() {
        anyhow::bail!("the model returned an empty proposal");
    }
    Ok(RunOutcome {
        status: "proposed",
        summary: format!("proposed changes for '{}'", schedule.name),
        proposal,
    })
}

/// Full run with tools. Only reachable when the job carries explicit rules, which
/// the store enforces at creation.
async fn apply(
    client: &reqwest::Client,
    store: &mut Store,
    schedule: &Schedule,
    api_key: &str,
) -> Result<RunOutcome> {
    let mut session = ensure_session(store, schedule)?;
    let mut history = chat::initial_history(
        &session,
        &chat::PromptParts {
            launch_dir: &project_dir(schedule),
            memory: "",
            // A scheduled run is unattended: handing it the *interactive* session's
            // work-in-progress would let a background job act on half-finished work.
            handoff: "",
        },
    );
    let mut next_seq = 1;
    let mut observer = SilentObserver;
    // An unattended run cannot answer an `ask`: fail closed.
    let mut approver = permissions::DenyApprover;
    chat::run_turn(
        client,
        &mut session,
        api_key,
        &chat::SessionOptions::default(),
        &mut history,
        &mut next_seq,
        store,
        &mut observer,
        &mut approver,
        &chat::Steering::default(),
        &chat::CancelToken::default(),
    )
    .await
    .context("running the scheduled turn")?;
    Ok(RunOutcome {
        status: "ok",
        summary: format!("applied '{}'", schedule.name),
        proposal: String::new(),
    })
}

/// A schedule stores its own session so runs have a transcript to look at, and so
/// `--resume` can reopen the last one.
///
/// The job's rule set is copied onto the session, which is what actually enforces
/// it: `chat::run_turn` builds its `Policy` from `session.permissions`, and — the
/// trap — an **empty** rule list makes it `Policy::allow_all()`. Creating the
/// session with `permissions: &[]` would therefore run an `apply` job completely
/// unrestricted, with the rule set stored but never consulted, which is worse than
/// having no rule flag at all because it implies a safety that is not there.
fn ensure_session(store: &mut Store, schedule: &Schedule) -> Result<store::Session> {
    let cwd = project_dir(schedule);
    let active = app::config::load_active()
        .map_err(|error| anyhow::anyhow!("reading the last-used model: {error}"))?
        .ok_or_else(|| {
            anyhow::anyhow!(
                "no last-used model is recorded; run the harness once interactively first"
            )
        })?;
    let prompt = format!(
        "You are an unattended scheduled job ('{}'). Work only on the task given, \
         and report what you did concisely.",
        schedule.name
    );
    // Re-parse the stored rules here rather than trusting them to be valid: if the
    // stored text ever failed to parse, silently falling back to an empty list would
    // hand the job unrestricted access.
    let permissions = session_permissions(schedule).with_context(|| {
        format!(
            "schedule '{}' has an unreadable rule set; refusing to run it. Fix the rules \
             or switch it to 'propose' mode",
            schedule.name
        )
    })?;

    let options = chat::SessionOptions::default();
    store
        .create_session(store::NewSession {
            provider: &active.provider,
            base_url: &active.base_url,
            model: &active.model,
            cwd: &cwd,
            system_prompt: &prompt,
            options_json: &options.to_json(),
            context_window: 0,
            permissions: &permissions,
            ..store::NewSession::default()
        })
        .context("creating the scheduled run's session")
}

/// The rule set a job's session must carry.
///
/// Split out from [`ensure_session`] because that function reads `$HOME`, while this
/// decision — the one that actually determines whether an unattended job is
/// restricted — is pure and has to be testable.
///
/// An `apply` job's rules are returned for the session to enforce. A `propose` job
/// never reaches a tool, so it returns an empty list: harmless, and it keeps the
/// "no tools" guarantee from depending on the policy being right.
pub fn session_permissions(schedule: &Schedule) -> Result<Vec<permissions::Rule>> {
    match schedule.mode {
        Mode::Propose => Ok(Vec::new()),
        Mode::Apply => store::validate_rules(&schedule.rules_json),
    }
}

/// A job's directory, falling back to the harness launch directory.
fn project_dir(schedule: &Schedule) -> String {
    if schedule.cwd.trim().is_empty() {
        chat::launch_dir()
    } else {
        schedule.cwd.clone()
    }
}

/// Scheduled runs have nobody watching stdout, so observer output is dropped; the
/// record goes to `schedule_runs`.
struct SilentObserver;

impl chat::ChatObserver for SilentObserver {}

/// Report the due jobs and what they did, for `--run-schedules`.
pub fn summarize(outcomes: &[(Schedule, Result<RunOutcome>)]) -> Vec<String> {
    let mut lines = Vec::new();
    if outcomes.is_empty() {
        lines.push("No scheduled job is due.".to_string());
        return lines;
    }
    for (schedule, outcome) in outcomes {
        match outcome {
            Ok(outcome) => lines.push(format!("{}: {}", schedule.name, outcome.summary)),
            Err(error) => lines.push(format!("{}: failed — {:#}", schedule.name, error)),
        }
    }
    lines
}