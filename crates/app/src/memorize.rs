//! `/memorize`: the on-demand memory pass.
//!
//! `/dream` is a periodic sweep over the *notes table*: it reads the whole corpus,
//! is gated on settle time, and can run with nobody watching. `/memorize` is the
//! opposite end of the same axis — it is explicit, it reads *this session's* work
//! plus what recall turns up, and its job is not to add entries. Adding entries is
//! what the harness already does too well: `.agents/memory/` fills up, the 2 000
//! character injection budget drops most of it, and the model never learns anything
//! from a set it can only partly see. A pass that can only add is a pass that
//! eventually makes memory worse.
//!
//! So the four stages are deliberately asymmetric:
//!
//! 1. **Orient** — code lists every live entry with its injected one-liner and the
//!    budget usage. This is the picture the model needs before it can decide that
//!    two entries are the same fact.
//! 2. **Gather** — code collects the signal: the session's compaction summary, the
//!    transcript after the compaction boundary, and `recall` / `note_search` /
//!    `memory_search` results for the task's terms. Doing this in code rather than
//!    with tools keeps the pass a single tool-less request, which is what makes it
//!    safe to run from a front end that owns no approver.
//! 3. **Consolidate** — one model request produces a plan: promote, merge, rewrite,
//!    retag, retire.
//! 4. **Prune** — code applies the plan. Retiring *moves* the file into
//!    `.agents/memory/.trash/` rather than deleting it: `.agents/` is git-ignored,
//!    so a deleted memory has no history to recover from.
//!
//! The plan is applied only after `confirm`, because it rewrites files the user
//! wrote by hand and a `RETIRE` is the one verdict that removes something from
//! every future prompt.

use anyhow::{Context, Result};
use chat::ChatObserver;
use store::{Memory, MemoryStore, Store};

/// How many entries one pass may consider. Orient is bounded for the same reason
/// `/dream`'s candidate list is: past a couple of dozen entries the model starts
/// answering about the wrong one.
pub const MAX_ENTRIES: usize = 40;

/// Cap on the gathered transcript, so one request stays bounded.
pub const MAX_TRANSCRIPT_CHARS: usize = 24_000;

/// Cap on each gathered excerpt list.
const MAX_SIGNAL_ITEMS: usize = 8;

/// Cap on the task text carried into the prompt.
const MAX_TASK_CHARS: usize = 2_000;

/// The memory side of one pass: the live entries plus their budget usage.
#[derive(Debug, Clone, PartialEq)]
pub struct Orientation {
    pub entries: Vec<Memory>,
    /// The rendered block's size, which is what the budget actually governs.
    pub block_chars: usize,
    pub budget: usize,
    /// Files that exist but could not be parsed. Reported, never silently dropped:
    /// the user otherwise edits the others wondering why one has no effect.
    pub unreadable: Vec<String>,
}

impl Orientation {
    /// Whether the injected block is already inside its budget.
    pub fn within_budget(&self) -> bool {
        self.block_chars <= self.budget
    }
}

/// What the model decided to do about one existing entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Leave it exactly as it is.
    Keep { id: String },
    /// Rewrite in place: same file, same id, so `git` shows one changed sentence.
    Rewrite {
        id: String,
        summary: String,
        body: String,
        kind: Option<String>,
        subject: Option<String>,
    },
    /// Fold several entries into the first one, which survives with their ids
    /// recorded in its `merged_from` header.
    Merge {
        ids: Vec<String>,
        kind: String,
        subject: String,
        summary: String,
        body: String,
    },
    /// Change only the classification.
    Retag {
        id: String,
        kind: String,
        subject: String,
    },
    /// Stop injecting it. The file is moved to `.trash/`, not deleted.
    Retire { id: String, reason: String },
    /// A fact worth keeping that no entry holds yet.
    Promote {
        kind: String,
        scope: String,
        subject: String,
        summary: String,
        body: String,
    },
}

/// One pass's plan.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub verdicts: Vec<Verdict>,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.verdicts.is_empty()
    }
}

/// What applying a plan did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Applied {
    pub kept: usize,
    pub rewritten: usize,
    pub merged: usize,
    pub promoted: usize,
    pub retired: usize,
    pub retagged: usize,
    /// Verdicts that could not be applied, with the reason. Reported instead of
    /// folded into the counts: a failure that looks like success is worse than a
    /// failure.
    pub failed: Vec<String>,
}

impl Applied {
    /// Total entries changed in any way.
    pub fn changed(&self) -> usize {
        self.rewritten + self.merged + self.promoted + self.retired + self.retagged
    }
}

/// Stage 1: describe the live memory set.
pub fn orient(memory: &MemoryStore) -> Orientation {
    let (entries, unreadable) = memory.all_reported();
    // The *uncapped* size: `render_memory_block` stops adding lines once the budget
    // is spent, so measuring it would always report "within budget" and the pass
    // would never know the set it is being asked to fix is already overflowing.
    // System entries count here because they consume the same budget, but they are
    // left out of the editable set below: `/memorize` must not propose a change that
    // `MemoryStore` will refuse when the plan is applied.
    let block_chars = store::index_chars(&entries);
    let mut entries: Vec<_> = entries
        .into_iter()
        .filter(|memory| memory.scope != "system")
        .collect();
    // Bounded after sorting so the *same* entries are always considered for a
    // given set: a pass whose input shuffles cannot be reproduced.
    entries.sort_by(|left, right| left.id.cmp(&right.id));
    entries.truncate(MAX_ENTRIES);
    Orientation {
        entries,
        block_chars,
        budget: store::MEMORY_INJECT_MAX_CHARS,
        unreadable,
    }
}

/// Stage 2: everything the consolidation should see.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Signal {
    /// The session's compaction summary, when it has one.
    pub summary: String,
    /// Recent transcript lines.
    pub transcript: String,
    /// Earlier sessions that mention the task's terms.
    pub recall: Vec<String>,
    /// Notes that mention them.
    pub notes: Vec<String>,
}

/// Words from a task that are worth searching for: long enough to be distinctive,
/// and not an instruction word ("remember", "consolidate", …), because those match
/// every transcript ever stored.
fn task_terms(task: &str) -> Vec<String> {
    const STOP: &[&str] = &[
        "the",
        "and",
        "for",
        "with",
        "that",
        "this",
        "from",
        "into",
        "about",
        "them",
        "remember",
        "memorize",
        "consolidate",
        "memory",
        "prune",
        "gather",
        "orient",
        "please",
        "make",
        "into",
        "what",
        "when",
        "where",
        "which",
        "should",
        "would",
    ];
    let mut terms: Vec<String> = task
        .split(|c: char| {
            !(c.is_alphanumeric() || c == '_' || c == '-' || c == ':' || c == '/' || c == '.')
        })
        .filter(|word| word.chars().count() >= 4)
        .map(|word| word.trim_matches(['.', '/', ':']).to_string())
        .filter(|word| !word.is_empty())
        .filter(|word| !STOP.contains(&word.to_lowercase().as_str()))
        .collect();
    terms.dedup();
    terms.truncate(6);
    terms
}

/// Stage 2: build the signal.
///
/// `top` is the most recent transcript tail, already rendered — the caller owns
/// it because the front ends hold the live history. Deriving the recall and note
/// queries happens here so both front ends search identically.
pub fn gather(store: &Store, task: &str, summary: &str, transcript: &str) -> Signal {
    let terms = task_terms(task);
    let query = terms.join(" ");
    let mut signal = Signal {
        summary: summary.trim().to_string(),
        transcript: transcript.chars().take(MAX_TRANSCRIPT_CHARS).collect(),
        ..Signal::default()
    };
    if query.trim().is_empty() {
        return signal;
    }
    // Each source is best-effort: a missing index or an FTS quirk must not fail a
    // pass whose only job is to rearrange some files.
    if let Ok(hits) = store.recall(&query, MAX_SIGNAL_ITEMS) {
        for hit in hits {
            signal.recall.push(format!(
                "{} ({}, {}): {}",
                hit.title, hit.role, hit.created_at, hit.excerpt
            ));
        }
    }
    if let Ok(hits) = store.search_notes(&query, MAX_SIGNAL_ITEMS) {
        for hit in hits {
            signal.notes.push(format!(
                "{} [{}]{}: {}",
                store::short_id(&hit.note.id),
                hit.note.kind,
                if hit.note.subject.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", hit.note.subject)
                },
                hit.note.body.replace('\n', " ")
            ));
        }
    }
    signal
}

/// The consolidation instructions.
///
/// The framing is "shrink first". Every previous instruction the model has seen
/// about memory says to add to it, so a pass that does not say otherwise produces
/// four more entries and calls it consolidation.
pub const MEMORIZE_SYSTEM_PROMPT: &str = "\
You maintain the long-term memory of a coding assistant. Memory is a set of small \
files, one fact each, that is injected into the system prompt of every future \
session. That injection has a hard character budget, so entries compete: adding a \
memory is never free, and a set over the budget silently loses whatever does not fit.

You are given the current entries, the usage against the budget, and the signal from \
the work just done.

Your job is to leave the set SMALLER and BETTER. Prefer merging and rewriting over \
adding. An entry that duplicates another, states the same fact twice from different \
angles, no longer matches the code, or describes task-local progress should be \
merged, rewritten, or retired.

Reply with one line per decision and nothing else:

KEEP <id>
REWRITE <id> | <kind> | <subject> | <one-line summary> | <body>
MERGE <id>,<id>[,<id>…] | <kind> | <subject> | <one-line summary> | <body>
RETAG <id> | <kind> | <subject>
RETIRE <id> | <reason>
PROMOTE <kind> | <scope> | <subject> | <one-line summary> | <body>

Rules:
- The summary line is what every future session carries: one sentence, under 120 \
characters, stating the fact rather than naming its topic.
- The body is read only on demand: put the symptom, cause, fix, and how to verify \
there, briefly.
- MERGE keeps the FIRST id's file and retires the others into it. Only merge entries \
that state the same fact.
- RETIRE for anything that is now wrong, was a task-local note, or is covered \
elsewhere. A retired entry is recoverable, but it stops being injected.
- PROMOTE only for a durable fact the signal shows and no entry holds. Never promote \
secrets, tokens, or personal data.
- Never invent a fact the signal does not support.
";

/// Stage 3 input: the whole document the model reads.
pub fn build_prompt(task: &str, orientation: &Orientation, signal: &Signal) -> String {
    let mut out = String::from(MEMORIZE_SYSTEM_PROMPT);
    out.push_str("\n\nTask as the user gave it:\n");
    out.push_str(&task.chars().take(MAX_TASK_CHARS).collect::<String>());

    out.push_str(&format!(
        "\n\nCurrent entries: {} ({} / {} chars of the prompt budget{})\n\n",
        orientation.entries.len(),
        orientation.block_chars,
        orientation.budget,
        if orientation.within_budget() {
            ""
        } else {
            " — OVER BUDGET, so entries are already being dropped"
        }
    ));
    if orientation.entries.is_empty() {
        out.push_str("(no entries yet)\n");
    }
    for entry in &orientation.entries {
        out.push_str(&format!(
            "ID {}\n  kind: {}  scope: {}\n  subject: {}\n  summary: {}\n  body: {}\n\n",
            entry.id,
            entry.kind,
            entry.scope,
            if entry.subject.is_empty() {
                "-"
            } else {
                &entry.subject
            },
            entry.injected_line(),
            entry.body.replace('\n', " "),
        ));
    }
    for problem in &orientation.unreadable {
        out.push_str(&format!("(unreadable memory file: {problem})\n"));
    }

    if !signal.summary.trim().is_empty() {
        out.push_str(&format!(
            "\nSession summary so far:\n{}\n",
            signal.summary.trim()
        ));
    }
    if !signal.notes.is_empty() {
        out.push_str("\nNotes that mention this task (uncurated, may be wrong):\n");
        for note in &signal.notes {
            out.push_str(&format!("- {note}\n"));
        }
    }
    if !signal.recall.is_empty() {
        out.push_str("\nEarlier sessions that mention it:\n");
        for hit in &signal.recall {
            out.push_str(&format!("- {hit}\n"));
        }
    }
    if !signal.transcript.trim().is_empty() {
        out.push_str("\nRecent transcript:\n");
        out.push_str(signal.transcript.trim());
        out.push('\n');
    }
    out.push_str(
        "\nAnswer with the KEEP / REWRITE / MERGE / RETAG / RETIRE / PROMOTE lines only. \
         An entry you say nothing about is kept unchanged.\n",
    );
    out
}

/// Stage 3: parse the reply.
///
/// Unknown or malformed lines are skipped rather than guessed at, for the same
/// reason `/dream` refuses to guess: these verdicts rewrite permanent context. A
/// `REWRITE` or `MERGE` with no body is dropped, because there would be nothing
/// durable to write.
pub fn parse_plan(reply: &str, orientation: &Orientation) -> Plan {
    let mut verdicts: Vec<Verdict> = Vec::new();
    for line in reply.lines() {
        let line = line.trim().trim_start_matches(['-', '*', ' ']).trim();
        if line.is_empty() {
            continue;
        }
        let Some(verdict) = parse_line(line, orientation) else {
            continue;
        };
        // One verdict per entry, first wins: a model that answers twice about the
        // same id must not produce two conflicting writes in one pass.
        if verdict_ids(&verdict)
            .iter()
            .any(|id| verdicts.iter().any(|seen| verdict_ids(seen).contains(id)))
        {
            continue;
        }
        verdicts.push(verdict);
    }
    Plan { verdicts }
}

/// The entry ids a verdict touches.
fn verdict_ids(verdict: &Verdict) -> Vec<String> {
    match verdict {
        Verdict::Keep { id }
        | Verdict::Rewrite { id, .. }
        | Verdict::Retag { id, .. }
        | Verdict::Retire { id, .. } => vec![id.clone()],
        Verdict::Merge { ids, .. } => ids.clone(),
        Verdict::Promote { .. } => Vec::new(),
    }
}

fn parse_line(line: &str, orientation: &Orientation) -> Option<Verdict> {
    let upper = line.to_uppercase();
    let resolve = |reference: &str| -> Option<String> {
        let reference = reference.trim();
        if reference.is_empty() {
            return None;
        }
        orientation
            .entries
            .iter()
            .find(|entry| entry.id == reference)
            .or_else(|| {
                // A model may echo the short handle it was shown, or a unique prefix.
                orientation
                    .entries
                    .iter()
                    .find(|entry| entry.id.starts_with(reference))
            })
            .or_else(|| {
                orientation
                    .entries
                    .iter()
                    .find(|entry| store::short_id(&entry.id) == reference)
            })
            .map(|entry| entry.id.clone())
    };

    if upper.starts_with("KEEP") {
        let rest = &line["KEEP".len()..];
        return Some(Verdict::Keep { id: resolve(rest)? });
    }
    if upper.starts_with("PROMOTE") {
        let rest = &line["PROMOTE".len()..];
        let fields = split_fields(rest, 5)?;
        let body = fields[4].trim().to_string();
        if body.is_empty() {
            // There is nothing durable to write, so the line is dropped rather than
            // turned into an empty entry.
            return None;
        }
        return Some(Verdict::Promote {
            kind: nonempty(&fields[0]).unwrap_or_else(|| "fact".to_string()),
            scope: match nonempty(&fields[1]).as_deref() {
                Some("global") => "global".to_string(),
                Some("project") => "project".to_string(),
                // The safe default is the narrow one: a fact that turns out to be
                // global can be moved, but a global entry reaches every project.
                _ => "project".to_string(),
            },
            subject: fields[2].trim().to_string(),
            summary: fields[3].trim().to_string(),
            body,
        });
    }
    if upper.starts_with("MERGE") {
        let rest = &line["MERGE".len()..];
        let fields = split_fields(rest, 5)?;
        let ids: Vec<String> = fields[0]
            .split(',')
            .filter_map(|reference| resolve(reference))
            .collect();
        if ids.len() < 2 {
            // Merging one entry with nothing is a rewrite; with nothing resolvable
            // it is a malformed line. Both are better dropped than guessed at.
            return None;
        }
        let body = fields[4].trim().to_string();
        if body.is_empty() {
            return None;
        }
        return Some(Verdict::Merge {
            ids,
            kind: nonempty(&fields[1]).unwrap_or_else(|| "fact".to_string()),
            subject: fields[2].trim().to_string(),
            summary: fields[3].trim().to_string(),
            body,
        });
    }
    if upper.starts_with("REWRITE") {
        let rest = &line["REWRITE".len()..];
        let fields = split_fields(rest, 5)?;
        let id = resolve(&fields[0])?;
        let kind = nonempty(&fields[1]);
        let subject = nonempty(&fields[2]);
        let body = fields[4].trim().to_string();
        if body.is_empty() {
            return None;
        }
        return Some(Verdict::Rewrite {
            id,
            kind,
            subject,
            summary: fields[3].trim().to_string(),
            body,
        });
    }
    if upper.starts_with("RETAG") {
        let rest = &line["RETAG".len()..];
        let fields = split_fields(rest, 3)?;
        return Some(Verdict::Retag {
            id: resolve(&fields[0])?,
            kind: nonempty(&fields[1]).unwrap_or_else(|| "fact".to_string()),
            subject: fields[2].trim().to_string(),
        });
    }
    if upper.starts_with("RETIRE") {
        let rest = &line["RETIRE".len()..];
        let fields = split_fields(rest, 2)?;
        return Some(Verdict::Retire {
            id: resolve(&fields[0])?,
            reason: fields[1].trim().to_string(),
        });
    }
    None
}

fn nonempty(value: &str) -> Option<String> {
    let value = value.trim().trim_matches('"');
    if value.is_empty() || value == "-" {
        None
    } else {
        Some(value.to_string())
    }
}

/// Split `|`-separated fields, tolerating a leading `|` and requiring `count` of
/// them. Fewer than asked for is a malformed line, not a partly-usable one.
fn split_fields(rest: &str, count: usize) -> Option<Vec<String>> {
    let rest = rest.trim();
    let rest = rest.strip_prefix('|').unwrap_or(rest);
    // `splitn` so a body containing `|` (a pipeline, a table) is not truncated.
    let fields: Vec<String> = rest.splitn(count, '|').map(str::to_string).collect();
    (fields.len() == count).then_some(fields)
}

/// Stage 4: apply a plan.
///
/// Every write goes through the store's own helpers, so the invariants they
/// enforce (non-empty body, whole-file rename, unknown header keys preserved) hold
/// for this pass too.
pub fn apply(store: &Store, memory: &MemoryStore, plan: &Plan) -> Result<Applied> {
    let mut applied = Applied::default();
    for verdict in &plan.verdicts {
        let outcome = match verdict {
            Verdict::Keep { .. } => {
                applied.kept += 1;
                Ok(())
            }
            Verdict::Rewrite {
                id,
                summary,
                body,
                kind,
                subject,
            } => {
                let edit = store::EntryEdit {
                    body: body.clone(),
                    kind: kind.clone(),
                    summary: Some(summary.clone()),
                    subject: subject.clone(),
                    merged_from: Vec::new(),
                };
                memory
                    .update_full(id, &edit)
                    .map(|_| applied.rewritten += 1)
            }
            Verdict::Merge {
                ids,
                kind,
                subject,
                summary,
                body,
            } => merge(memory, ids, kind, subject, summary, body, &mut applied),
            Verdict::Retag { id, kind, subject } => {
                let Some(entry) = memory.find(id)? else {
                    applied.failed.push(format!("{id}: no such entry"));
                    continue;
                };
                let edit = store::EntryEdit {
                    body: entry.body.clone(),
                    kind: Some(kind.clone()),
                    summary: None,
                    subject: Some(subject.clone()),
                    merged_from: Vec::new(),
                };
                memory.update_full(id, &edit).map(|_| applied.retagged += 1)
            }
            Verdict::Retire { id, reason } => {
                memory.retire(id, reason).map(|_| applied.retired += 1)
            }
            Verdict::Promote {
                kind,
                scope,
                subject,
                summary,
                body,
            } => memory
                .add_full(scope, kind, body, subject, None, summary)
                .map(|_| applied.promoted += 1),
        };
        if let Err(error) = outcome {
            applied.failed.push(format!("{:#}", error));
        }
    }
    // An entry retired by a merge is folded by id, not by `memory.retire`, so the
    // failure list must not hide a merge that half-succeeded.
    let _ = store;
    Ok(applied)
}

/// Apply one merge: rewrite the surviving entry, then retire the absorbed ones.
///
/// The audit trail is carried in the surviving file's `merged_from` header, which
/// outlives the retired files — that matters because `.agents/` is git-ignored, so
/// the file is the only record.
fn merge(
    memory: &MemoryStore,
    ids: &[String],
    kind: &str,
    subject: &str,
    summary: &str,
    body: &str,
    applied: &mut Applied,
) -> Result<()> {
    let Some((surviving, absorbed)) = ids.split_first() else {
        return Ok(());
    };
    if body.trim().is_empty() {
        anyhow::bail!("MERGE for {} had no body", surviving);
    }
    let edit = store::EntryEdit {
        body: body.to_string(),
        kind: Some(kind.to_string()),
        summary: Some(summary.to_string()),
        subject: Some(subject.to_string()),
        merged_from: absorbed.to_vec(),
    };
    memory
        .update_full(surviving, &edit)
        .with_context(|| format!("merging into {surviving}"))?;
    applied.merged += 1;
    for id in absorbed {
        match memory.retire(id, &format!("merged into {surviving}")) {
            Ok(_) => applied.retired += 1,
            Err(error) => applied.failed.push(format!("{id}: {:#}", error)),
        }
    }
    Ok(())
}

/// Run the whole pass: orient, gather, request, parse, apply.
///
/// The request is tool-less by construction (`complete_responses` sends no
/// `tools` field), which is what makes this safe to call from a front end with no
/// approver installed and honest to describe as a rearrangement rather than a turn.
#[allow(clippy::too_many_arguments)]
pub async fn run_memorize(
    client: &reqwest::Client,
    session: &store::Session,
    api_key: &str,
    store: &Store,
    memory: &MemoryStore,
    task: &str,
    summary: &str,
    transcript: &str,
    observer: &mut dyn ChatObserver,
    usage: &mut Option<chat::TokenUsage>,
) -> Result<(Plan, Orientation)> {
    let orientation = orient(memory);
    let signal = gather(store, task, summary, transcript);
    observer.info(&format!(
        "Memorizing: {} entr{} using {} / {} chars of the prompt budget.",
        orientation.entries.len(),
        if orientation.entries.len() == 1 {
            "y"
        } else {
            "ies"
        },
        orientation.block_chars,
        orientation.budget
    ));
    let input = build_prompt(task, &orientation, &signal);
    let reply = chat::complete_responses(client, session, api_key, &input, usage)
        .await
        .context("requesting the consolidation plan")?;
    let plan = parse_plan(&reply, &orientation);
    if plan.is_empty() {
        // A reply this pass cannot parse must not look like "nothing to do": that
        // is indistinguishable from a healthy set, and the user asked for a change.
        anyhow::bail!(
            "the model's reply contained no usable decisions; nothing was changed. Expected \
             `KEEP <id>`, `REWRITE <id> | kind | subject | summary | body`, \
             `MERGE <id>,<id> | kind | subject | summary | body`, \
             `RETAG <id> | kind | subject`, `RETIRE <id> | reason`, or \
             `PROMOTE kind | scope | subject | summary | body` lines. Reply was:\n{}",
            reply.chars().take(500).collect::<String>()
        );
    }
    Ok((plan, orientation))
}

/// Render a plan for the human who has to approve it.
///
/// Shown *before* applying, because these are file rewrites on memory the user may
/// have written by hand, and a `RETIRE` removes something from every future
/// prompt. One line per verdict, prefixed by what it does.
pub fn plan_lines(plan: &Plan, orientation: &Orientation) -> Vec<String> {
    let mut lines = vec![format!(
        "{} entr{}, {} / {} chars of budget. Proposed plan ({} decision(s)):",
        orientation.entries.len(),
        if orientation.entries.len() == 1 {
            "y"
        } else {
            "ies"
        },
        orientation.block_chars,
        orientation.budget,
        plan.verdicts.len()
    )];
    let handle = |id: &str| store::short_id(id);
    for verdict in &plan.verdicts {
        match verdict {
            Verdict::Keep { id } => lines.push(format!("  keep     {}", handle(id))),
            Verdict::Rewrite {
                id,
                summary,
                kind,
                subject,
                ..
            } => lines.push(format!(
                "  rewrite  {} {}{} — {}",
                handle(id),
                kind.as_deref()
                    .map(|k| format!("[{k}] "))
                    .unwrap_or_default(),
                subject.as_deref().unwrap_or(""),
                summary
            )),
            Verdict::Merge {
                ids,
                summary,
                subject,
                ..
            } => lines.push(format!(
                "  merge    {} → {} ({}) — {}",
                ids.iter()
                    .map(|id| handle(id))
                    .collect::<Vec<_>>()
                    .join(", "),
                handle(&ids[0]),
                subject,
                summary
            )),
            Verdict::Retag { id, kind, subject } => {
                lines.push(format!("  retag    {} [{kind}] {subject}", handle(id)))
            }
            Verdict::Retire { id, reason } => {
                lines.push(format!("  retire   {} — {reason}", handle(id)))
            }
            Verdict::Promote {
                kind,
                scope,
                summary,
                ..
            } => lines.push(format!("  promote  [{kind}/{scope}] {summary}")),
        }
    }
    lines
}

/// Render what applying a plan actually did.
pub fn report_lines(applied: &Applied) -> Vec<String> {
    let mut lines = vec![format!(
        "Memorized: {} rewritten, {} merged into others, {} promoted, {} retagged, {} retired, \
         {} unchanged.",
        applied.rewritten,
        applied.merged,
        applied.promoted,
        applied.retagged,
        applied.retired,
        applied.kept
    )];
    if !applied.failed.is_empty() {
        lines.push(format!(
            "{} decision(s) could not be applied:",
            applied.failed.len()
        ));
        for failure in &applied.failed {
            lines.push(format!("  - {failure}"));
        }
    }
    lines
}

#[cfg(test)]
impl Plan {
    /// A plan that keeps everything, for a test that only cares about parsing.
    pub fn keep_all(orientation: &Orientation) -> Self {
        Self {
            verdicts: orientation
                .entries
                .iter()
                .map(|entry| Verdict::Keep {
                    id: entry.id.clone(),
                })
                .collect(),
        }
    }
}
