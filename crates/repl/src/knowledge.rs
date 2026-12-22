//! The two knowledge commands that need a chat client: `/clear` and `/memorize`.
//!
//! They are shaped differently on purpose, because they destroy different things.
//!
//! `/clear` ends a session, so the file it leaves behind is the only record of the
//! work. It therefore runs as an ordinary **tool turn**: the model revises
//! `HANDOFF.md` with `str_replace`, one section at a time, and the session's own
//! `ask_tool("str_replace")` rule makes the user approve each edit. A single
//! whole-file `write_file` of that file is exactly where a mistake is
//! unrecoverable, so it is not what this does. The turn belongs to the front end
//! (the REPL streams it to stdout, the TUI through its permission panel), which is
//! why this module owns only the preparation, the verification, and the plan.
//!
//! `/memorize` rearranges memory files, which is a rearrangement rather than an act
//! on the working tree, so it stays a one-shot tool-less request — the same seam
//! `/dream` and `/compact` use — and its plan is shown for confirmation before
//! anything is written.
//!
//! Both live in `repl` rather than in the front ends because `chat-tui` depends on
//! `repl`: the transcript window a TUI `/memorize` reads must be the one a REPL
//! `/memorize` reads.

use anyhow::Result;
use chat::{ChatMessage, ChatObserver};
use reqwest::Client;
use store::{Session, Store};

use app::memorize;

/// The transcript tail a `/clear` or `/memorize` pass should read.
///
/// Deliberately not the whole history. Compaction already folded everything older
/// than `compacted_until` into the session summary — which carries the mechanical
/// `FILES TOUCHED` / `COMMANDS RUN` lines — so the tail plus the summary covers the
/// session in a bounded window. Feeding the raw transcript instead would make a
/// long session cost more than the context it is trying to free.
///
/// The boundary is a `seq`, which counts *stored* rows, while `history` also holds
/// the leading system prompt and — when compacted — the summary message that
/// `history_from_session` re-inserted. The offset by the system message is what
/// lines the two up; without it the tail would start one message too early and
/// hand the model the summary twice.
pub fn recent_context(session: &Session, history: &[ChatMessage]) -> (String, String) {
    let summary = session.context_summary.clone();
    let boundary = session.compacted_until;
    let offset = usize::from(history.first().is_some_and(|message| message.is_system()));
    let tail: Vec<ChatMessage> = if boundary < 0 {
        history.to_vec()
    } else {
        history
            .iter()
            .enumerate()
            .filter(|(index, _)| *index >= offset)
            .filter(|(index, _)| (*index as i64 - offset as i64) > boundary)
            .map(|(_, message)| message.clone())
            .collect()
    };
    (summary, context::transcript(&tail))
}

/// The document the model reads for a `/clear`: the session summary plus the tail.
///
/// The summary is prepended rather than appended because it is the older half, and
/// because a reader that stops early still gets the goal.
pub fn clear_document(session: &Session, history: &[ChatMessage]) -> String {
    let (summary, transcript) = recent_context(session, history);
    if summary.trim().is_empty() {
        transcript
    } else {
        format!(
            "Session summary so far:\n{}\n\n{transcript}",
            summary.trim()
        )
    }
}

/// `/memorize <task>`, stage 1: orient, gather, and request a plan.
///
/// Separate from [`run_memorize`] because the TUI cannot block on stdin to ask for
/// confirmation: it shows the plan in its transcript and takes the `y` from the
/// input line, so it needs the plan as a value rather than inside a callback.
#[allow(clippy::too_many_arguments)]
pub async fn plan_memorize(
    client: &Client,
    session: &Session,
    api_key: &str,
    store: &Store,
    history: &[ChatMessage],
    task: &str,
    observer: &mut dyn ChatObserver,
) -> Result<(memorize::Plan, memorize::Orientation)> {
    let memory = store::MemoryStore::new(chat::launch_dir());
    let (summary, transcript) = recent_context(session, history);
    let mut usage = None;
    let planned = memorize::run_memorize(
        client,
        session,
        api_key,
        store,
        &memory,
        task,
        &summary,
        &transcript,
        observer,
        &mut usage,
    )
    .await;
    // Recorded even when the pass fails its parse: the request was made and paid
    // for, and a cost report that only counts successful passes would understate
    // a repeated failure — which is exactly when a user looks at `/cost`.
    if let Some(usage) = usage.filter(|usage| usage.is_reported()) {
        store.record_usage(
            &session.id,
            store::RequestKind::Memorize,
            &session.model,
            usage.input,
            usage.output,
        )?;
    }
    planned
}

/// `/memorize`, stage 2: apply a plan the user approved.
///
/// `memory` is passed in rather than built from the launch directory so the TUI can
/// capture the handle with the plan (a later `/memorize` in another project must
/// not apply this plan to that project's entries) and so a test can point it at a
/// temp directory.
pub fn apply_memorize(
    store: &Store,
    memory: &store::MemoryStore,
    plan: &memorize::Plan,
) -> Result<memorize::Applied> {
    memorize::apply(store, memory, plan)
}

/// `/memorize`, both stages, for a front end that can ask on stdin.
///
/// The plan is applied only when `approved` says so. Retiring moves a file into
/// `.trash/`, but a `REWRITE` overwrites a body the user may have written by hand,
/// and `.agents/` is git-ignored, so there is no undo beyond the trash.
///
/// `show` and `approved` are separate closures rather than one that both prints and
/// asks, because the TUI shows the plan through its transcript and asks for a `y`
/// in the input line (the `/skill remove` shape) instead of blocking on stdin.
#[allow(clippy::too_many_arguments)]
pub async fn run_memorize(
    client: &Client,
    session: &Session,
    api_key: &str,
    store: &Store,
    history: &[ChatMessage],
    task: &str,
    observer: &mut dyn ChatObserver,
    show: &mut dyn FnMut(&[String]) -> Result<()>,
    approved: &mut dyn FnMut() -> Result<bool>,
) -> Result<memorize::Applied> {
    let (plan, orientation) =
        plan_memorize(client, session, api_key, store, history, task, observer).await?;
    let lines = memorize::plan_lines(&plan, &orientation);
    show(&lines)?;
    if !approved()? {
        observer.info("Nothing was changed.");
        return Ok(memorize::Applied::default());
    }
    let memory = store::MemoryStore::new(chat::launch_dir());
    let applied = apply_memorize(store, &memory, &plan)?;
    for line in memorize::report_lines(&applied) {
        observer.info(&line);
    }
    Ok(applied)
}
