//! Running scheduled jobs: the one implementation of "execute this job", shared by
//! `--run-schedules` and `/schedule run`.
//!
//! It lives in `repl` rather than in the binary because both front ends need it —
//! `chat-tui` depends on `repl` — and because a second copy is how the two paths
//! would drift apart: one of them would eventually forget to put the job's rule set
//! on the session it creates, and an unattended `apply` job would run unrestricted.
//!
//! The safety property is structural, not a prompt instruction:
//!
//! * a `propose` job never runs a turn with tools. It sends one tool-less request,
//!   and whatever the model says is stored as a proposal in `schedule_runs` —
//!   never applied to the working tree. Instructions can be argued with by a model;
//!   a missing `tools` field cannot.
//! * an `apply` job runs a normal tool-calling turn, which is why the store refuses
//!   to create one without an explicit permission rule set and why
//!   [`session_permissions`] returns an error rather than an empty list when those
//!   stored rules no longer parse. An empty list means *unrestricted* to
//!   `chat::run_turn`.

use anyhow::{Context, Result};
use reqwest::Client;
use store::{Kind, Mode, Schedule, Store};

/// Summary of what one scheduled run did, for logging and for the run row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOutcome {
    pub status: &'static str,
    pub summary: String,
    pub proposal: String,
}

/// A scheduled job together with the client and key its run needs.
///
/// The job's own methods need a model request, the store that records the run,
/// and the session it creates, so those travel with it instead of being passed
/// beside it on every call.
pub struct ScheduleRun<'a> {
    pub schedule: &'a Schedule,
    pub client: &'a Client,
    pub store: &'a mut Store,
    pub api_key: &'a str,
}

impl<'a> ScheduleRun<'a> {
    /// The directory the job works in, falling back to the harness launch dir.
    fn project_dir(&self) -> String {
        if self.schedule.cwd.trim().is_empty() {
            chat::launch_dir()
        } else {
            self.schedule.cwd.clone()
        }
    }

    /// The job's own session: the transcript a run leaves behind and the rules it
    /// enforces.
    ///
    /// The job's rule set is copied onto the session, which is what actually
    /// enforces it: `chat::run_turn` builds its `Policy` from `session.permissions`,
    /// and — the trap — an **empty** rule list makes it `Policy::allow_all()`.
    /// Creating the session with `permissions: &[]` would therefore run an `apply`
    /// job completely unrestricted, with the rule set stored but never consulted,
    /// which is worse than having no rule flag at all because it implies a safety
    /// that is not there.
    fn ensure_session(&mut self) -> Result<store::Session> {
        let cwd = self.project_dir();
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
            self.schedule.name
        );
        // Re-parse the stored rules here rather than trusting them to be valid: if
        // the stored text ever failed to parse, silently falling back to an empty
        // list would hand the job unrestricted access.
        let permissions = self.session_permissions().with_context(|| {
            format!(
                "schedule '{}' has an unreadable rule set; refusing to run it. Fix the rules \
                 or switch it to 'propose' mode",
                self.schedule.name
            )
        })?;

        let options = chat::SessionOptions::default();
        // A scheduled job has no session to inherit from, and `active.json` records
        // only a provider, a URL and a model. The dialect is therefore resolved from
        // whatever the credentials file says about that provider, falling back to the
        // URL — the same rule every other new session follows, so an unattended job
        // is not the one path that speaks the wrong protocol.
        let dialect = app::config::load_config()
            .ok()
            .and_then(|config| {
                config
                    .get(&active.provider)
                    .map(|provider| provider.dialect())
            })
            .unwrap_or_else(|| chat::Dialect::infer(&active.base_url));
        self.store
            .create_session(store::NewSession {
                provider: &active.provider,
                base_url: &active.base_url,
                model: &active.model,
                dialect: dialect.as_str(),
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
    /// Split out from [`ensure_session`] because that reads `$HOME`, while this
    /// decision — the one that actually determines whether an unattended job is
    /// restricted — is pure and has to be testable.
    ///
    /// An `apply` job's rules are returned for the session to enforce. A `propose`
    /// job never reaches a tool, so it returns an empty list: harmless, and it
    /// keeps the "no tools" guarantee from depending on the policy being right.
    pub fn session_permissions(&self) -> Result<Vec<permissions::Rule>> {
        match self.schedule.mode {
            Mode::Propose => Ok(Vec::new()),
            Mode::Apply => store::validate_rules(&self.schedule.rules_json),
        }
    }

    /// Records the tokens a one-shot request cost, attributed to the session the
    /// job created — the one a human would `--resume` to see the run.
    fn record_usage(
        &mut self,
        session: &store::Session,
        usage: Option<chat::TokenUsage>,
    ) -> Result<()> {
        if let Some(usage) = usage.filter(|usage| usage.is_reported()) {
            self.store.record_usage(
                &session.id,
                store::RequestKind::Schedule,
                &session.model,
                usage.input,
                usage.output,
            )?;
        }
        Ok(())
    }

    /// `dream` jobs ignore the mode: the pass only writes curated memory, never the
    /// working tree, so there is nothing to propose.
    async fn run_dream_job(&mut self, session_id: &mut Option<String>) -> Result<RunOutcome> {
        let session = self.ensure_session()?;
        *session_id = Some(session.id.clone());
        let mut observer = SilentObserver;
        let mut usage = None;
        let report = app::dream::run_dream(
            self.client,
            &session,
            self.api_key,
            self.store,
            &self.project_dir(),
            store::SETTLE_HOURS,
            &mut observer,
            &mut usage,
        )
        .await?;
        self.record_usage(&session, usage)?;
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
    async fn propose(&mut self, session_id: &mut Option<String>) -> Result<RunOutcome> {
        let session = self.ensure_session()?;
        *session_id = Some(session.id.clone());
        // `complete_responses` sends `{model, input, stream}` and no `tools`
        // field at all, so this run cannot execute anything even if asked.
        let mut usage = None;
        let input = format!(
            "You are running as an unattended scheduled job named '{}'. This run may only \
             PROPOSE changes; nothing you write is applied automatically.\n\n\
             Task:\n{}\n\n\
             Inspect the project with the tool results included in this prompt if any, and \
             reply with a concise proposal: what you would change and why, with the exact \
             edits or commands a human should run. Do not claim anything was executed.",
            self.schedule.name, self.schedule.task
        );
        let reply =
            chat::complete_responses(self.client, &session, self.api_key, &input, &mut usage)
                .await
                .context("requesting the proposal")?;
        // The run's tokens are part of what an unattended job costs, so they go in
        // the same table as a conversational turn.
        self.record_usage(&session, usage)?;
        let proposal = reply.trim().to_string();
        if proposal.is_empty() {
            anyhow::bail!("the model returned an empty proposal");
        }
        Ok(RunOutcome {
            status: "proposed",
            summary: format!("proposed changes for '{}'", self.schedule.name),
            proposal,
        })
    }

    /// Full run with tools. Only reachable when the job carries explicit rules,
    /// which the store enforces at creation.
    ///
    /// The job's **task** is the user message of the turn, and it is appended and
    /// stored exactly as an interactive prompt would be. That is not incidental:
    /// the first version put the name and a "work only on the task given"
    /// instruction in the system prompt and then ran the turn with no user message
    /// at all, so the model was never told what the job was and the run recorded
    /// no request. An unattended job that cannot see its own task is not a job.
    async fn apply(&mut self, session_id: &mut Option<String>) -> Result<RunOutcome> {
        let mut session = self.ensure_session()?;
        *session_id = Some(session.id.clone());
        let global_instructions = app::read_system_instructions();
        let mut history = chat::initial_history(
            &session,
            &chat::PromptParts {
                launch_dir: &self.project_dir(),
                global_instructions: &global_instructions,
                memory: "",
                // A scheduled run is unattended: handing it the *interactive*
                // session's work-in-progress would let a background job act on
                // half-finished work.
                handoff: "",
            },
        );
        let mut next_seq = 1;
        let mut observer = SilentObserver;
        // An unattended run cannot answer an `ask`: fail closed.
        let mut approver = permissions::DenyApprover;
        // A scheduled turn is unattended even when launched from an interactive
        // `/schedule run`: force foreground mode so crafted model arguments cannot
        // start background sub-agents.
        chat::with_turn_mode(
            chat::TurnMode::foreground(),
            crate::submit_turn(
                self.client,
                &mut session,
                self.api_key,
                &chat::SessionOptions::default(),
                &mut history,
                &mut next_seq,
                self.store,
                self.schedule.task.trim(),
                &mut observer,
                &mut approver,
                &chat::Steering::default(),
                &chat::CancelToken::default(),
            ),
        )
        .await
        .context("running the scheduled turn")?;
        Ok(RunOutcome {
            status: "ok",
            summary: format!("applied '{}'", self.schedule.name),
            proposal: String::new(),
        })
    }

    /// Execute this job, recording the run row and moving the clock.
    ///
    /// Returns the outcome that was recorded. Errors are returned *and* the run row
    /// is finished as `failed`, so a human reading the log never sees a run stuck
    /// as `running` unless the process actually died. `manual` says whether this
    /// was `/schedule run` rather than a due job: a manual run records itself but
    /// leaves the job's clock alone, so pressing the button cannot shift the
    /// schedule.
    pub async fn run(&mut self, manual: bool) -> Result<RunOutcome> {
        let run_id = self.store.start_run(&self.schedule.id)?;

        // The session id is published the moment the session exists, not when the
        // job succeeds: a run that fails half-way is exactly when a human wants to
        // read the transcript, so the failure path must be able to record it too.
        let mut session_id: Option<String> = None;
        let result = match self.schedule.kind {
            Kind::Dream => self.run_dream_job(&mut session_id).await,
            Kind::Task if app::mentions::swarm_god_goal(&self.schedule.task).is_some() => Err(
                anyhow::anyhow!("`@swarm-god` requires an interactive session"),
            ),
            Kind::Task => match self.schedule.mode {
                Mode::Propose => self.propose(&mut session_id).await,
                Mode::Apply => self.apply(&mut session_id).await,
            },
        };

        let outcome = match result {
            Ok(outcome) => outcome,
            Err(error) => {
                let message = format!("{:#}", error);
                // Record the failure before returning it, so the log is complete.
                self.store
                    .finish_run(&run_id, "failed", "", &message, "", session_id.as_deref())
                    .context("recording a failed run")?;
                if !manual {
                    self.store.advance_schedule(&self.schedule.id)?;
                }
                return Err(error);
            }
        };

        self.store.finish_run(
            &run_id,
            outcome.status,
            &outcome.summary,
            "",
            &outcome.proposal,
            session_id.as_deref(),
        )?;
        if !manual {
            self.store.advance_schedule(&self.schedule.id)?;
        }
        Ok(outcome)
    }
}

/// Execute one job.
///
/// Returns the outcome that was recorded. Errors are returned *and* the run row is
/// finished as `failed`, so a human reading the log never sees a run stuck as
/// `running` unless the process actually died. `manual` says whether this was
/// `/schedule run` rather than a due job: a manual run records itself but leaves
/// the job's clock alone, so pressing the button cannot shift the schedule.
pub async fn run_schedule(
    client: &Client,
    store: &mut Store,
    schedule: &Schedule,
    api_key: &str,
) -> Result<RunOutcome> {
    run_schedule_with(client, store, schedule, api_key, false).await
}

/// [`run_schedule`], saying whether this was a manual run.
pub async fn run_schedule_with(
    client: &Client,
    store: &mut Store,
    schedule: &Schedule,
    api_key: &str,
    manual: bool,
) -> Result<RunOutcome> {
    ScheduleRun {
        schedule,
        client,
        store,
        api_key,
    }
    .run(manual)
    .await
}

/// Run every job that is due, as an external scheduler would.
///
/// Returns the pairs rather than printing: the binary prints them for
/// `--run-schedules`, and a test can read them. `client` and `api_key` are resolved
/// by the caller, because only the front end knows which provider it is using.
pub async fn run_due_schedules(
    client: &Client,
    store: &mut Store,
    api_key: &str,
) -> Result<Vec<(Schedule, Result<RunOutcome>)>> {
    let now = store.now_iso()?;
    let due = store.due_schedules(&now)?;
    let mut outcomes = Vec::new();
    for schedule in due {
        let outcome = run_schedule(client, store, &schedule, api_key).await;
        outcomes.push((schedule, outcome));
    }
    Ok(outcomes)
}

/// The rule set a job's session must carry.
///
/// Split out from [`ScheduleRun::ensure_session`] because that reads `$HOME`, while
/// this decision — the one that actually determines whether an unattended job is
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

/// Scheduled runs have nobody watching stdout, so observer output is dropped; the
/// record goes to `schedule_runs`.
struct SilentObserver;

impl chat::ChatObserver for SilentObserver {}

/// What `/schedule` needs the caller to do next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Everything is done; these are the lines to show.
    Lines(Vec<String>),
    /// The job to run. It needs a model request, so the caller — which owns the
    /// client — performs it with [`run_named`].
    Run(String),
}

/// The part of `/schedule` that needs no model request.
///
/// Split from [`run_named`] so that everything except `run` works in a front end
/// with no client at hand, and so the mutating verbs (add/remove/enable/disable)
/// have exactly one implementation for the REPL and the TUI.
pub fn handle(
    store: &Store,
    action: &commands::ScheduleAction,
    launch_dir: &str,
) -> Result<Action> {
    use commands::ScheduleAction as A;
    let lines = match action {
        A::List => app::schedule::report_lines(store)?,
        A::Add {
            name,
            mode,
            every_minutes,
            task,
            rules_path,
        } => {
            // The rules file is read here rather than in `commands`, which owns no
            // filesystem policy, and re-serialized so a typo cannot store a rule
            // set that fails to apply at run time.
            let rules_json = match rules_path {
                Some(path) => Some(app::schedule::load_rule_file(path)?),
                None => None,
            };
            let created = app::schedule::create(
                store,
                &app::schedule::NewJob {
                    name,
                    task: task.as_deref(),
                    mode: mode.as_deref(),
                    every_minutes: *every_minutes,
                    rules_json: rules_json.as_deref(),
                    cwd: launch_dir,
                },
            )?;
            app::schedule::created_lines(&created)
        }
        A::Remove(name) => {
            let schedule = app::schedule::find(store, name)?;
            store.delete_schedule(&schedule.id)?;
            vec![format!(
                "Deleted schedule '{}' and its run history.",
                schedule.name
            )]
        }
        A::Enable(name) => {
            let schedule = app::schedule::find(store, name)?;
            store.set_schedule_enabled(&schedule.id, true)?;
            vec![format!("Enabled schedule '{}'.", schedule.name)]
        }
        A::Disable(name) => {
            let schedule = app::schedule::find(store, name)?;
            store.set_schedule_enabled(&schedule.id, false)?;
            vec![format!(
                "Disabled schedule '{}'. Its history is kept; /schedule enable {} restores it.",
                schedule.name, schedule.name
            )]
        }
        A::Log { name, limit } => {
            let schedule = app::schedule::find(store, name)?;
            app::schedule::log_lines(store, &schedule, *limit)?
        }
        A::Run(name) => return Ok(Action::Run(name.clone())),
        A::Unknown(message) => anyhow::bail!("{message}"),
    };
    Ok(Action::Lines(lines))
}

/// Run one job now, whether or not it is due, and describe what happened.
///
/// This is `/schedule run <name>`, and it is the day-one reason the command
/// exists: without it the only way to see whether a job works is to wait for its
/// interval, which for a daily job is a day. It does *not* gate on `enabled` —
/// running a disabled job deliberately is a normal thing to want — but it does not
/// change the job's clock, so a manual run cannot make the scheduled one skip.
///
/// The outcome is recorded exactly as a scheduled run's would be, so
/// `/schedule log` never has to distinguish the two.
pub async fn run_named(
    client: &Client,
    store: &mut Store,
    name: &str,
    api_key: &str,
) -> Result<Vec<String>> {
    let schedule = app::schedule::find(store, name)?;
    // A job whose stored rules no longer parse must fail before the request, not
    // half-way through a run: `run_schedule` would otherwise record the failure and
    // leave an `apply` job looking as if it had merely crashed.
    if schedule.mode == Mode::Apply {
        session_permissions(&schedule).with_context(|| {
            format!(
                "schedule '{}' has an unreadable rule set; refusing to run it",
                schedule.name
            )
        })?;
    }
    let outcome = run_schedule_with(client, store, &schedule, api_key, true).await?;
    let mut lines = vec![format!("{}: {}", schedule.name, outcome.summary)];
    if !outcome.proposal.is_empty() {
        lines.push("Proposal (nothing was applied):".to_string());
        lines.extend(outcome.proposal.lines().map(|line| format!("  {line}")));
    }
    Ok(lines)
}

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

#[cfg(test)]
#[path = "../test/schedule.rs"]
mod tests;
