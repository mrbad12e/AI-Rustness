use super::*;

/// Start a fresh session after a `/clear`, keeping everything that belongs to the
/// *process* rather than to the conversation.
///
/// Split out of the `CommandOutcome::Clear` arm because that arm also owns the turn
/// that writes the handoff, and the reset is the half that must only run once the
/// file has been verified.
pub(super) fn reset_after_clear(
    store: &mut Store,
    session: &mut Session,
    app: &mut App,
    api_key: &mut String,
    options: &mut SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
) -> Result<()> {
    let new_session = create_new_session(store, session, options, app)?;
    let config =
        crate::config::load_config().map_err(|error| anyhow::anyhow!("{}", error))?;
    let provider = config.get(&new_session.provider).ok_or_else(|| {
        anyhow::anyhow!(
            "provider '{}' is not in ~/.agents/config.json",
            new_session.provider
        )
    })?;
    *session = new_session;
    *api_key = provider.key.clone();
    *options = SessionOptions::from_json(&session.options_json).with_retry_overrides_from_env();
    // A new session gets a new TODO owner and its own background jobs; carrying the
    // previous session's plan into it would show work that no longer applies.
    reset_todos_for(session, app);
    reset_background_jobs_for(session);
    // The handoff was just written, so rebuilding the generated parts is what
    // carries the work into the fresh session.
    let (launch_dir, memory, handoff) = crate::prompt_parts(store);
    *history = initial_history(
        session,
        &chat::PromptParts {
            launch_dir: &launch_dir,
            memory: &memory,
            handoff: &handoff,
        },
    );
    *next_seq = 1;
    app.reset(session_title(session));
    app.set_thinking(options.thinking);
    app.set_stream(options.stream);
    seed_history(app, history);
    app.apply(Update::Info(format!(
        "Started new session {} from HANDOFF.md.",
        crate::short_session_id(&session.id)
    )));
    Ok(())
}