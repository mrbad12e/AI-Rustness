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
    //
    // The provider's counts come back through a channel rather than a captured
    // `&mut`: `context::compact` takes an `FnMut` returning a future, and a
    // borrowed capture cannot escape the closure body. Several chunks means
    // several requests, so every message is summed.
    let (usage_tx, usage_rx) = std::sync::mpsc::channel();
    let outcome = match context::compact(history, context::thresholds().keep_recent, |input| {
        let usage_tx = usage_tx.clone();
        async move {
            let mut usage = None;
            let reply =
                chat::complete_responses(client, session, api_key, &input, &mut usage).await;
            let _ = usage_tx.send(usage);
            reply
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
    // A compaction is one or more input-heavy requests with a short reply. They
    // have no `messages` row of their own, so this table is the only record —
    // without it the cheapest step of a long session looks like no cost at all.
    for usage in usage_rx.try_iter().flatten() {
        if !usage.is_reported() {
            continue;
        }
        store.record_usage(
            &session.id,
            store::RequestKind::Compact,
            &session.model,
            usage.input,
            usage.output,
        )?;
    }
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

