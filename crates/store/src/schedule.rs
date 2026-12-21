//! Scheduled jobs: when a task runs, and the record of what it did.
//!
//! This is the one feature that acts with nobody watching, so the design is
//! deliberately conservative:
//!
//! * A job declares its [`Mode`]. `Propose` may only write a proposal; it never
//!   touches the working tree. `Apply` may change files, and is **refused** unless
//!   the job carries an explicit permission rule set (see [`Store::add_schedule`]).
//!   An empty rule set means "unrestricted" everywhere else in this harness, which
//!   is exactly the wrong default for an unattended run.
//! * Runs are recorded, including failures and proposals, so "nothing happened" is
//!   never ambiguous.
//! * The model's own shell is sandboxed (no network, no writes outside the repo and
//!   `/tmp`), but `web_fetch`/`web_search` are not, so a scheduled job is the one
//!   path that can both read the internet and write the repository. That is why
//!   `Apply` has to be asked for explicitly.
//!
//! Scheduling is a *trigger*, not a kind of memory: it decides when work happens,
//! never what is durable. Keeping it in separate tables means a bad job cannot
//! corrupt memory or notes.

use anyhow::{Context, Result};
use rusqlite::{OptionalExtension, params};
use uuid::Uuid;

use crate::connection::Store;

/// Whether a job may change the working tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Write a proposal only. Safe for unattended runs.
    Propose,
    /// Do the work. Requires an explicit permission rule set.
    Apply,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Propose => "propose",
            Mode::Apply => "apply",
        }
    }

    pub fn parse(value: &str) -> Result<Self> {
        match value.trim() {
            "propose" => Ok(Mode::Propose),
            "apply" => Ok(Mode::Apply),
            other => anyhow::bail!("unknown mode '{other}'; use 'propose' or 'apply'"),
        }
    }
}

/// What a job does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// Curate old notes into memory. The one built-in job.
    Dream,
    /// A free-form prompt.
    Task,
}

impl Kind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Kind::Dream => "dream",
            Kind::Task => "task",
        }
    }

    fn parse(value: &str) -> Self {
        match value.trim() {
            "dream" => Kind::Dream,
            _ => Kind::Task,
        }
    }
}

/// One scheduled job.
#[derive(Debug, Clone, PartialEq)]
pub struct Schedule {
    pub id: String,
    pub name: String,
    pub task: String,
    pub kind: Kind,
    pub mode: Mode,
    pub cwd: String,
    pub every_minutes: i64,
    pub enabled: bool,
    /// Serialized `permissions::Rule` list copied at creation.
    pub rules_json: String,
    pub last_run_at: Option<String>,
    pub next_run_at: String,
    pub created_at: String,
}

impl Schedule {
    /// Whether this job may run unattended without a human present.
    pub fn is_safe_unattended(&self) -> bool {
        self.mode == Mode::Propose || !rules_are_empty(&self.rules_json)
    }
}

/// One recorded run.
#[derive(Debug, Clone, PartialEq)]
pub struct Run {
    pub id: String,
    pub schedule_id: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub status: String,
    pub summary: String,
    pub error: String,
    pub proposal: String,
    pub session_id: Option<String>,
}

/// Validate a serialized permission rule set for an unattended job.
///
/// Parsed into real [`permissions::Rule`] values rather than checked for "is a JSON
/// array": `add_schedule` only needs to know the set is non-empty, but a rule set
/// that does not deserialize is not a policy — the scheduler would later fall back
/// to whatever `Policy` does when rules are absent, which is the unrestricted
/// behaviour this whole check exists to prevent.
///
/// Also refuses an empty set and a rule set with no `allow` rule: a set of only
/// denials would silently behave like the policy default for everything else.
pub fn validate_rules(rules_json: &str) -> Result<Vec<permissions::Rule>> {
    let rules: Vec<permissions::Rule> = serde_json::from_str(rules_json)
		.context("rules must be a JSON array of {\"kind\", \"pattern\", \"allow\"} objects, where allow is true, false, or \"ask\"")?;
    if rules.is_empty() {
        anyhow::bail!("a rule set must not be empty: an empty set means unrestricted access");
    }
    if !rules.iter().any(|rule| rule.is_allow()) {
        anyhow::bail!(
            "a rule set with no allow rule grants nothing; add at least one rule to permit"
        );
    }
    for rule in &rules {
        if rule.pattern.trim().is_empty() {
            anyhow::bail!("a permission rule needs a non-empty pattern");
        }
    }
    Ok(rules)
}

/// New job definition, before it is stored.
#[derive(Debug, Clone)]
pub struct NewSchedule<'a> {
    pub name: &'a str,
    pub task: &'a str,
    pub kind: Kind,
    pub mode: Mode,
    pub cwd: &'a str,
    pub every_minutes: i64,
    /// Serialized permission rules. An empty list is only allowed for `Propose`.
    pub rules_json: &'a str,
    /// Run this many minutes from now on the first run.
    pub first_run_in_minutes: i64,
}

impl Store {
    /// Store a new job.
    ///
    /// Refuses `Mode::Apply` with no permission rules. `permissions::Policy`
    /// treats an empty rule set as unrestricted, so allowing it here would create
    /// an unattended job with full write access to the repository — the exact
    /// failure this feature has to avoid.
    pub fn add_schedule(&self, new: &NewSchedule<'_>) -> Result<Schedule> {
        if new.name.trim().is_empty() {
            anyhow::bail!("a schedule needs a name");
        }
        if new.task.trim().is_empty() {
            anyhow::bail!("a schedule needs a task");
        }
        if new.every_minutes < 1 {
            anyhow::bail!("a schedule must run at least every minute");
        }
        // Parse the rules rather than trusting the string: a malformed rule set must
        // not look like a non-empty one. The specific parse error is kept and
        // reported, because "no permission rules" would be misleading when the user
        // did supply rules and one of them was invalid.
        match validate_rules(new.rules_json) {
            Ok(_) => {}
            Err(error) if new.mode == Mode::Apply => {
                anyhow::bail!(
                    "refusing to create an unattended job in 'apply' mode: {error}. \
                     An unattended job must carry an explicit, valid rule set, because a \
                     missing one means unrestricted access. Fix the rules, or use mode \
                     'propose' so the job can only suggest changes."
                );
            }
            // A propose job cannot touch anything, so its rules are not consulted.
            Err(_) => {}
        }
        if self.find_schedule_by_name(new.name.trim())?.is_some() {
            anyhow::bail!("a schedule named '{}' already exists", new.name.trim());
        }

        let id = Uuid::now_v7().to_string();
        let next_run_at: String = self.conn.query_row(
            "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?1)",
            params![format!("+{} minutes", new.first_run_in_minutes.max(0))],
            |row| row.get(0),
        )?;
        self.conn
            .execute(
                "INSERT INTO schedules
                 (id, name, task, kind, mode, cwd, every_minutes, enabled, rules_json, next_run_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, ?8, ?9)",
                params![
                    id,
                    new.name.trim(),
                    new.task.trim(),
                    new.kind.as_str(),
                    new.mode.as_str(),
                    new.cwd.trim(),
                    new.every_minutes,
                    new.rules_json,
                    next_run_at
                ],
            )
            .context("inserting schedule")?;
        self.get_schedule(&id)?
            .ok_or_else(|| anyhow::anyhow!("schedule vanished after insert"))
    }

    pub fn get_schedule(&self, id: &str) -> Result<Option<Schedule>> {
        let schedule = self
            .conn
            .query_row(
                "SELECT id, name, task, kind, mode, cwd, every_minutes, enabled, rules_json,
                        last_run_at, next_run_at, created_at
                 FROM schedules WHERE id = ?1",
                params![id],
                row_to_schedule,
            )
            .optional()?;
        Ok(schedule)
    }

    fn find_schedule_by_name(&self, name: &str) -> Result<Option<Schedule>> {
        let schedule = self
            .conn
            .query_row(
                "SELECT id, name, task, kind, mode, cwd, every_minutes, enabled, rules_json,
                        last_run_at, next_run_at, created_at
                 FROM schedules WHERE name = ?1",
                params![name],
                row_to_schedule,
            )
            .optional()?;
        Ok(schedule)
    }

    pub fn list_schedules(&self) -> Result<Vec<Schedule>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, task, kind, mode, cwd, every_minutes, enabled, rules_json,
                    last_run_at, next_run_at, created_at
             FROM schedules ORDER BY name",
        )?;
        let rows = stmt.query_map([], row_to_schedule)?;
        let mut schedules = Vec::new();
        for row in rows {
            schedules.push(row?);
        }
        Ok(schedules)
    }

    /// Jobs that are due by `now_iso`, soonest first.
    pub fn due_schedules(&self, now_iso: &str) -> Result<Vec<Schedule>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, task, kind, mode, cwd, every_minutes, enabled, rules_json,
                    last_run_at, next_run_at, created_at
             FROM schedules
             WHERE enabled = 1 AND next_run_at <= ?1
             ORDER BY next_run_at",
        )?;
        let rows = stmt.query_map(params![now_iso], row_to_schedule)?;
        let mut due = Vec::new();
        for row in rows {
            due.push(row?);
        }
        Ok(due)
    }

    pub fn set_schedule_enabled(&self, id: &str, enabled: bool) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE schedules SET enabled = ?2 WHERE id = ?1",
            params![id, enabled as i64],
        )?;
        if changed == 0 {
            anyhow::bail!("no schedule with id {id}");
        }
        Ok(())
    }

    pub fn delete_schedule(&self, id: &str) -> Result<()> {
        let changed = self
            .conn
            .execute("DELETE FROM schedules WHERE id = ?1", params![id])?;
        if changed == 0 {
            anyhow::bail!("no schedule with id {id}");
        }
        Ok(())
    }

    /// Advance the job's clock after a run.
    ///
    /// Scheduling from the previous `next_run_at` rather than from "now" keeps a
    /// daily job at the same time of day instead of drifting later by however long
    /// each run took.
    pub fn advance_schedule(&self, id: &str) -> Result<()> {
        let every: i64 = self
            .conn
            .query_row(
                "SELECT every_minutes FROM schedules WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("no schedule with id {id}"))?;
        self.conn.execute(
            "UPDATE schedules
             SET last_run_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now'),
                 next_run_at = strftime('%Y-%m-%dT%H:%M:%fZ', next_run_at, ?2)
             WHERE id = ?1",
            params![id, format!("+{every} minutes")],
        )?;
        Ok(())
    }

    /// Start recording a run. Returns the run id the caller finishes later.
    pub fn start_run(&self, schedule_id: &str) -> Result<String> {
        let id = Uuid::now_v7().to_string();
        self.conn
            .execute(
                "INSERT INTO schedule_runs (id, schedule_id, status) VALUES (?1, ?2, 'running')",
                params![id, schedule_id],
            )
            .context("starting schedule run")?;
        Ok(id)
    }

    /// Finish a run. `status` is one of `ok`, `failed`, `proposed`.
    #[allow(clippy::too_many_arguments)]
    pub fn finish_run(
        &self,
        run_id: &str,
        status: &str,
        summary: &str,
        error: &str,
        proposal: &str,
        session_id: Option<&str>,
    ) -> Result<()> {
        if !matches!(status, "ok" | "failed" | "proposed") {
            anyhow::bail!("unknown run status '{status}'");
        }
        let changed = self.conn.execute(
            "UPDATE schedule_runs
             SET status = ?2,
                 summary = ?3,
                 error = ?4,
                 proposal = ?5,
                 session_id = ?6,
                 finished_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             WHERE id = ?1",
            params![run_id, status, summary, error, proposal, session_id],
        )?;
        if changed == 0 {
            anyhow::bail!("no run with id {run_id}");
        }
        Ok(())
    }

    /// Recent runs for one job, newest first.
    pub fn list_runs(&self, schedule_id: &str, limit: usize) -> Result<Vec<Run>> {
        let limit = limit.clamp(1, 100) as i64;
        let mut stmt = self.conn.prepare(
            "SELECT id, schedule_id, started_at, finished_at, status, summary, error,
                    proposal, session_id
             FROM schedule_runs WHERE schedule_id = ?1
             ORDER BY started_at DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![schedule_id, limit], row_to_run)?;
        let mut runs = Vec::new();
        for row in rows {
            runs.push(row?);
        }
        Ok(runs)
    }

    /// Every run still marked running, so a crashed run can be reported rather
    /// than hidden forever.
    pub fn stale_runs(&self, started_before_iso: &str) -> Result<Vec<Run>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, schedule_id, started_at, finished_at, status, summary, error,
                    proposal, session_id
             FROM schedule_runs WHERE status = 'running' AND started_at <= ?1",
        )?;
        let rows = stmt.query_map(params![started_before_iso], row_to_run)?;
        let mut runs = Vec::new();
        for row in rows {
            runs.push(row?);
        }
        Ok(runs)
    }

    pub fn now_iso(&self) -> Result<String> {
        let now: Option<String> =
            self.conn
                .query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')", [], |row| {
                    row.get(0)
                })?;
        now.ok_or_else(|| anyhow::anyhow!("SQLite could not report the current time"))
    }
}

fn rules_are_empty(rules_json: &str) -> bool {
    // Unparseable rules are not "permissive"; they are unknown, so treat them as
    // absent and refuse an unattended apply.
    validate_rules(rules_json).is_err()
}

fn row_to_schedule(row: &rusqlite::Row<'_>) -> rusqlite::Result<Schedule> {
    let mode: String = row.get(4)?;
    let kind: String = row.get(3)?;
    Ok(Schedule {
        id: row.get(0)?,
        name: row.get(1)?,
        task: row.get(2)?,
        kind: Kind::parse(&kind),
        // A stored mode is validated by the CHECK constraint, so an unexpected value
        // can only mean schema drift; fall back to the safe mode rather than panic.
        mode: Mode::parse(&mode).unwrap_or(Mode::Propose),
        cwd: row.get(5)?,
        every_minutes: row.get(6)?,
        enabled: row.get::<_, i64>(7)? != 0,
        rules_json: row.get(8)?,
        last_run_at: row.get(9)?,
        next_run_at: row.get(10)?,
        created_at: row.get(11)?,
    })
}

fn row_to_run(row: &rusqlite::Row<'_>) -> rusqlite::Result<Run> {
    Ok(Run {
        id: row.get(0)?,
        schedule_id: row.get(1)?,
        started_at: row.get(2)?,
        finished_at: row.get(3)?,
        status: row.get(4)?,
        summary: row.get(5)?,
        error: row.get(6)?,
        proposal: row.get(7)?,
        session_id: row.get(8)?,
    })
}
