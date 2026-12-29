//! Session rows: creation, lookup, options, rename, and delete.

use anyhow::{Context, Result, anyhow, bail};
use permissions::{AccessGrant, Rule};
use rusqlite::{OptionalExtension, params};
use uuid::Uuid;

use crate::connection::Store;
use crate::messages::StoredMessage;

#[derive(Debug, Clone)]
pub struct Session {
    pub id: String,
    pub title: String,
    pub provider: String,
    pub base_url: String,
    pub model: String,
    /// Which provider wire format this session speaks, as `chat_protocol::Dialect::as_str`
    /// spells it (`openai`, `anthropic`, `gemini`).
    ///
    /// A `String` rather than the enum because `store` has no wire types at all: it must not
    /// depend on the chat client, and the value is only ever handed back to code that already
    /// knows about dialects. An unrecognised value reads as `openai`.
    pub dialect: String,
    pub cwd: String,
    pub system_prompt: String,
    pub options_json: String,
    /// Summary that replaced the messages at or below `compacted_until`.
    pub context_summary: String,
    /// Highest `seq` folded into `context_summary`; `-1` means none.
    pub compacted_until: i64,
    /// Provider-reported context window; `0` means unknown.
    pub context_window: i64,
    /// Permission rules for tools run in this session. Empty means no policy is stored, so
    /// tool calls stay unrestricted (the historical behavior). A non-empty list is evaluated
    /// deny-by-default.
    pub permissions: Vec<Rule>,
    /// Directories the user approved for sandboxed commands in this session. The sandbox
    /// always keeps the launch directory and `/tmp` writable; a grant adds another directory,
    /// read-only or read-write.
    pub sandbox_grants: Vec<AccessGrant>,
    /// The session that spawned this one, or empty for a user session. A sub-agent run is an
    /// ordinary session; this pointer is what lets a human find the conversation it was
    /// delegated from.
    pub parent_id: String,
    /// The agent persona a sub-agent ran as, or empty. Display only: the persona's
    /// instructions are already in `system_prompt` and its rules in `permissions`, so nothing
    /// re-reads the agent file at run time.
    pub agent: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct SessionSummary {
    pub id: String,
    pub title: String,
    pub updated_at: String,
    pub model: String,
    pub message_count: i64,
    /// Non-empty when this row is a sub-agent's transcript, naming its parent.
    pub parent_id: String,
}

pub struct NewSession<'a> {
    pub provider: &'a str,
    pub base_url: &'a str,
    pub model: &'a str,
    /// Which wire format the provider speaks. Empty means `openai`, which is what every
    /// caller meant before dialects existed.
    pub dialect: &'a str,
    pub cwd: &'a str,
    pub system_prompt: &'a str,
    pub options_json: &'a str,
    /// Provider-reported context window; `0` means unknown.
    pub context_window: i64,
    /// Permission rules for tools run in this session (JSON array). Empty leaves tool calls
    /// unrestricted; agent activation copies its rules here.
    pub permissions: &'a [Rule],
    /// The session that spawned this one, or empty for a user session. Both this and `agent`
    /// have `Default`s so existing callers keep working, but a sub-agent run **must** set
    /// them: they are how the delegated work is found again afterwards.
    pub parent_id: &'a str,
    pub agent: &'a str,
}

impl Default for NewSession<'_> {
    fn default() -> Self {
        Self {
            provider: "",
            base_url: "",
            model: "",
            dialect: "",
            cwd: "",
            system_prompt: "",
            options_json: "{}",
            context_window: 0,
            permissions: &[],
            parent_id: "",
            agent: "",
        }
    }
}

#[derive(Debug)]
pub struct LoadedSession {
    pub session: Session,
    pub messages: Vec<StoredMessage>,
}

impl Store {
    /// Creates a session and its `seq = 0` system message atomically.
    pub fn create_session(&mut self, new: NewSession<'_>) -> Result<Session> {
        let id = Uuid::now_v7().to_string();
        let tx = self.conn.transaction()?;
        let permissions_json = serde_json::to_string(new.permissions)?;
        // An empty spelling means the historical default rather than an empty column:
        // `Dialect::parse("")` reads as OpenAI, but storing "" would make the row's own value
        // meaningless to a reader that shows it.
        let dialect = if new.dialect.trim().is_empty() {
            "openai"
        } else {
            new.dialect
        };
        tx.execute(
            "INSERT INTO sessions
			 (id, provider, base_url, model, cwd, system_prompt, options_json, context_window, permissions,
			  parent_id, agent, dialect)
			 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                id,
                new.provider,
                new.base_url,
                new.model,
                new.cwd,
                new.system_prompt,
                new.options_json,
                new.context_window,
                permissions_json,
                new.parent_id,
                new.agent,
                dialect,
            ],
        )
        .context("inserting session")?;
        tx.execute(
            "INSERT INTO messages (session_id, seq, role, content) VALUES (?1, 0, 'system', ?2)",
            params![id, new.system_prompt],
        )
        .context("inserting system message")?;
        tx.commit()?;

        self.fetch_session(&id)?
            .ok_or_else(|| anyhow!("session {} disappeared after insert", id))
    }

    /// Loads a session for replay, repairing a crashed trailing tool round.
    ///
    /// Not for a metadata read made *inside* a live turn: the repair would answer the calls
    /// still running. Use [`Store::load_session_row`] there.
    pub fn load_session(&mut self, target: &str) -> Result<LoadedSession> {
        let id = self.resolve_session_id(target)?;
        let session = self
            .fetch_session(&id)?
            .ok_or_else(|| anyhow!("session {} not found", id))?;
        let mut messages = self.load_messages(&id)?;
        // System rows always survive: they hold the prompt the summary builds on.
        messages
            .retain(|message| message.role == "system" || message.seq > session.compacted_until);
        self.repair_interrupted_tool_calls(&id, &mut messages)?;
        Ok(LoadedSession { session, messages })
    }

    /// Loads one session's row without reading or repairing its transcript.
    ///
    /// [`Store::load_session`] repairs a *crashed* transcript by inventing an error result
    /// for the trailing tool calls. That repair must not run while a turn is live: the
    /// trailing round is unanswered precisely because those tools are still executing, so the
    /// invented rows take the `seq`s the turn is about to write and the real results collide
    /// on `UNIQUE (session_id, seq)`, aborting the turn.
    ///
    /// A caller that needs only metadata — a tool defaulting a worker to its own
    /// orchestrator's provider, the scheduler, an attempt reading its parent's rules — uses
    /// this method instead.
    pub fn load_session_row(&self, target: &str) -> Result<Session> {
        let id = self.resolve_session_id(target)?;
        self.fetch_session(&id)?
            .ok_or_else(|| anyhow!("session {} not found", id))
    }

    /// The newest session a human started in `cwd`, if any.
    ///
    /// Used by `--continue`. The comparison is against the canonical directory
    /// `create_session` recorded, so a session is only "the one I was working on" when the
    /// tools would resolve against the same tree. Children are excluded (they are evidence,
    /// not conversations), and so is a row with no non-system message, which is an aborted
    /// start or a bare provider switch.
    pub fn latest_root_session_in(&self, cwd: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id FROM sessions
				 WHERE parent_id = '' AND cwd = ?1
				   AND EXISTS (
				       SELECT 1 FROM messages m
				       WHERE m.session_id = sessions.id AND m.role <> 'system'
				   )
				 ORDER BY updated_at DESC, id DESC
				 LIMIT 1",
                params![cwd],
                |row| row.get::<_, String>(0),
            )
            .optional()?)
    }

    pub fn list_sessions(&self, limit: usize) -> Result<Vec<SessionSummary>> {
        self.list_sessions_where(limit, false, None)
    }

    /// Sessions a human started, newest first.
    ///
    /// A sub-agent run is stored as an ordinary session so its evidence can be resumed, but
    /// it is not something the user chose to open: listing children in `/sessions` and
    /// `--list` buries real sessions and makes an entry that cannot be re-entered from the UI
    /// (the picker would switch to a child whose parent turn is over). They stay reachable by
    /// id through `--resume`.
    pub fn list_root_sessions(&self, limit: usize) -> Result<Vec<SessionSummary>> {
        self.list_sessions_where(limit, true, None)
    }

    /// Sessions a human started in the given canonical launch directory, newest first.
    pub fn list_root_sessions_in(&self, cwd: &str, limit: usize) -> Result<Vec<SessionSummary>> {
        self.list_sessions_where(limit, true, Some(cwd))
    }

    fn list_sessions_where(
        &self,
        limit: usize,
        roots_only: bool,
        cwd: Option<&str>,
    ) -> Result<Vec<SessionSummary>> {
        let filter = match (roots_only, cwd) {
            (true, Some(_)) => "AND parent_id = '' AND cwd = ?2",
            (true, None) => "AND parent_id = ''",
            (false, _) => "",
        };
        // Two deliberate choices, both about cost on a large database:
        //
        // 1. LIMIT applies to sessions *before* any message row is counted. The old query
        //    joined every message in the database, grouped, then sorted and limited, so
        //    opening `/sessions` did work proportional to the whole transcript history.
        // 2. A session with no non-system message is not a conversation: it is a row created
        //    for a provider switch or an aborted start, and it used to appear as "0 msgs" at
        //    the top of the picker. `EXISTS` stops at the first real message, and both it and
        //    the count are served by `idx_messages_session_role` (migration 010).
        //
        // The count includes messages folded into a compaction summary: it is a size
        // indicator for the picker, not "messages currently in the context window".
        let sql = format!(
            "SELECT s.id, s.title, s.updated_at, s.model, s.parent_id,
			        (SELECT COUNT(*) FROM messages m
			          WHERE m.session_id = s.id AND m.role <> 'system')
			 FROM (
			     SELECT id, title, updated_at, model, parent_id
			     FROM sessions
			     WHERE EXISTS (
			         SELECT 1 FROM messages m
			         WHERE m.session_id = sessions.id AND m.role <> 'system'
			     )
			     {filter}
			     ORDER BY updated_at DESC, id DESC
			     LIMIT ?1
			 ) s
			 ORDER BY s.updated_at DESC, s.id DESC"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let limit = limit as i64;
        let bindings = params![limit, cwd];
        let bindings = if cwd.is_some() {
            bindings
        } else {
            &bindings[..1]
        };
        let rows = stmt.query_map(bindings, |row| {
            Ok(SessionSummary {
                id: row.get(0)?,
                title: row.get(1)?,
                updated_at: row.get(2)?,
                model: row.get(3)?,
                parent_id: row.get(4)?,
                message_count: row.get(5)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// Updates the session's persisted request options (e.g. thinking mode).
    pub fn update_options(&mut self, session_id: &str, options_json: &str) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE sessions
			 SET options_json = ?1, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
			 WHERE id = ?2",
            params![options_json, session_id],
        )?;
        if changed == 0 {
            bail!("session {} not found", session_id);
        }
        Ok(())
    }

    /// Updates the session's system prompt and its stored `seq = 0` system message, so a
    /// resumed session uses the new prompt. Returns an error if the session does not exist.
    pub fn update_system_prompt(&mut self, session_id: &str, system_prompt: &str) -> Result<()> {
        let tx = self.conn.transaction()?;
        let changed = tx.execute(
            "UPDATE sessions
			 SET system_prompt = ?1, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
			 WHERE id = ?2",
            params![system_prompt, session_id],
        )?;
        if changed == 0 {
            bail!("session {} not found", session_id);
        }
        tx.execute(
            "UPDATE messages
			 SET content = ?1
			 WHERE session_id = ?2 AND seq = 0 AND role = 'system'",
            params![system_prompt, session_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Switch the live session only after the entire selection is persisted. History,
    /// compaction and the next message sequence belong to the session.
    pub fn switch_model(
        &mut self,
        session: &mut Session,
        provider: &str,
        base_url: &str,
        model: &str,
        dialect: &str,
        window: Option<usize>,
    ) -> Result<()> {
        let context_window = i64::try_from(window.unwrap_or_default())?;
        let dialect = if dialect.trim().is_empty() {
            "openai"
        } else {
            dialect
        };
        self.update_provider(
            &session.id,
            provider,
            base_url,
            model,
            dialect,
            context_window,
        )?;
        session.provider = provider.into();
        session.base_url = base_url.into();
        session.model = model.into();
        session.dialect = dialect.into();
        session.context_window = context_window;
        Ok(())
    }

    /// Persist the endpoint, protocol and model limits together for resume.
    pub fn update_provider(
        &mut self,
        session_id: &str,
        provider: &str,
        base_url: &str,
        model: &str,
        dialect: &str,
        context_window: i64,
    ) -> Result<()> {
        let dialect = if dialect.trim().is_empty() {
            "openai"
        } else {
            dialect
        };
        let changed = self.conn.execute(
            "UPDATE sessions
			 SET provider = ?1, base_url = ?2, model = ?3, dialect = ?4, context_window = ?5,
			     updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
			 WHERE id = ?6",
            params![
                provider,
                base_url,
                model,
                dialect,
                context_window,
                session_id
            ],
        )?;
        if changed == 0 {
            bail!("session {} not found", session_id);
        }
        Ok(())
    }

    /// Replaces the session's permission rules, so agent activation persists the policy that
    /// `chat::run_turn` enforces. Returns an error if the session does not exist.
    pub fn update_permissions(&mut self, session_id: &str, permissions: &[Rule]) -> Result<()> {
        let permissions_json = serde_json::to_string(permissions)?;
        let changed = self.conn.execute(
            "UPDATE sessions
			 SET permissions = ?1, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
			 WHERE id = ?2",
            params![permissions_json, session_id],
        )?;
        if changed == 0 {
            bail!("session {} not found", session_id);
        }
        Ok(())
    }

    /// Replaces the session's sandbox directory grants, so a `request_access` approval
    /// survives a resume without becoming a global setting.
    pub fn update_sandbox_grants(
        &mut self,
        session_id: &str,
        grants: &[AccessGrant],
    ) -> Result<()> {
        let grants_json = serde_json::to_string(grants)?;
        let changed = self.conn.execute(
            "UPDATE sessions
			 SET sandbox_grants = ?1, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
			 WHERE id = ?2",
            params![grants_json, session_id],
        )?;
        if changed == 0 {
            bail!("session {} not found", session_id);
        }
        Ok(())
    }

    /// Records a compaction: `summary` replaces every message at or below `compacted_until`
    /// for future loads, while the rows themselves stay in the DB.
    pub fn save_compaction(
        &mut self,
        session_id: &str,
        summary: &str,
        compacted_until: i64,
    ) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE sessions
			 SET context_summary = ?1, compacted_until = ?2,
			     updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
			 WHERE id = ?3",
            params![summary, compacted_until, session_id],
        )?;
        if changed == 0 {
            bail!("session {} not found", session_id);
        }
        Ok(())
    }

    pub fn rename_session(&mut self, target: &str, title: &str) -> Result<()> {
        let id = self.resolve_session_id(target)?;
        self.conn.execute(
            "UPDATE sessions SET title = ?1, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
			 WHERE id = ?2",
            params![title, id],
        )?;
        Ok(())
    }

    pub fn delete_session(&mut self, target: &str) -> Result<usize> {
        let id = self.resolve_session_id(target)?;
        self.conn
            .execute("DELETE FROM sessions WHERE id = ?1", params![id])
            .map_err(Into::into)
    }

    fn fetch_session(&self, id: &str) -> Result<Option<Session>> {
        self.conn
            .query_row(
                "SELECT id, title, provider, base_url, model, cwd, system_prompt,
				        options_json, context_summary, compacted_until,
				        context_window, created_at, updated_at, permissions,
				        sandbox_grants, parent_id, agent, dialect
				 FROM sessions WHERE id = ?1",
                params![id],
                |row| {
                    // Read strictly: a missing column used to make every session silently
                    // fall back to "[]" (unrestricted).
                    let permissions_json: String = row.get(13)?;
                    let permissions: Vec<Rule> =
                        serde_json::from_str(&permissions_json).unwrap_or_default();
                    let grants_json: String = row.get(14)?;
                    let sandbox_grants: Vec<AccessGrant> =
                        serde_json::from_str(&grants_json).unwrap_or_default();
                    Ok(Session {
                        id: row.get(0)?,
                        title: row.get(1)?,
                        provider: row.get(2)?,
                        base_url: row.get(3)?,
                        model: row.get(4)?,
                        dialect: row.get(17)?,
                        cwd: row.get(5)?,
                        system_prompt: row.get(6)?,
                        options_json: row.get(7)?,
                        context_summary: row.get(8)?,
                        compacted_until: row.get(9)?,
                        context_window: row.get(10)?,
                        permissions,
                        sandbox_grants,
                        parent_id: row.get(15)?,
                        agent: row.get(16)?,
                        created_at: row.get(11)?,
                        updated_at: row.get(12)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    fn resolve_session_id(&self, target: &str) -> Result<String> {
        let target = target.trim();
        if target.is_empty() {
            bail!("session id must not be empty");
        }
        if target.eq_ignore_ascii_case("latest") {
            return self
                .conn
                .query_row(
                    "SELECT id FROM sessions ORDER BY updated_at DESC, id DESC LIMIT 1",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .ok_or_else(|| anyhow!("no saved sessions yet"));
        }

        let exact = self
            .conn
            .query_row(
                "SELECT id FROM sessions WHERE id = ?1",
                params![target],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        if let Some(id) = exact {
            return Ok(id);
        }

        let mut stmt = self.conn.prepare(
            "SELECT id FROM sessions
			 WHERE substr(id, 1, length(?1)) = ?1
			 ORDER BY updated_at DESC, id DESC
			 LIMIT 10",
        )?;
        let matches = stmt
            .query_map(params![target], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        match matches.len() {
            0 => bail!("session '{}' not found", target),
            1 => Ok(matches.into_iter().next().expect("one match")),
            _ => bail!(
                "session prefix '{}' is ambiguous: {}",
                target,
                matches.join(", ")
            ),
        }
    }
}
