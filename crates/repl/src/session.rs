use super::*;

pub async fn compact_history(
    client: &Client,
    session: &Session,
    api_key: &str,
    history: &mut Vec<ChatMessage>,
    next_seq: i64,
    store: &mut Store,
    observer: &mut dyn ChatObserver,
) -> Result<()> {
    let before_tokens = context::estimate_tokens(history);
    // Compaction posts to the Responses API (`POST {base_url}/responses` with
    // `model`, `input`, and `max_output_tokens`), so the callback receives the
    // whole prompt as one string.
    let outcome = match context::compact(history, context::DEFAULT_KEEP_RECENT, |input| {
        async move {
            chat::complete_responses(client, session, api_key, &input).await
        }
    })
    .await
    {
        Ok(outcome) => outcome,
        Err(error) => {
            observer.error(&format!("Could not compact history: {:#}", error));
            return Ok(());
        }
    };
    let Some(outcome) = outcome else {
        observer.info("Nothing to compact: there is no older user turn to summarize.");
        return Ok(());
    };

    // Every message after the summary maps to a stored row, and the newest row
    // is at `next_seq - 1`, so the last summarized row is `kept` rows behind it.
    let compacted_until = next_seq - 1 - outcome.kept as i64;
    store.save_compaction(&session.id, &outcome.summary, compacted_until)?;
    *history = outcome.history;

    observer.info(&format!(
        "Compacted {} messages (~{} tokens) into a summary; kept {} recent messages (~{} tokens).",
        outcome.summarized,
        before_tokens,
        outcome.kept,
        context::estimate_tokens(history),
    ));
    Ok(())
}

