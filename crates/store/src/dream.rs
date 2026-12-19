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
use serde_json::{Map, Value};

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
    words.into_iter().take(count).collect::<Vec<_>>().join(" ")
}

/// The curation instructions. Kept explicit about what is *not* durable: the
/// common failure is promoting a task-local detail ("the test I am running")
/// into permanent context.
///
/// The JSON shape is the one `/dream` declares as a response schema (see
/// `app::dream::verdict_format`): naming it here too means a provider that refused
/// the schema still answers in the shape [`parse_json_verdicts`] reads. The line
/// form stays documented and parsed for the same reason.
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

Reply with one JSON object and nothing else:

{\"verdicts\": [{\"note\": \"<n>\", \"action\": \"promote\" | \"merge\" | \"discard\", \
\"kind\": \"fact\" | \"gotcha\" | \"decision\", \"body\": \"<the durable fact, one or two \
sentences>\", \"merge_into\": \"<memory-id, only for merge>\", \"reason\": \"<short reason, \
only for discard>\"}]}

`note` is the [n] number shown for the note. Omit a field that does not apply rather \
than inventing a value. If JSON is not possible, the equivalent lines are accepted:

PROMOTE <n> | <kind> | <the durable fact, one or two sentences>
MERGE <n> INTO <memory-id> | <kind> | <the corrected fact>
DISCARD <n> | <short reason>
";

/// The schema [`DREAM_SYSTEM_PROMPT`] asks for, as a structured-output format.
///
/// It lives here, beside the parser, because the two have to agree: a schema that
/// renamed `body` would produce a reply [`parse_json_verdicts`] silently skips, and
/// the pass would report "no usable verdicts" against a model that complied
/// perfectly. `crates/app/test/knowledge/schema.rs` pins that agreement.
///
/// **Lenient, not strict.** `strict` on OpenAI requires every property to be listed
/// in `required`, which would force the model to invent a `reason` for a promotion
/// and a `merge_into` for a discard. Only `note` and `action` are required here, so
/// this is a [`chat_protocol::ResponseFormat::lenient`] format: the reply is guided
/// rather than guaranteed, and the parser stays conservative precisely because of
/// that.
///
/// The field names are the ones [`parse_json_verdicts`] already accepts (`note`,
/// `action`, `kind`, `body`, `merge_into`, `reason`), so declaring a schema
/// introduced no second vocabulary.
pub fn verdict_format() -> chat_protocol::ResponseFormat {
    chat_protocol::ResponseFormat::lenient(
        "dream-verdicts",
        serde_json::json!({
            "type": "object",
            "properties": {
                "verdicts": {
                    "type": "array",
                    "description": "One decision per note that needs one.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "note": {
                                "type": "string",
                                "description": "The [n] number shown for the note in the prompt, \
                                                or the note's id."
                            },
                            "action": {
                                "type": "string",
                                "enum": ["promote", "merge", "discard"],
                                "description": "promote writes a new memory, merge corrects an \
                                                existing one, discard leaves the note as a note."
                            },
                            "kind": {
                                "type": "string",
                                "description": "fact, gotcha or decision."
                            },
                            "body": {
                                "type": "string",
                                "description": "The durable fact, one or two sentences. Required \
                                                for promote and merge."
                            },
                            "merge_into": {
                                "type": "string",
                                "description": "The id of the memory to correct. Only for merge."
                            },
                            "reason": {
                                "type": "string",
                                "description": "Why the note is not durable. Only for discard."
                            }
                        },
                        "required": ["note", "action"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["verdicts"],
            "additionalProperties": false
        }),
    )
}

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
                out.push_str(&format!(
                    "      {} [{}]: {}\n",
                    memory.id, memory.kind, memory.body
                ));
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
///
/// The line format is what [`DREAM_SYSTEM_PROMPT`] asks for, but a model that
/// answers in JSON is a normal failure and not a reason to lose an entire pass, so
/// when no line parses the reply is retried as JSON (see [`parse_json_verdicts`]).
/// Line parsing wins when both could work, because it is the instructed format.
///
/// Candidates are positional, so both forms refer to a note by its **1-based index**
/// in the prompt as well as by its id.
///
/// Returns an empty list when neither form applies; the caller reports that rather
/// than treating it as "nothing to curate". While both parses fail, the reply is
/// left intact because a guess here is written to permanent memory.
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
            if !verdicts
                .iter()
                .any(|seen: &Verdict| seen.note_id() == verdict.note_id())
            {
                verdicts.push(verdict);
            }
        }
    }
    if verdicts.is_empty() {
        return parse_json_verdicts(reply, candidates);
    }
    verdicts
}

/// Read a JSON answer, for the models that ignore the line format.
///
/// Accepted shapes, because they are all things a model actually emits:
///
/// ```text
/// [{"note": 1, "action": "promote", "kind": "fact", "body": "..."}]
/// {"verdicts": [ ... ]}                 // or "results" / "notes" / "memory"
/// {"1": "promote", "2": "discard"}      // compact maps, keyed by note index or id
/// ```
///
/// `note` (aka `id`, `note_id`, `index`) selects the candidate: an index or a
/// candidate id, so either handle the model can see in the prompt works. `action`
/// (aka `verdict`, `decision`, `type`) is case-insensitive. A `merge`/`update`
/// with a known target updates it; a merge with no target, or an unknown one, adds
/// the fact instead of silently doing nothing — the body was still judged durable.
pub fn parse_json_verdicts(reply: &str, candidates: &[Candidate]) -> Vec<Verdict> {
    let Some(value) = json_value_in(reply) else {
        return Vec::new();
    };
    let mut verdicts: Vec<Verdict> = Vec::new();
    collect_json_verdicts(&value, candidates, &mut verdicts);
    // First verdict per note wins, as in the line format.
    let mut seen = Vec::new();
    verdicts.retain(|verdict| {
        let fresh = !seen.contains(&verdict.note_id().to_string());
        seen.push(verdict.note_id().to_string());
        fresh
    });
    verdicts
}

/// The JSON value embedded in `text`, if there is one.
///
/// A reply often wraps its JSON in a fenced block or a sentence, so the whole text
/// is tried first and then each fenced block in turn.
fn json_value_in(text: &str) -> Option<Value> {
    if let Ok(value) = serde_json::from_str::<Value>(text.trim()) {
        return Some(value);
    }
    let mut rest = text;
    while let Some(start) = rest.find("```") {
        let after = &rest[start + 3..];
        let body = after.split("```").next().unwrap_or_default();
        // Drop a language tag such as `json` on the fence line.
        let body = match body.split_once('\n') {
            Some((first, rest)) if !first.contains(['{', '[']) => rest,
            _ => body,
        };
        if let Ok(value) = serde_json::from_str::<Value>(body.trim()) {
            return Some(value);
        }
        rest = &after[body.len().min(after.len())..];
    }
    None
}

fn collect_json_verdicts(value: &Value, candidates: &[Candidate], out: &mut Vec<Verdict>) {
    match value {
        Value::Array(items) => {
            for item in items {
                collect_json_verdicts(item, candidates, out);
            }
        }
        Value::Object(map) => {
            // A wrapper object holds the list under one of these keys; anything
            // else is either one verdict itself or a map of note -> decision.
            for key in ["verdicts", "results", "notes", "memory", "memory_notes"] {
                if let Some(inner) = map.get(key) {
                    collect_json_verdicts(inner, candidates, out);
                    return;
                }
            }
            if map.keys().any(|key| {
                matches!(
                    key.to_lowercase().as_str(),
                    "note" | "id" | "note_id" | "index" | "action" | "verdict" | "decision"
                )
            }) {
                if let Some(verdict) = json_verdict(map, candidates) {
                    out.push(verdict);
                }
                return;
            }
            for (key, decision) in map {
                let Some(candidate) = find_candidate(key, candidates) else {
                    continue;
                };
                // `{"1": "promote"}` / `{"1": {"action": "discard", "reason": "…"}}`
                let fields = match decision {
                    Value::String(action) => {
                        let mut fields = Map::new();
                        fields.insert("action".to_string(), Value::String(action.clone()));
                        fields
                    }
                    Value::Object(fields) => fields.clone(),
                    _ => continue,
                };
                let mut fields = fields;
                fields
                    .entry("note".to_string())
                    .or_insert_with(|| Value::String(candidate.note.id.clone()));
                if let Some(verdict) = json_verdict(&fields, candidates) {
                    out.push(verdict);
                }
            }
        }
        _ => {}
    }
}

/// One verdict object, if it names a note this pass knows and an action it can act
/// on. Anything else is skipped, matching the line parser's conservatism.
fn json_verdict(fields: &Map<String, Value>, candidates: &[Candidate]) -> Option<Verdict> {
    let note = ["note", "note_id", "id", "index"]
        .iter()
        .find_map(|key| fields.get(*key))
        .and_then(json_scalar)?;
    let candidate = find_candidate(&note, candidates)?;
    let action = ["action", "verdict", "decision", "type"]
        .iter()
        .find_map(|key| fields.get(*key))
        .and_then(|value| json_scalar(value))
        .unwrap_or_default()
        .to_lowercase();
    let body = ["body", "fact", "memory", "text", "content", "summary"]
        .iter()
        .find_map(|key| fields.get(*key))
        .and_then(|value| value.as_str())
        .map(|body| body.trim().to_string())
        .filter(|body| !body.is_empty());
    let kind = ["kind", "category", "label"]
        .iter()
        .find_map(|key| fields.get(*key))
        .and_then(|value| value.as_str())
        .map(|kind| kind.trim())
        .filter(|kind| !kind.is_empty())
        .unwrap_or("fact")
        .to_string();

    match action.as_str() {
        "promote" | "add" | "keep" | "create" | "remember" => Some(Verdict::Promote {
            note_id: candidate.note.id.clone(),
            body: body?,
            kind,
            merge_into: None,
        }),
        "merge" | "update" | "correct" | "amend" => {
            // Without a usable target there is nothing to rewrite, so the fact is
            // added rather than dropped: the model did judge it durable.
            let target = ["merge_into", "merge", "into", "target", "memory_id"]
                .iter()
                .find_map(|key| fields.get(*key))
                .and_then(|value| json_scalar(value))
                .filter(|target| !target.trim().is_empty())
                .map(|target| target.trim().to_string());
            Some(Verdict::Promote {
                note_id: candidate.note.id.clone(),
                body: body?,
                kind,
                merge_into: target,
            })
        }
        "discard" | "skip" | "drop" | "reject" | "ignore" | "no" => {
            let reason = ["reason", "why", "message", "note_reason"]
                .iter()
                .find_map(|key| fields.get(*key))
                .and_then(|value| value.as_str())
                .unwrap_or("discarded by the curation pass")
                .trim()
                .to_string();
            Some(Verdict::Discard {
                note_id: candidate.note.id.clone(),
                reason,
            })
        }
        _ => None,
    }
}

/// A JSON value used as a note reference, as text.
fn json_scalar(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// Resolve a note reference: a 1-based index into the prompt, or a candidate id
/// (whole or as a prefix, since a model may echo the short handle it was shown).
fn find_candidate<'a>(reference: &str, candidates: &'a [Candidate]) -> Option<&'a Candidate> {
    let reference = reference.trim();
    if reference.is_empty() {
        return None;
    }
    if let Ok(index) = reference.parse::<usize>() {
        if let Some(candidate) = candidates.get(index.checked_sub(1)?) {
            return Some(candidate);
        }
    }
    candidates
        .iter()
        .find(|candidate| candidate.note.id == reference)
        .or_else(|| {
            candidates
                .iter()
                .find(|candidate| candidate.note.id.starts_with(reference))
        })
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
                    Some(target) => memory.update(target, body, Some(kind)).map(|_| "merged"),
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
