//! Provider-reported token usage: recording it, and summing it.
//!
//! `chat_protocol::TokenUsage` is the value; this module is the storage half.
//! Nothing here computes a price — money is a property of the provider's price
//! list rather than of the transcript, so the arithmetic lives beside the price
//! table in `app::cost`.

use anyhow::{Context, Result};
use rusqlite::params;

use crate::connection::Store;

/// What one request was for.
///
/// The vocabulary lives here, next to the column, so a report cannot invent a
/// kind the writer never stores. `as_str` is the stored value and is what a
/// caller passing an existing row back in should use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestKind {
    /// One model request inside a normal tool-calling turn.
    Chat,
    /// A `/compact` summarization.
    Compact,
    /// A `/dream` curation pass.
    Dream,
    /// A `/memorize` consolidation plan.
    Memorize,
    /// One scheduled job's model request.
    Schedule,
    /// One orchestrator request inside a swarm run.
    ///
    /// Separate from [`Self::Other`] because the swarm's own review question is
    /// whether orchestrator and worker requests are counted once: an orchestrator
    /// request is attributed to the *orchestrator session* with this kind, so
    /// `/cost` shows it in the breakdown instead of hiding it in "other".
    Swarm,
    /// Anything else: an agent's generated system prompt, a handoff.
    Other,
}

impl RequestKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Compact => "compact",
            Self::Dream => "dream",
            Self::Memorize => "memorize",
            Self::Schedule => "schedule",
            Self::Swarm => "swarm",
            Self::Other => "other",
        }
    }

    /// The stored spelling, with an unknown value falling back to `Other`.
    ///
    /// Forward compatibility, not laziness: a database written by a newer binary
    /// must not make an older one fail its cost report.
    pub fn from_str(value: &str) -> Self {
        match value {
            "chat" => Self::Chat,
            "compact" => Self::Compact,
            "dream" => Self::Dream,
            "memorize" => Self::Memorize,
            "schedule" => Self::Schedule,
            "swarm" => Self::Swarm,
            _ => Self::Other,
        }
    }
}

/// One recorded request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageEvent {
    pub kind: RequestKind,
    pub model: String,
    pub input: u64,
    pub output: u64,
    pub created_at: String,
}

/// The totals for a set of events, plus the per-kind breakdown.
///
/// A struct rather than a plain sum because the interesting question is never
/// "how many tokens" alone: compaction and dreaming are input-heavy and easy to
/// overlook, and an average per request is what tells a user whether their
/// prompt is the cost or their history is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsageReport {
    pub requests: u64,
    pub input: u64,
    pub output: u64,
    /// `(kind, requests, input, output)`, newest vocabulary order, only for
    /// kinds that actually appear.
    pub by_kind: Vec<(RequestKind, u64, u64, u64)>,
    /// Providers/models seen, so a report can say which price applies.
    pub models: Vec<String>,
}

impl UsageReport {
    pub fn total(&self) -> u64 {
        self.input.saturating_add(self.output)
    }

    fn add(&mut self, event: &UsageEvent) {
        self.requests = self.requests.saturating_add(1);
        self.input = self.input.saturating_add(event.input);
        self.output = self.output.saturating_add(event.output);
        match self
            .by_kind
            .iter_mut()
            .find(|(kind, _, _, _)| *kind == event.kind)
        {
            Some((_, requests, input, output)) => {
                *requests += 1;
                *input = input.saturating_add(event.input);
                *output = output.saturating_add(event.output);
            }
            None => self
                .by_kind
                .push((event.kind, 1, event.input, event.output)),
        }
        if !event.model.is_empty() && !self.models.contains(&event.model) {
            self.models.push(event.model.clone());
        }
    }
}

impl Store {
    /// Records one request's provider-reported usage.
    ///
    /// A caller with nothing to record should not call this: an absent `usage`
    /// object is not a free request, and a zero row would make the request count
    /// in `/cost` while contributing nothing to the total. Every call site skips
    /// the call instead of passing zeroes.
    pub fn record_usage(
        &self,
        session_id: &str,
        kind: RequestKind,
        model: &str,
        input: u64,
        output: u64,
    ) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO usage_events (session_id, request_kind, model, input, output)
				 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    session_id,
                    kind.as_str(),
                    model,
                    input as i64,
                    output as i64
                ],
            )
            .with_context(|| format!("recording usage for session {}", session_id))?;
        Ok(())
    }

    /// Every recorded request for one session, oldest first.
    pub fn usage_events(&self, session_id: &str) -> Result<Vec<UsageEvent>> {
        self.events_where("WHERE session_id = ?1", params![session_id])
    }

    /// Every recorded request in this database, oldest first.
    ///
    /// Unfiltered on purpose: `/cost total` answers "what has this harness spent
    /// here", which is the question a quota makes urgent, and it is cheap because
    /// the table is one row per request rather than one per token.
    pub fn all_usage_events(&self) -> Result<Vec<UsageEvent>> {
        self.events_where("", params![])
    }

    /// Rows recorded per kind, so a report can name where the tokens went.
    pub fn usage_report(&self, session_id: Option<&str>) -> Result<UsageReport> {
        let events = match session_id {
            Some(id) => self.usage_events(id)?,
            None => self.all_usage_events()?,
        };
        let mut report = UsageReport::default();
        for event in &events {
            report.add(event);
        }
        Ok(report)
    }

    fn events_where(&self, filter: &str, params: impl rusqlite::Params) -> Result<Vec<UsageEvent>> {
        let sql = format!(
            "SELECT request_kind, model, input, output, created_at
			 FROM usage_events {filter} ORDER BY id"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params, |row| {
            Ok(UsageEvent {
                kind: RequestKind::from_str(&row.get::<_, String>(0)?),
                model: row.get(1)?,
                input: row.get::<_, i64>(2)?.max(0) as u64,
                output: row.get::<_, i64>(3)?.max(0) as u64,
                created_at: row.get(4)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }
}
