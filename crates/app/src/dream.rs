//! `/dream`: the offline curation pass that promotes notes into memory.
//!
//! The analysis and database writes live in `store::dream` so they can be tested
//! without a network; this module owns only the model request and the reporting.
//!
//! It is a one-shot request rather than a tool-calling turn: the pass must not be
//! able to run tools (a scheduled nightly run has nobody watching), and the answer
//! is a small fixed-format list. That is the same seam `/compact` uses.

use anyhow::{Context, Result};
use chat::ChatObserver;
use store::Store;

/// Outcome of one `/dream` curation pass, for either front end to report.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DreamReport {
    pub considered: usize,
    pub promoted: usize,
    pub merged: usize,
    pub discarded: usize,
    /// Verdicts that could not be applied, with the reason.
    pub failed: Vec<String>,
}

/// Run one curation pass.
///
/// `settle_hours` controls how old a note must be to be considered. A manual run
/// passes a negative value to include everything; a scheduled run keeps the
/// default so a note from the session that is still running is not curated before
/// it has settled.
pub async fn run_dream(
    client: &reqwest::Client,
    session: &store::Session,
    api_key: &str,
    store: &Store,
    project: &str,
    settle_hours: i64,
    observer: &mut dyn ChatObserver,
    usage: &mut Option<chat::TokenUsage>,
) -> Result<DreamReport> {
    let cutoff = store
        .settle_cutoff_iso(settle_hours)
        .context("computing the settle cutoff")?;
    // Memory is files, so the pass needs its own handle: it must see entries the
    // user edited by hand, not a snapshot from the database.
    let memory = store::MemoryStore::new(project);
    let candidates = store::select_candidates(store, &memory, &cutoff, store::MAX_CANDIDATES)
        .context("selecting notes to curate")?;
    if candidates.is_empty() {
        return Ok(DreamReport {
            considered: 0,
            promoted: 0,
            merged: 0,
            discarded: 0,
            failed: Vec::new(),
        });
    }

    observer.info(&format!(
        "Dreaming: reviewing {} note(s){}.",
        candidates.len(),
        if settle_hours > 0 {
            format!(" older than {}h", settle_hours)
        } else {
            String::new()
        }
    ));

    let prompt = store::build_prompt(&candidates);
    let input = format!("{}\n\n{}", store::DREAM_SYSTEM_PROMPT, prompt);
    // A schema, not a request for JSON in prose. The pass already refuses to guess
    // at a reply it cannot read, so the failure it must not have is a *valid* line
    // in the wrong shape; a provider that honours the schema cannot produce one.
    // Three endpoints spell this three ways — the format value is the only thing
    // this call site knows, and the dialect translates it.
    let reply = chat::complete_responses_as(
        client,
        session,
        api_key,
        &input,
        Some(&store::verdict_format()),
        usage,
    )
    .await
    .context("requesting the curation pass")?;

    let verdicts = store::parse_verdicts(&reply, &candidates);
    if verdicts.is_empty() {
        // A reply this pass cannot parse must not be treated as "nothing to do":
        // that would look identical to a successful quiet night.
        anyhow::bail!(
            "the model's reply contained no usable verdicts; nothing was changed. \
             Expected one `PROMOTE <n> | <kind> | <fact>`, `MERGE <n> INTO <id> | <kind> | <fact>` \
             or `DISCARD <n> | <reason>` line per note (JSON with the same fields is also accepted). \
             Reply was:\n{}",
            reply.chars().take(500).collect::<String>()
        );
    }

    let applied = store::apply(store, &memory, &candidates, &verdicts)?;
    Ok(DreamReport {
        considered: candidates.len(),
        promoted: applied.promoted,
        merged: applied.merged,
        discarded: applied.discarded,
        failed: applied.failed,
    })
}

/// Print a report the way both fronts expect: one summary line, then details.
pub fn report_lines(report: &DreamReport) -> Vec<String> {
    let mut lines = Vec::new();
    if report.considered == 0 {
        lines.push("Nothing to curate: no notes are old enough (or none are stored).".to_string());
        return lines;
    }
    lines.push(format!(
        "Dreamed over {} note(s): {} promoted, {} merged, {} discarded.",
        report.considered, report.promoted, report.merged, report.discarded
    ));
    if !report.failed.is_empty() {
        lines.push(format!("{} could not be applied:", report.failed.len()));
        for failure in &report.failed {
            lines.push(format!("  - {}", failure));
        }
    }
    lines
}
