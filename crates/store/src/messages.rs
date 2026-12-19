//! Message rows, title derivation, and interrupted-tool-call repair.

use std::collections::HashSet;

use anyhow::{Context, Result, bail};
use rusqlite::{OptionalExtension, params};
use serde_json::Value;

use crate::connection::Store;

pub(crate) const DEFAULT_TITLE_LEN: usize = 60;

/// One user turn that `/rewind` can jump back to.
#[derive(Debug, Clone)]
pub struct RewindPoint {
    pub seq: i64,
    pub preview: String,
}

#[derive(Debug, Clone)]
pub struct StoredMessage {
    pub seq: i64,
    pub role: String,
    pub content: Option<String>,
    #[allow(dead_code)] // persisted for future display/audit; replay ignores it
    pub reasoning_content: Option<String>,
    pub tool_calls_json: Option<String>,
    pub tool_call_id: Option<String>,
    #[allow(dead_code)] // persisted for future display/audit; replay ignores it
    pub tool_name: Option<String>,
    #[allow(dead_code)] // persisted for future display/audit; replay ignores it
    pub is_error: bool,
    /// Images this message carries, with their bytes. Empty for text rows.
    ///
    /// Loaded with the row rather than fetched by the history builder, so a replay
    /// is one load and the builder stays a pure function of the transcript.
    pub assets: Vec<crate::StoredAsset>,
}

#[derive(Debug, Clone)]
pub struct NewMessage<'a> {
    pub role: &'a str,
    pub content: Option<&'a str>,
    pub reasoning_content: Option<&'a str>,
    pub tool_calls_json: Option<&'a str>,
    pub tool_call_id: Option<&'a str>,
    pub tool_name: Option<&'a str>,
    pub is_error: bool,
}

impl<'a> NewMessage<'a> {
    pub fn user(content: &'a str) -> Self {
        Self {
            role: "user",
            content: Some(content),
            reasoning_content: None,
            tool_calls_json: None,
            tool_call_id: None,
            tool_name: None,
            is_error: false,
        }
    }

    pub fn assistant(
        content: Option<&'a str>,
        tool_calls_json: Option<&'a str>,
        reasoning_content: Option<&'a str>,
    ) -> Self {
        Self {
            role: "assistant",
            content,
            reasoning_content,
            tool_calls_json,
            tool_call_id: None,
            tool_name: None,
            is_error: false,
        }
    }

    pub fn tool(call_id: &'a str, name: &'a str, content: &'a str, is_error: bool) -> Self {
        Self {
            role: "tool",
            content: Some(content),
            reasoning_content: None,
            tool_calls_json: None,
            tool_call_id: Some(call_id),
            tool_name: Some(name),
            is_error,
        }
    }
}

impl Store {
    /// Recent tool results across sessions, newest first. Read only the prefix for
    /// classifying empty searches; never load entire command logs for /doctor.
    pub fn recent_tool_results(&self, limit: u32) -> Result<Vec<(String, bool, bool, String)>> {
        let mut stmt = self.conn.prepare(
			"SELECT m.tool_name, s.parent_id <> '', m.is_error, substr(coalesce(m.content,''),1,128)
			 FROM messages m JOIN sessions s ON s.id = m.session_id
			 WHERE m.role = 'tool' AND m.tool_name IS NOT NULL ORDER BY m.id DESC LIMIT ?1"
		)?;
        let rows = stmt.query_map([limit], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Appends a message and bumps `sessions.updated_at` in one transaction.
    /// The first user message also becomes the session title.
    pub fn append_message(
        &mut self,
        session_id: &str,
        seq: i64,
        msg: &NewMessage<'_>,
    ) -> Result<()> {
        self.append_message_with_assets(session_id, seq, msg, &[])
    }

    /// Appends a message and links the images it carries, in one transaction.
    ///
    /// Separate from [`Store::append_message`] so the many text-only call sites are
    /// untouched: an image row and its links must appear together, or a replay would
    /// find a caption with no picture.
    pub fn append_message_with_assets(
        &mut self,
        session_id: &str,
        seq: i64,
        msg: &NewMessage<'_>,
        assets: &[crate::AssetRef],
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO messages
			 (session_id, seq, role, content, reasoning_content, tool_calls_json,
			  tool_call_id, tool_name, is_error)
			 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                session_id,
                seq,
                msg.role,
                msg.content,
                msg.reasoning_content,
                msg.tool_calls_json,
                msg.tool_call_id,
                msg.tool_name,
                msg.is_error as i64
            ],
        )
        .with_context(|| format!("appending {} message at seq {}", msg.role, seq))?;

        for asset in assets {
            Self::link_asset(&tx, session_id, seq, asset)?;
        }

        tx.execute(
            "UPDATE sessions SET updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
			 WHERE id = ?1",
            params![session_id],
        )?;

        if msg.role == "user" {
            if let Some(content) = msg.content {
                let title = derive_title(content);
                if !title.is_empty() {
                    tx.execute(
                        "UPDATE sessions SET title = ?1 WHERE id = ?2 AND title = ''",
                        params![title, session_id],
                    )?;
                }
            }
        }

        tx.commit()?;
        Ok(())
    }

    pub(crate) fn load_messages(&self, session_id: &str) -> Result<Vec<StoredMessage>> {
        let mut stmt = self.conn.prepare(
            "SELECT seq, role, content, reasoning_content, tool_calls_json,
			        tool_call_id, tool_name, is_error
			 FROM messages WHERE session_id = ?1 ORDER BY seq",
        )?;
        let rows = stmt.query_map(params![session_id], |row| {
            Ok(StoredMessage {
                seq: row.get(0)?,
                role: row.get(1)?,
                content: row.get(2)?,
                reasoning_content: row.get(3)?,
                tool_calls_json: row.get(4)?,
                tool_call_id: row.get(5)?,
                tool_name: row.get(6)?,
                is_error: row.get::<_, i64>(7)? != 0,
                assets: Vec::new(),
            })
        })?;
        let mut messages = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        self.attach_assets(session_id, &mut messages)?;
        Ok(messages)
    }

    /// Every user turn, including turns hidden by a compaction, oldest first.
    pub fn rewind_points(&self, session_id: &str) -> Result<Vec<RewindPoint>> {
        let mut stmt = self.conn.prepare(
            "SELECT seq, content FROM messages
			 WHERE session_id = ?1 AND role = 'user' ORDER BY seq",
        )?;
        let rows = stmt.query_map(params![session_id], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?))
        })?;
        let mut points = Vec::new();
        for row in rows {
            let (seq, content) = row?;
            points.push(RewindPoint {
                seq,
                preview: derive_title(content.as_deref().unwrap_or("")),
            });
        }
        Ok(points)
    }

    /// The session's saved compaction summary and boundary, read straight from
    /// the row.
    ///
    /// A caller that just ran a compaction may still be holding the `Session`
    /// value it passed in ([`crate::Store::save_compaction`] takes an id, not a
    /// `&mut Session`), so the UI reads the state here rather than from its own
    /// copy. `None` when the session row is gone.
    pub fn compaction_state(&self, session_id: &str) -> Result<Option<(String, i64)>> {
        self.conn
            .query_row(
                "SELECT context_summary, compacted_until FROM sessions WHERE id = ?1",
                params![session_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
            )
            .optional()
            .map_err(Into::into)
    }

    /// Every non-system row folded into this session's compaction summary,
    /// oldest first. Compaction only stores the summary and the boundary; the
    /// rows stay in the table, and `load_session` filters them out, so this is
    /// the on-demand reader that lets the UI show what was compacted.
    ///
    /// With `compacted_until = -1` the subquery yields no rows, so this
    /// naturally returns an empty vec.
    pub fn compacted_messages(&self, session_id: &str) -> Result<Vec<StoredMessage>> {
        let mut stmt = self.conn.prepare(
            "SELECT seq, role, content, reasoning_content, tool_calls_json,
			        tool_call_id, tool_name, is_error
			 FROM messages
			 WHERE session_id = ?1 AND role <> 'system'
			     AND seq <= (SELECT compacted_until FROM sessions WHERE id = ?1)
			 ORDER BY seq",
        )?;
        let rows = stmt.query_map(params![session_id], |row| {
            Ok(StoredMessage {
                seq: row.get(0)?,
                role: row.get(1)?,
                content: row.get(2)?,
                reasoning_content: row.get(3)?,
                tool_calls_json: row.get(4)?,
                tool_call_id: row.get(5)?,
                tool_name: row.get(6)?,
                is_error: row.get::<_, i64>(7)? != 0,
                assets: Vec::new(),
            })
        })?;
        let mut messages = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        self.attach_assets(session_id, &mut messages)?;
        Ok(messages)
    }

    /// Deletes the user message at `seq` and everything after it. Rewinding to
    /// or before a compaction boundary also drops the now-invalid summary, so
    /// the restored turns are visible again on the next load.
    pub fn rewind_session(&mut self, session_id: &str, seq: i64) -> Result<()> {
        let role: Option<String> = self
            .conn
            .query_row(
                "SELECT role FROM messages WHERE session_id = ?1 AND seq = ?2",
                params![session_id, seq],
                |row| row.get(0),
            )
            .optional()?;
        match role.as_deref() {
            Some("user") => {}
            Some(_) => bail!("cannot rewind to a non-user message"),
            None => bail!("message {} not found in session {}", seq, session_id),
        }

        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM messages WHERE session_id = ?1 AND seq >= ?2",
            params![session_id, seq],
        )?;

        let compacted_until: i64 = tx.query_row(
            "SELECT compacted_until FROM sessions WHERE id = ?1",
            params![session_id],
            |row| row.get(0),
        )?;
        if seq <= compacted_until {
            tx.execute(
                "UPDATE sessions
				 SET context_summary = '', compacted_until = -1,
				     updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
				 WHERE id = ?1",
                params![session_id],
            )?;
        } else {
            tx.execute(
                "UPDATE sessions SET updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
				 WHERE id = ?1",
                params![session_id],
            )?;
        }

        // The title always comes from the first user message, which may have
        // just been deleted.
        let first_user: Option<String> = tx
            .query_row(
                "SELECT content FROM messages WHERE session_id = ?1 AND role = 'user'
				 ORDER BY seq LIMIT 1",
                params![session_id],
                |row| row.get(0),
            )
            .optional()?;
        let title = first_user.as_deref().map(derive_title).unwrap_or_default();
        tx.execute(
            "UPDATE sessions SET title = ?1 WHERE id = ?2",
            params![title, session_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// A crash between saving an assistant `tool_calls` message and its results would
    /// leave a transcript the API rejects. Complete the trailing round with synthetic
    /// error results so the session stays resumable.
    pub(crate) fn repair_interrupted_tool_calls(
        &self,
        session_id: &str,
        messages: &mut Vec<StoredMessage>,
    ) -> Result<()> {
        let Some(assistant_idx) = messages
            .iter()
            .rposition(|m| m.role == "assistant" && m.tool_calls_json.is_some())
        else {
            return Ok(());
        };

        // Only the trailing tool round can be incomplete. If later conversational
        // messages exist, this session was already repaired or is malformed; leave it.
        if messages[assistant_idx + 1..]
            .iter()
            .any(|m| m.role != "tool")
        {
            return Ok(());
        }

        let tool_calls_json = messages[assistant_idx]
            .tool_calls_json
            .as_deref()
            .expect("checked above");
        let calls = parse_tool_calls(tool_calls_json)?;
        if calls.is_empty() {
            return Ok(());
        }

        let answered: HashSet<String> = messages[assistant_idx + 1..]
            .iter()
            .filter_map(|m| m.tool_call_id.clone())
            .collect();
        let mut next_seq = messages.iter().map(|m| m.seq).max().unwrap_or(-1) + 1;

        for (call_id, name) in calls {
            if answered.contains(&call_id) {
                continue;
            }
            let content = format!(
                "[tool error: {}] interrupted before the tool result was saved",
                name
            );
            self.conn.execute(
                "INSERT INTO messages
				 (session_id, seq, role, content, tool_call_id, tool_name, is_error)
				 VALUES (?1, ?2, 'tool', ?3, ?4, ?5, 1)",
                params![session_id, next_seq, content, call_id, name],
            )?;
            messages.push(StoredMessage {
                seq: next_seq,
                role: "tool".to_string(),
                content: Some(content),
                reasoning_content: None,
                tool_calls_json: None,
                tool_call_id: Some(call_id),
                tool_name: Some(name),
                is_error: true,
                assets: Vec::new(),
            });
            next_seq += 1;
        }

        Ok(())
    }
}

pub(crate) fn derive_title(text: &str) -> String {
    let line = text
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("")
        .trim();
    let mut title: String = line.chars().take(DEFAULT_TITLE_LEN).collect();
    if line.chars().count() > DEFAULT_TITLE_LEN {
        title.push('…');
    }
    title
}

fn parse_tool_calls(json: &str) -> Result<Vec<(String, String)>> {
    let value: Value = serde_json::from_str(json).context("invalid tool_calls JSON")?;
    let Some(calls) = value.as_array() else {
        return Ok(Vec::new());
    };
    Ok(calls
        .iter()
        .filter_map(|call| {
            let id = call.get("id")?.as_str()?.to_string();
            let name = call.get("function")?.get("name")?.as_str()?.to_string();
            Some((id, name))
        })
        .collect())
}
