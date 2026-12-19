//! The administrative-request audit trail.
//!
//! Rows record what the model asked a human to do and how it ended. They grant
//! nothing: there is no column an approval could be read back from, because the
//! whole point of `request_admin` is that the model never holds administrative
//! authority, not even after the user says yes. See `crates/permissions/src/admin.rs`.

use anyhow::Result;
use rusqlite::params;

use crate::connection::Store;

/// One recorded request, as `/admin history` prints it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminRecord {
    pub session_id: String,
    pub operation: String,
    pub target: String,
    pub decision: String,
    pub outcome: String,
    pub created_at: String,
}

/// How many rows `/admin` shows by default.
pub const ADMIN_HISTORY_LIMIT: usize = 10;

impl Store {
    /// Records one request, resolved or refused.
    ///
    /// Written after the outcome is known rather than before, so a row always
    /// says how the request ended. A caller with a failure to record gets an
    /// error it can turn into a warning; the turn itself must not fail because
    /// the audit write did.
    pub fn record_admin_request(
        &self,
        session_id: &str,
        tool_call_id: &str,
        operation: &str,
        target: &str,
        reason: &str,
        decision: &str,
        outcome: &str,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO admin_requests
			 (session_id, tool_call_id, operation, target, reason, decision, outcome)
			 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                session_id,
                tool_call_id,
                operation,
                target,
                reason,
                decision,
                outcome
            ],
        )?;
        Ok(())
    }

    /// The newest requests in this database, newest first.
    pub fn admin_history(&self, limit: usize) -> Result<Vec<AdminRecord>> {
        let mut statement = self.conn.prepare(
            "SELECT session_id, operation, target, decision, outcome, created_at
			 FROM admin_requests ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = statement.query_map(params![limit as i64], row_record)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// The newest requests made by one session, newest first.
    pub fn admin_history_for(&self, session_id: &str, limit: usize) -> Result<Vec<AdminRecord>> {
        let mut statement = self.conn.prepare(
            "SELECT session_id, operation, target, decision, outcome, created_at
			 FROM admin_requests WHERE session_id = ?1 ORDER BY id DESC LIMIT ?2",
        )?;
        let rows = statement.query_map(params![session_id, limit as i64], row_record)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }
}

fn row_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<AdminRecord> {
    Ok(AdminRecord {
        session_id: row.get(0)?,
        operation: row.get(1)?,
        target: row.get(2)?,
        decision: row.get(3)?,
        outcome: row.get(4)?,
        created_at: row.get(5)?,
    })
}
