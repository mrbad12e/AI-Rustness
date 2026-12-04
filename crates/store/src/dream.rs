//! "Dreaming": an offline pass that curates notes into memory.
//!
//! This is deliberately *not* compaction. Compaction reads one live context
//! window and produces a lossy summary that replaces history; its job is to fit a
//! budget, and forgetting is acceptable. Dreaming reads the whole corpus of notes
//! and produces a small set of durable facts; its job is to be correct, and
//! corrupting knowledge is not acceptable. They share only the one-shot request
//! path (`chat::complete_responses`), and the binary runs both.
//!
//! The pass is split so it can be tested without a network:
//!
//! 1. [`select_candidates`] picks notes that are old enough and not already
//!    covered by memory.
//! 2. [`build_prompt`] renders the curation request.
//! 3. [`parse_verdicts`] reads the model's answer into [`Verdict`]s.
//! 4. [`apply`] writes them: promote, merge into an existing memory, or discard.
//!
//! Every verdict is applied as a *supersede*, never a delete, so a bad night of
//! dreaming can be undone by reading the note it replaced.

use anyhow::{Context, Result};
use crate::{Memory, MemoryStore, Note, Store};

/// How many notes one pass will consider. Curation quality drops as the list
/// grows, and an unbounded pass can silently rewrite a large amount of memory.
pub const MAX_CANDIDATES: usize = 24;

/// Notes younger than this are left alone: a note is evidence, and evidence from
/// the session that is still running has not settled yet.
pub const SETTLE_HOURS: i64 = 12;

/// One note considered by the pass, paired with the memories that might already
/// cover it.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub note: Note,
    /// Memories whose text overlaps the note, so the model can merge instead of
    /// adding a near-duplicate.
    pub related: Vec<Memory>,
}

/// What the model decided about one note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Worth keeping: write it to memory (or merge into an existing entry).
    Promote {
        note_id: String,
        body: String,
        kind: String,
        /// When set, the target memory is updated instead of a new row created.
        merge_into: Option<String>,
    },
    /// Not durable: leave the note as a note. It is not deleted, only declined.
    Discard { note_id: String, reason: String },
}

impl Verdict {
    pub fn note_id(&self) -> &str {
        match self {
            Verdict::Promote { note_id, .. } | Verdict::Discard { note_id, .. } => note_id,
        }
    }
}

/// Pick the notes this pass should look at.
///
/// `cutoff_iso` is passed in rather than read from a clock so the selection is
/// deterministic under test. Notes already superseded or already represented in
/// memory are skipped. `memory` is the entry set that can be merged into, read from
/// the files in `project` (the pass must see hand-edited entries too).
pub fn select_candidates(
    store: &Store,
    memory: &MemoryStore,
    cutoff_iso: &str,
    limit: usize,
) -> Result<Vec<Candidate>> {
    let limit = limit.min(MAX_CANDIDATES);
    let notes = store.list_promotable_notes(cutoff_iso, limit)?;
    let mut candidates = Vec::with_capacity(notes.len());
    for note in notes {
        // Cluster on the *subject* (a path or symbol) when there is one: it is a
        // stable identifier, so two notes about the same file reliably find each
        // other. Falling back to the whole body would AND every word of a sentence
        // and match nothing.
        let query = if note.subject.trim().is_empty() {
            longest_words(&note.body, 3)
        } else {
            note.subject.clone()
        };
        let related = if query.trim().is_empty() {
            Vec::new()
        } else {
            memory
                .search_any(&query, 3)
                .into_iter()
                .map(|hit| hit.memory)
                .collect()
        };
        candidates.push(Candidate { note, related });
    }
    Ok(candidates)
}

/// The longest whitespace-separated words, used as a cluster key when a note has
/// no subject. Longer words are the more distinctive ones.
fn longest_words(text: &str, count: usize) -> String {
    let mut words: Vec<&str> = text
        .split_whitespace()
        .filter(|word| word.chars().any(char::is_alphanumeric))
        .collect();
    words.sort_by_key(|word| std::cmp::Reverse(word.len()));
    words
        .into_iter()
        .take(count)
        .collect::<Vec<_>>()
        .join(" ")
}

/// The curation instructions. Kept explicit about what is *not* durable: the
/// common failure is promoting a task-local detail ("the test I am running")
/// into permanent context.
pub const DREAM_SYSTEM_PROMPT: &str = "\
You curate long-term memory for a coding assistant. You are given numbered notes \
recorded during past working sessions, each with related memories that already exist.

Decide for each note whether it is worth injecting into the system prompt of EVERY \
future session. That is expensive, so the bar is high.

Promote only facts that are durable and non-obvious:
- verified build, test, or run commands with their real behaviour
- constraints and gotchas that will bite again
- decisions together with the reason they were made
- where something lives when it is expensive to find

Discard:
- anything already covered by a related memory (unless it needs correcting)
- task-local state: what was being worked on, branch names, progress notes
- anything unverified, speculative, or that may already be stale
- secrets, tokens, keys, or personal data — never promote these

Reply with one line per note, no prose, in exactly this form:
PROMOTE <n> | <kind> | <the durable fact, one or two sentences>
MERGE <n> INTO <memory-id> | <kind> | <the corrected fact>
DISCARD <n> | <short reason>
";

/// Render the user message: the candidate notes and their related memories.
pub fn build_prompt(candidates: &[Candidate]) -> String {
    let mut out = String::from("Notes to review:\n\n");
    for (index, candidate) in candidates.iter().enumerate() {
        out.push_str(&format!(
            "[{}] kind={} created={} hits={}\n{}\n",
            index + 1,
            candidate.note.kind,
            candidate.note.created_at,
            candidate.note.hits,
            candidate.note.body.trim()
        ));
        if !candidate.note.subject.is_empty() {
            out.push_str(&format!("    subject: {}\n", candidate.note.subject));
        }
        if !candidate.related.is_empty() {
            out.push_str("    related memory:\n");
            for memory in &candidate.related {
                out.push_str(&format!("      {} [{}]: {}\n", memory.id, memory.kind, memory.body));
            }
        }
        out.push('\n');
    }
    out.push_str(
        "Answer with one line per note using the PROMOTE / MERGE / DISCARD forms. \
         Discard anything you are unsure about.\n",
    );
    out
}

/// Parse the model's reply into verdicts.
///
/// Unknown or malformed lines are skipped rather than inferred: a pass that
/// guessed would turn a garbled reply into permanent memory. A note with no
/// verdict is simply not promoted this time, which is the safe default.
pub fn parse_verdicts(reply: &str, candidates: &[Candidate]) -> Vec<Verdict> {
    let mut verdicts = Vec::new();
    for line in reply.lines() {
        let line = line.trim().trim_start_matches(['-', '*', ' ']).trim();
        if line.is_empty() {
            continue;
        }
        if let Some(verdict) = parse_line(line, candidates) {
            // One verdict per note, first wins: a model that answers twice must not
            // produce conflicting writes.
            if !verdicts.iter().any(|seen: &Verdict| seen.note_id() == verdict.note_id()) {
                verdicts.push(verdict);
            }
        }
    }
    verdicts
}

fn parse_line(line: &str, candidates: &[Candidate]) -> Option<Verdict> {
    let upper = line.to_uppercase();
    if upper.starts_with("PROMOTE") {
        let (index, rest) = number_after(&upper, line, "PROMOTE")?;
        let note_id = candidates.get(index.checked_sub(1)?)?.note.id.clone();
        let (kind, body) = split_kind_body(rest)?;
        return Some(Verdict::Promote {
            note_id,
            body,
            kind,
            merge_into: None,
        });
    }
    if upper.starts_with("MERGE") {
        let (index, rest) = number_after(&upper, line, "MERGE")?;
        let note_id = candidates.get(index.checked_sub(1)?)?.note.id.clone();
        // `MERGE <n> INTO <id> | kind | body`
        let into_at = rest.to_uppercase().find("INTO")?;
        let target_and_rest = rest[into_at + 4..].trim();
        let (target, after) = target_and_rest.split_once('|')?;
        let (kind, body) = split_kind_body(after)?;
        return Some(Verdict::Promote {
            note_id,
            body,
            kind,
            merge_into: Some(target.trim().to_string()),
        });
    }
    if upper.starts_with("DISCARD") {
        let (index, rest) = number_after(&upper, line, "DISCARD")?;
        let note_id = candidates.get(index.checked_sub(1)?)?.note.id.clone();
        let reason = rest.trim().trim_start_matches('|').trim().to_string();
        return Some(Verdict::Discard { note_id, reason });
    }
    None
}

/// Split `"<number> ..."` into the number and the remainder, keeping the original
/// casing from `original` (the uppercase copy is only for prefix matching).
fn number_after<'a>(upper: &str, original: &'a str, prefix: &str) -> Option<(usize, &'a str)> {
    let rest = original.get(prefix.len()..)?.trim_start();
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() || !upper.starts_with(prefix) {
        return None;
    }
    let number: usize = digits.parse().ok()?;
    Some((number, rest[digits.len()..].trim_start()))
}

/// Split `"| kind | body"` or `"| kind | body"`-less forms into kind and body.
fn split_kind_body(rest: &str) -> Option<(String, String)> {
    let rest = rest.trim().trim_start_matches('|').trim();
    let (kind, body) = match rest.split_once('|') {
        Some((kind, body)) => (kind.trim(), body.trim()),
        None => ("fact", rest),
    };
    if body.is_empty() {
        return None;
    }
    let kind = if kind.is_empty() { "fact" } else { kind };
    Some((kind.to_string(), body.to_string()))
}

/// Result of applying a set of verdicts.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Applied {
    pub promoted: usize,
    pub merged: usize,
    pub discarded: usize,
    /// Verdicts that could not be applied, with the reason. Reported rather than
    /// swallowed: a silent failure here looks exactly like "nothing to promote".
    pub failed: Vec<String>,
}

/// Write the verdicts to the memory files.
///
/// Promotions create a file from the note; merges rewrite the target file and keep
/// the old body reachable through the note it replaced. Either way the note is
/// superseded rather than deleted. Discards leave the note alone: it stays
/// available to `note_search` and to a later pass.
pub fn apply(
    store: &Store,
    memory: &MemoryStore,
    candidates: &[Candidate],
    verdicts: &[Verdict],
) -> Result<Applied> {
    let mut applied = Applied::default();
    for verdict in verdicts {
        let Some(candidate) = candidates.iter().find(|c| c.note.id == verdict.note_id()) else {
            applied
                .failed
                .push(format!("{}: unknown note", verdict.note_id()));
            continue;
        };
        match verdict {
            Verdict::Discard { .. } => {
                applied.discarded += 1;
            }
            Verdict::Promote {
                body,
                kind,
                merge_into,
                ..
            } => {
                // Project facts stay project-scoped; the note's subject is not enough
                // to prove a fact is true everywhere.
                let scope = if candidate.note.subject.is_empty() {
                    "global"
                } else {
                    "project"
                };
                let result = match merge_into {
                    Some(target) => memory
                        .update(target, body, Some(kind))
                        .map(|_| "merged"),
                    None => memory
                        .add(
                            scope,
                            kind,
                            body,
                            &candidate.note.subject,
                            Some(&candidate.note.id),
                        )
                        .map(|entry| {
                            // Supersede the note so it is not promoted again.
                            let _ = store.supersede_note(&candidate.note.id, &entry.id);
                            "promoted"
                        }),
                };
                match result {
                    Ok("merged") => {
                        if let Some(target) = merge_into {
                            let _ = store.supersede_note(&candidate.note.id, target);
                        }
                        applied.merged += 1;
                    }
                    Ok(_) => applied.promoted += 1,
                    Err(error) => applied.failed.push(format!(
                        "{}: {}",
                        candidate.note.id,
                        // A write failure names the path, which would be the whole
                        // project directory on a permissions error; keep it short.
                        format!("{:#}", error).replace('\n', " ")
                    )),
                }
            }
        }
    }
    Ok(applied)
}

/// ISO-8601 cutoff for [`select_candidates`], computed by SQLite so it matches
/// the stored timestamp format exactly.
pub fn settle_cutoff(store: &Store, hours: i64) -> Result<String> {
    let cutoff = store
        .settle_cutoff_iso(hours)
        .context("computing the settle cutoff")?;
    Ok(cutoff)
}