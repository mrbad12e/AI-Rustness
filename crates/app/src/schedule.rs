//! The user-facing side of scheduled jobs: creating one, and reading the record
//! of what they did.
//!
//! The two front ends and the `--schedule*` flags all need the same answers to the
//! same questions — what is the first run, is this job safe to run unattended, what
//! happened the last three times — so the formatting and the creation rules live
//! here rather than in either caller. `--schedules` printing one shape and
//! `/schedule list` another is the bug this module exists to prevent: a schedule
//! that looks safe in one place and unsafe in the other is worse than no listing.
//!
//! Nothing here runs a job. Execution needs a chat client, a session, and an
//! approver, so it lives in `repl::schedule` where both front ends and the
//! `--run-schedules` flag can reach it.

use std::path::Path;

use anyhow::{Context, Result};
use store::{Mode, NewSchedule, Schedule, Store};

use crate::clip;

/// A job to create, as spelled by a command line or a slash command.
///
/// Every optional field is resolved here, not in the caller: the defaults are the
/// safe ones and they must be identical whichever front end asks, so `/schedule
/// add` and `--schedule-add` cannot disagree about what "no mode given" means.
#[derive(Debug, Clone)]
pub struct NewJob<'a> {
    pub name: &'a str,
    /// `None` means the built-in dream pass rather than a free-form task.
    pub task: Option<&'a str>,
    /// `propose` or `apply`; `None` is `propose`.
    pub mode: Option<&'a str>,
    /// Minutes between runs; `None` is daily.
    pub every_minutes: Option<i64>,
    /// The serialized rule set for an `apply` job, usually from
    /// [`load_rule_file`]. Ignored (with a warning) in `propose` mode.
    pub rules_json: Option<&'a str>,
    /// The directory the job belongs to.
    pub cwd: &'a str,
}

/// The job that was created, plus anything the user should be told.
///
/// Warnings are returned rather than printed so both front ends can render them in
/// their own way, and so a test can assert on them.
#[derive(Debug, Clone)]
pub struct Created {
    pub schedule: Schedule,
    pub warnings: Vec<String>,
}

/// Create a job, applying the conservative defaults.
///
/// An `apply` job is refused unless it carries a rule set. That is enforced again
/// in `store::add_schedule`, deliberately: this is the one check that decides
/// whether an unattended job may write to the repository, and duplicating it costs
/// nothing next to getting it wrong once.
pub fn create(store: &Store, job: &NewJob<'_>) -> Result<Created> {
    let mode = Mode::parse(job.mode.unwrap_or("propose"))?;
    let every_minutes = job.every_minutes.unwrap_or(24 * 60);
    let (kind, task) = match job.task {
        Some(task) => (store::Kind::Task, task.to_string()),
        None => (
            store::Kind::Dream,
            "Curate old notes into long-term memory.".to_string(),
        ),
    };
    let mut warnings = Vec::new();
    let rules_json = match (mode, job.rules_json) {
        (Mode::Apply, Some(rules)) => rules.to_string(),
        (Mode::Apply, None) => anyhow::bail!(
            "an 'apply' job needs an explicit rule set: it can change the working \
             tree with nobody watching, so it must say exactly what it may do. Pass \
             rules=<PATH> to /schedule add, or --schedule-rules <PATH> with \
             --schedule-add. Use mode 'propose' if you only want suggestions."
        ),
        (Mode::Propose, Some(_)) => {
            // Not an error: a job that cannot act has nothing to consult. Say so
            // rather than silently ignoring the file the user just named.
            warnings.push(
                "the rule set was ignored: a 'propose' job cannot act, so it has \
                 nothing to permit. Switch it to 'apply' to use those rules."
                    .to_string(),
            );
            "[]".to_string()
        }
        (Mode::Propose, None) => "[]".to_string(),
    };
    let schedule = store.add_schedule(&NewSchedule {
        name: job.name,
        task: &task,
        kind,
        mode,
        cwd: job.cwd,
        every_minutes,
        rules_json: &rules_json,
        first_run_in_minutes: 0,
    })?;
    Ok(Created { schedule, warnings })
}

/// What to tell the user after [`create`], in one place so `/schedule add` and
/// `--schedule-add` cannot describe the same job differently.
pub fn created_lines(created: &Created) -> Vec<String> {
    let schedule = &created.schedule;
    let mut lines = vec![format!(
        "Added schedule '{}' (mode {}, every {} min, first run {}).",
        schedule.name,
        schedule.mode.as_str(),
        schedule.every_minutes,
        schedule.next_run_at
    )];
    if !schedule.is_safe_unattended() {
        lines.push(format!(
            "warning: '{}' is in apply mode with no permission rules and will be \
             refused when it is due. Re-add it with rules=<PATH>.",
            schedule.name
        ));
    }
    lines.extend(created.warnings.iter().cloned());
    lines
}

/// Read and validate a permission rule set from a file.
///
/// Re-serializes the parsed rules instead of storing the file verbatim: that
/// guarantees the stored JSON deserializes back into the same `permissions::Rule`
/// values later, so a typo cannot create a job whose rules silently fail to apply
/// at run time — which would leave it running under the policy default, the exact
/// behaviour this check exists to prevent.
pub fn load_rule_file(path: &Path) -> Result<String> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading rules from {}", path.display()))?;
    let rules = store::validate_rules(&text).map_err(|error| {
        // The store's reason comes first — "a rule set with no allow rule" is more
        // actionable than any restatement of the format — and the shape hint
        // follows, because `"kind":"read"` is the mistake a hand-written file is
        // most likely to make and its error does not otherwise name the values.
        anyhow::anyhow!(
            "invalid rule set in {}: {error}\n\
             Expected a JSON array of {{\"kind\": ..., \"pattern\": ..., \"allow\": bool}} \
             objects, where kind is one of ReadFile, WriteFile, RunCommand, Network, Tool.",
            path.display()
        )
    })?;
    serde_json::to_string(&rules).context("re-serializing the rule set")
}

/// Resolve a job by exact name.
///
/// Names are unique (the store refuses a duplicate), so a prefix match would only
/// add a way to run the wrong job. A miss names where to look, in both spellings
/// the harness has.
pub fn find(store: &Store, name: &str) -> Result<Schedule> {
    store
        .list_schedules()?
        .into_iter()
        .find(|schedule| schedule.name == name)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "no schedule named '{}'; run /schedule list (or --schedules) to see them",
                name
            )
        })
}

/// The listing `/schedule list` and `--schedules` both print.
pub fn report_lines(store: &Store) -> Result<Vec<String>> {
    let schedules = store.list_schedules()?;
    if schedules.is_empty() {
        return Ok(vec![
            "No scheduled jobs. Add one with /schedule add <name> (or --schedule-add <NAME>): \
             the default is the dream pass, propose-only, running daily."
                .to_string(),
        ]);
    }
    let mut lines = Vec::new();
    for schedule in schedules {
        lines.extend(header_lines(&schedule));
        for run in store.list_runs(&schedule.id, 3)? {
            lines.push(format!(
                "    {} {:<9} {}",
                run.started_at,
                run.status,
                clip(&run_detail(&run), 90)
            ));
        }
    }
    Ok(lines)
}

/// The full record for one job: its header, then every retained run with the whole
/// summary or proposal rather than the listing's single clipped line.
pub fn log_lines(store: &Store, schedule: &Schedule, limit: usize) -> Result<Vec<String>> {
    let mut lines = header_lines(schedule);
    lines.push(format!(
        "  task: {}",
        if schedule.task.trim().is_empty() {
            "(none)"
        } else {
            schedule.task.trim()
        }
    ));
    if schedule.rules_json != "[]" {
        // The rules decide what an unattended run may do, so they are part of the
        // record, not an implementation detail.
        lines.push(format!("  rules: {}", clip(&schedule.rules_json, 200)));
    }
    let runs = store.list_runs(&schedule.id, limit)?;
    if runs.is_empty() {
        lines.push("  no runs recorded yet".to_string());
        return Ok(lines);
    }
    for run in runs {
        lines.push(format!(
            "  {} {:<9} ({} -> {})",
            run.started_at,
            run.status,
            run.id.get(..8).unwrap_or(&run.id),
            run.finished_at.as_deref().unwrap_or("…")
        ));
        if !run.summary.trim().is_empty() {
            for line in run.summary.lines() {
                lines.push(format!("      {line}"));
            }
        }
        if !run.error.trim().is_empty() {
            for line in run.error.lines() {
                lines.push(format!("      error: {line}"));
            }
        }
        if !run.proposal.trim().is_empty() {
            lines.push("      proposal:".to_string());
            for line in run.proposal.lines() {
                lines.push(format!("        {line}"));
            }
        }
        if let Some(session_id) = &run.session_id {
            lines.push(format!(
                "      session: {}",
                crate::short_session_id(session_id)
            ));
        }
    }
    Ok(lines)
}

/// The one-line-per-job header shared by the listing and the log.
fn header_lines(schedule: &Schedule) -> Vec<String> {
    let mut lines = vec![format!(
        "{:<24} {:<8} {:<9} every {:>5}m  next {}  {}",
        schedule.name,
        schedule.kind.as_str(),
        schedule.mode.as_str(),
        schedule.every_minutes,
        schedule.next_run_at,
        if schedule.enabled {
            "enabled"
        } else {
            "disabled"
        }
    )];
    if !schedule.is_safe_unattended() {
        lines.push(
            "    warning: apply mode with no permission rules; this job will be refused"
                .to_string(),
        );
    }
    lines
}

/// A run's most informative one-line detail.
fn run_detail(run: &store::Run) -> String {
    if !run.error.is_empty() {
        run.error.replace('\n', " ")
    } else if !run.proposal.is_empty() {
        format!("proposal: {}", run.proposal.replace('\n', " "))
    } else {
        run.summary.replace('\n', " ")
    }
}
