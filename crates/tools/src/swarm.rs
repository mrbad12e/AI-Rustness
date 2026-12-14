//! The run channel: `mailbox_send` and `mailbox_recv`.
//!
//! Both tools are *run-scoped*, and the scope is a session, not an identifier. The
//! turn loop hands each tool call the session it is running in
//! ([`with_swarm_scope`]); the tool resolves that session to a run through the
//! store:
//!
//! - an **orchestrator** session is the one `swarm_runs.orchestrator_session_id`
//!   names;
//! - a **worker** session names its orchestrator as `parent_id`, so a worker's
//!   mailbox is the run its parent speaks for.
//!
//! That is why no run id travels through a prompt or a tool argument: a model that
//! could name a run could name another one, and a message addressed into a foreign
//! run is exactly the cross-run leak the mailbox's own `send` refuses to write.
//!
//! A call made outside a run gets an error naming that, rather than a silent
//! no-op: `execute_tool` is reachable from an ordinary session, and "the mailbox
//! is empty" would be a lie a model cannot tell from a real empty inbox.

use std::cell::RefCell;

use mailbox::{
    Actor, ActorKind, Mailbox, MessageId, MessageKind, NewMessage, Recipient, RecipientKind,
};
use serde_json::Value;
use store::{SqliteMailbox, Store};

use super::dispatch::Args;
use super::*;

/// The session a tool call is running in, as much of it as the run channel needs.
///
/// Deliberately not `chat_protocol::Session`: `tools` must not depend on the chat
/// client, and these four fields are the whole mapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwarmSession {
    pub session_id: String,
    /// The session that spawned this one; empty for a root session.
    pub parent_id: String,
    /// The agent this session runs as (`swarm-god` for an orchestrator,
    /// `swarm-worker` plus the role for a worker), which is how the sender is named.
    pub agent: String,
}

thread_local! {
    /// The session owning this thread's tool call. Set by `chat::run_turn` around
    /// each `spawn_blocking` tool call, for the same reason the note scope is: the
    /// blocking-pool thread is where `execute_tool` actually runs.
    static SWARM_SCOPE: RefCell<Option<SwarmSession>> = const { RefCell::new(None) };
}

/// Puts the previous scope back on the way out, including on a panic.
struct SwarmScopeGuard(Option<SwarmSession>);

impl Drop for SwarmScopeGuard {
    fn drop(&mut self) {
        SWARM_SCOPE.with(|cell| *cell.borrow_mut() = self.0.take());
    }
}

/// Runs `body` with `session` as the calling session, so the run-channel tools can
/// find their run.
pub fn with_swarm_scope<R>(session: Option<&SwarmSession>, body: impl FnOnce() -> R) -> R {
    let previous = SWARM_SCOPE.with(|cell| {
        let mut cell = cell.borrow_mut();
        std::mem::replace(&mut *cell, session.cloned())
    });
    let _restore = SwarmScopeGuard(previous);
    body()
}

/// The calling session, or `None` outside a run.
pub fn current_swarm_scope() -> Option<SwarmSession> {
    SWARM_SCOPE.with(|cell| cell.borrow().clone())
}

/// Which side of a run a session is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Orchestrator,
    Worker,
}

/// Resolves the calling session into a run and a role.
///
/// The role is derived from the session row, not passed in: an orchestrator is the
/// session the run names, and anything else whose parent is that session is a
/// worker. A grandchild (a worker's own sub-agent) resolves to the same run with
/// role `Worker` — it may report findings to the orchestrator exactly as its parent
/// could, and it holds no `mailbox_recv`, so it can never read one.
fn resolve(store: &Store, scope: &SwarmSession) -> Result<(store::SwarmRun, Role), String> {
    let run = store
        .run_for_orchestrator(&scope.session_id)
        .map_err(|error| format!("looking up this session's swarm run: {error}"))?;
    if let Some(run) = run {
        return Ok((run, Role::Orchestrator));
    }
    if scope.parent_id.is_empty() {
        return Err(
            "this session is not part of a swarm run: the mailbox tools need a run, and an \
             ordinary session has none"
                .to_string(),
        );
    }
    let run = store
        .run_for_orchestrator(&scope.parent_id)
        .map_err(|error| format!("looking up the parent session's swarm run: {error}"))?
        .ok_or_else(|| {
            "this session's parent is not a swarm orchestrator, so there is no run to address"
                .to_string()
        })?;
    Ok((run, Role::Worker))
}

/// The sender identity a session's messages carry.
///
/// A worker reports as `worker:<role>`, where the role is the last `:`-separated
/// part of `sessions.agent` (`swarm-worker:explorer`). An unset or unexpected agent
/// falls back to the session id, which is ugly but never wrong — and never empty,
/// which the mailbox refuses.
fn sender(scope: &SwarmSession, role: Role) -> Actor {
    let (kind, id) = match role {
        Role::Orchestrator => (ActorKind::Orchestrator, scope.session_id.clone()),
        Role::Worker => {
            let role_name = scope
                .agent
                .rsplit_once(':')
                .map(|(_, name)| name.to_string())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| scope.session_id.clone());
            (ActorKind::Worker, role_name)
        }
    };
    Actor { kind, id }
}

pub(super) fn mailbox_send(args: &Args) -> Result<String, String> {
    let scope = current_swarm_scope().ok_or(
        "mailbox_send needs a swarm run, and this call has no session context".to_string(),
    )?;
    let store = knowledge_store()?;
    let (run, role) = resolve(&store, &scope)?;

    let kind = match args.text_or("kind", "report") {
        "report" => MessageKind::Result,
        "status" => MessageKind::Status,
        "question" => MessageKind::Question,
        "checkpoint" => MessageKind::Checkpoint,
        "note" | "message" => MessageKind::Message,
        other => {
            return Err(format!(
                "kind must be report, status, question, checkpoint or note (got '{other}')"
            ))
        }
    };

    // `to` names a peer role inside this run. Default: the orchestrator, because a
    // worker's only reader is the leader — a worker cannot receive one itself.
    let recipient = match args.text_or("to", "") {
        "" | "orchestrator" | "leader" => Recipient {
            kind: RecipientKind::Orchestrator,
            id: run.orchestrator_session_id.clone(),
        },
        role_name => Recipient {
            kind: RecipientKind::Worker,
            id: role_name.to_string(),
        },
    };

    let body = args.text("body")?;
    let subject = args.text_or("subject", "");
    let message_id = MessageId::new_v7().map_err(|error| format!("{error:#}"))?;
    let message = NewMessage {
        message_id,
        run_id: mailbox::RunId::new(run.id.clone()).map_err(|error| format!("{error:#}"))?,
        task_id: None,
        worker_id: None,
        attempt_id: None,
        kind,
        recipient: recipient.clone(),
        correlation_id: None,
        payload: serde_json::json!({ "subject": subject, "body": body }),
    };

    let mailbox = SqliteMailbox::new(
        store,
        mailbox::RunId::new(run.id.clone()).map_err(|error| format!("{error:#}"))?,
    );
    let actor = sender(&scope, role);
    let receipt = mailbox
        .send(&actor, message)
        .map_err(|error| format!("sending to the run mailbox: {error:#}"))?;
    let seq = receipt.recipient_seq.unwrap_or_default();
    if !matches!(receipt.status, mailbox::ReceiptStatus::Accepted) {
        return Ok(format!(
            "The mailbox already had this message (seq {seq}); nothing was duplicated."
        ));
    }
    Ok(format!(
        "Sent to {} [{}], seq {seq}{}.",
        if recipient.kind == RecipientKind::Orchestrator {
            "the orchestrator".to_string()
        } else {
            format!("worker '{}'", recipient.id)
        },
        message_kind_name(kind),
        if subject.is_empty() {
            String::new()
        } else {
            format!(", subject '{subject}'")
        }
    ))
}

fn message_kind_name(kind: MessageKind) -> &'static str {
    match kind {
        MessageKind::Result => "report",
        MessageKind::Status => "status",
        MessageKind::Question => "question",
        MessageKind::Checkpoint => "checkpoint",
        _ => "message",
    }
}

pub(super) fn mailbox_recv(args: &Args) -> Result<String, String> {
    let scope = current_swarm_scope().ok_or(
        "mailbox_recv needs a swarm run, and this call has no session context".to_string(),
    )?;
    let store = knowledge_store()?;
    let (run, role) = resolve(&store, &scope)?;
    if role != Role::Orchestrator {
        // The tool list already withholds `mailbox_recv` from workers; this is the
        // second lock, because a replayed transcript can name a tool that a config
        // change removed.
        return Err(
            "only the run's orchestrator reads the mailbox: a worker reports to it and never \
             reads its peers"
                .to_string(),
        );
    }
    let limit = args.count("limit", 20).min(50);

    let recipient = Recipient {
        kind: RecipientKind::Orchestrator,
        id: run.orchestrator_session_id.clone(),
    };
    let run_id = mailbox::RunId::new(run.id.clone()).map_err(|error| format!("{error:#}"))?;
    let mailbox = SqliteMailbox::new(store, run_id);
    let (envelopes, cursor) = mailbox
        .receive_next(&recipient, limit)
        .map_err(|error| format!("reading the run mailbox: {error:#}"))?;

    if envelopes.is_empty() {
        return Ok(format!(
            "Nothing new in the run mailbox (read up to seq {}).",
            cursor.seq()
        ));
    }
    let mut out = String::new();
    for envelope in &envelopes {
        let subject = envelope
            .payload
            .get("subject")
            .and_then(Value::as_str)
            .unwrap_or("");
        let body = envelope
            .payload
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or("");
        out.push_str(&format!(
            "[{} from {}:{} seq {}] {} {}\n",
            message_kind_name(envelope.kind),
            envelope.sender_kind,
            envelope.sender_id,
            envelope.recipient_seq,
            if subject.is_empty() {
                String::new()
            } else {
                format!("{subject}:")
            },
            body
        ));
    }
    Ok(format!(
        "{} message(s), read up to seq {}:\n{}",
        envelopes.len(),
        cursor.seq(),
        out.trim_end()
    ))
}
