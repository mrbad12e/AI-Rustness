use super::*;

pub(super) fn session_title(session: &Session) -> String {
    format!(
        "my-rust-harness  ·  {}  ·  session {}",
        session.model,
        crate::short_session_id(&session.id)
    )
}

/// Registers the installed skill names with the input palette so `/skill:<name>`
/// can be completed instead of typed from a long list of long names.
pub(super) fn set_skill_entries(app: &mut App) {
    let entries = match commands::list_skills() {
        Ok(skills) => skills
            .into_iter()
            .map(|skill| CommandEntry {
                name: skill.name,
                arguments: String::new(),
                description: skill.description,
            })
            .collect(),
        Err(_) => Vec::new(),
    };
    app.set_skills(entries);
}

/// Seeds the `@` palette with every installed agent plus a bounded walk of the
/// current project, so `@reviewer` and `@src/ma` can be picked instead of typed.
/// Called at startup and after a session switch, like `set_skill_entries`.
pub(super) fn set_mention_entries(app: &mut App) {
    app.set_mentions(crate::mentions::palette_entries_here());
}

/// Give the TODO pane a fresh owner for `session` and drop the previous
/// session's plan.
///
/// TODO items are in-memory process state, so a `/new`, a session switch, or a
/// provider switch would otherwise keep showing the old session's groups. The
/// tools are already scoped by session id; this is the display half.
pub(super) fn reset_todos_for(session: &Session, app: &mut App) {
    todo::todo_api().clear();
    todo::todo_api().set_ui_owner(Some(session.id.clone()));
    app.set_todos(Todos::default());
}

/// Drop the previous session's background jobs.
///
/// TODO items are in-memory process state, so a `/new`, a session switch, or a
/// provider switch would otherwise keep showing the old session's groups. The
/// tools are already scoped by session id; this is the display half.
pub(super) fn reset_background_jobs_for(session: &Session) {
    tools::clear_background_session(&session.id);
}

/// Point the pane at `session` without clearing (startup, or an agent that
/// updated the current session instead of creating a new one).
pub(super) fn adopt_todos_for(session: &Session, app: &mut App) {
    todo::todo_api().set_ui_owner(Some(session.id.clone()));
    app.set_todos(
        Todos::from_json(&todo::todo_api().snapshot_json()).unwrap_or_default(),
    );
}

pub(super) fn open_session_picker(store: &Store, app: &mut App) {
    // Only sessions the user started: sub-agent runs are evidence to resume by
    // id, not entries in the picker.
    match store.list_root_sessions(100) {
        Ok(sessions) if sessions.is_empty() => {
            app.apply(Update::Info("No saved sessions yet.".to_string()));
        }
        Ok(sessions) => {
            let items = sessions
                .into_iter()
                .map(|session| SessionChoice {
                    id: session.id,
                    title: if session.title.is_empty() {
                        "(untitled)".to_string()
                    } else {
                        session.title
                    },
                    detail: format!(
                        "{} msgs · {} · {}",
                        session.message_count,
                        crate::clip(&session.model, 24),
                        session.updated_at
                    ),
                })
                .collect();
            app.apply(Update::Sessions(items));
        }
        Err(error) => app.apply(Update::Error(format!(
            "Could not list sessions: {:#}",
            error
        ))),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn switch_session(
    store: &mut Store,
    target: &str,
    app: &mut App,
    session: &mut Session,
    api_key: &mut String,
    options: &mut SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
) -> Result<()> {
    let config = crate::config::load_config().map_err(|error| anyhow::anyhow!("{}", error))?;
    let LoadedSession {
        session: loaded,
        messages,
    } = store.load_session(target)?;
    let provider = config.get(&loaded.provider).ok_or_else(|| {
        anyhow::anyhow!(
            "provider '{}' is not in ~/.agents/config.json",
            loaded.provider
        )
    })?;
    // Memory is re-read for the session being loaded: a switch re-applies the
    // process's current memory instead of dropping the generated block.
    let (launch_dir, memory, handoff) = crate::prompt_parts(store);
    let parts = chat::PromptParts {
        launch_dir: &launch_dir,
        memory: &memory,
        handoff: &handoff,
    };
    let (loaded_history, loaded_seq) = history_from_session(&loaded, &messages, &parts)?;

    *api_key = provider.key.clone();
    *options = SessionOptions::from_json(&loaded.options_json).with_retry_overrides_from_env();
    *history = loaded_history;
    *next_seq = loaded_seq;
    *session = loaded;
    crate::remember_active(&session.provider, &session.base_url, &session.model);

    app.reset(session_title(session));
    app.set_thinking(options.thinking);
    app.set_stream(options.stream);
    // The TODO list belongs to the session that created it; a switch starts a
    // new group instead of inheriting (or showing) the previous plan.
    reset_todos_for(session, app);
    // Background jobs are scoped the same way; a switch must not leave the
    // previous session's jobs answering polls in this one.
    reset_background_jobs_for(session);
    // The working directory may differ between sessions, so the `@` palette's
    // file list is rebuilt rather than kept from the previous session.
    set_mention_entries(app);
    seed_history(app, history);
    push_compacted_boundary(store, session, app);
    app.apply(Update::Info(format!(
        "Switched to session {} ({} messages).",
        crate::short_session_id(&session.id),
        history
            .iter()
            .filter(|message| message.role != "system")
            .count()
    )));

    if let Ok(cwd) = std::env::current_dir() {
        let cwd = cwd.canonicalize().unwrap_or(cwd);
        if cwd.to_string_lossy() != session.cwd {
            app.apply(Update::Warning(format!(
                "Session was created in {}; relative tool paths may not match.",
                session.cwd
            )));
        }
    }

    Ok(())
}

pub(super) fn create_new_session(
    store: &mut Store,
    current: &Session,
    options: &SessionOptions,
    app: &mut App,
) -> Result<Session> {
    let system_prompt = system_prompt();
    let options_json = options.to_json();
    let cwd = std::env::current_dir()
        .map(|cwd| cwd.canonicalize().unwrap_or(cwd).display().to_string())
        .unwrap_or_else(|_| ".".to_string());
    let new_session = store.create_session(store::NewSession {
        provider: &current.provider,
        base_url: &current.base_url,
        model: &current.model,
        cwd: &cwd,
        system_prompt: &system_prompt,
        options_json: &options_json,
        context_window: current.context_window,
        // A fresh session gets the builder profile: project reads, asks before
        // writes, shell replacements denied, web tools allowed for the leader.
        permissions: &permissions::default_session_rules(&cwd),
        ..store::NewSession::default()
    })?;
    app.apply(Update::Info(format!(
        "Created new session {}.",
        crate::short_session_id(&new_session.id)
    )));
    Ok(new_session)
}

/// Lists every stored user turn, including ones hidden by a compaction, and
/// opens the rewind picker. The picker's ids are the messages' `seq` values.
pub(super) fn open_rewind(store: &Store, session_id: &str, app: &mut App) {
    match store.rewind_points(session_id) {
        Ok(points) if points.is_empty() => {
            app.apply(Update::Info(
                "No earlier messages to rewind to.".to_string(),
            ));
        }
        Ok(points) => {
            let items = points
                .into_iter()
                .enumerate()
                .map(|(index, point)| SessionChoice {
                    id: point.seq.to_string(),
                    title: point.preview,
                    detail: format!("turn {} · seq {}", index + 1, point.seq),
                })
                .collect();
            app.apply(Update::Rewind(items));
        }
        Err(error) => app.apply(Update::Error(format!(
            "Could not list rewind points: {:#}",
            error
        ))),
    }
}

/// Truncates the stored transcript and reloads the in-memory history from it,
/// so compaction state and `next_seq` stay consistent after a rewind.
pub(super) fn rewind_chat(
    store: &mut Store,
    session: &mut Session,
    seq: i64,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
) -> Result<()> {
    store.rewind_session(&session.id, seq)?;
    let loaded = store.load_session(&session.id)?;
    let (launch_dir, memory, handoff) = crate::prompt_parts(store);
    let parts = chat::PromptParts {
        launch_dir: &launch_dir,
        memory: &memory,
        handoff: &handoff,
    };
    let (rewound, seq_after) =
        history_from_session(&loaded.session, &loaded.messages, &parts)?;
    *session = loaded.session;
    *history = rewound;
    *next_seq = seq_after;
    Ok(())
}

pub(super) fn seed_history(app: &mut App, history: &[ChatMessage]) {
    for message in history {
        match message.role.as_str() {
            "user" => {
                if let Some(content) = &message.content {
                    app.apply(Update::User(content.clone()));
                }
            }
            "assistant" => {
                if let Some(content) = message.content.as_deref().filter(|c| !c.trim().is_empty()) {
                    app.apply(Update::Assistant(content.to_string()));
                }
                if let Some(calls) = &message.tool_calls {
                    for call in calls {
                        app.apply(Update::ToolCall {
                            name: call.function.name.clone(),
                            arguments: crate::clip(&call.function.arguments, 400),
                        });
                    }
                }
            }
            "tool" => {
                app.apply(Update::Tool {
                    name: "tool".to_string(),
                    text: message.content.clone().unwrap_or_default(),
                    is_error: false,
                });
            }
            _ => {}
        }
    }
}

/// First line of a folded message, clipped, for the expanded view.
fn stub(text: &str, max: usize) -> String {
    let flattened = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flattened.chars().count() <= max {
        return flattened;
    }
    let mut clipped: String = flattened.chars().take(max).collect();
    clipped.push('…');
    clipped
}

/// Inserts a compacted-context boundary row for the span the session's summary
/// covers, so the reader can expand it to see what compaction folded away.
///
/// The summary and the boundary are read from the session row, not from the
/// caller's `Session` value: `/compact` and the auto-compaction path both call
/// `store.save_compaction`, which takes the id rather than a `&mut Session`, so
/// the in-memory copy is stale at exactly the moment this runs.
///
/// The raw folded rows are read on demand. A read failure is cosmetic only — it
/// warns and leaves the transcript alone rather than failing the switch.
///
/// If the transcript already has a compacted boundary (a previous compaction on
/// an earlier span, or this same one), it is replaced in place instead of
/// stacking a second boundary: one summary covers one span, and the newest
/// summary supersedes the older one.
pub(crate) fn push_compacted_boundary(store: &Store, session: &Session, app: &mut App) {
    let (summary, compacted_until) = match store.compaction_state(&session.id) {
        Ok(Some(state)) => state,
        Ok(None) => return,
        Err(error) => {
            app.apply(Update::Warning(format!(
                "Could not read compaction state for session {}: {error}",
                crate::short_session_id(&session.id)
            )));
            return;
        }
    };
    if summary.is_empty() || compacted_until < 0 {
        return;
    }
    let folded = match store.compacted_messages(&session.id) {
        Ok(messages) => messages,
        Err(error) => {
            app.apply(Update::Warning(format!(
                "Could not read compacted context for session {}: {error}",
                crate::short_session_id(&session.id)
            )));
            return;
        }
    };
    // The expanded row is the *summary*, which is what the model was given and
    // therefore what the reader needs to check. The raw folded rows are shown
    // after it, but only as stubs: replaying the tool output here is what made
    // the row unusable as a summary, and the full text is still in the DB if it
    // is ever needed.
    let mut body = format!("What the model was given instead of these turns:\n{summary}\n");
    let mut chars = body.chars().count();
    const MAX_CHARS: usize = 20_000;
    const STUB_CHARS: usize = 160;
    for message in &folded {
        let content = message.content.clone().unwrap_or_default();
        let line = match message.role.as_str() {
            "user" => format!("USER: {}\n", stub(&content, STUB_CHARS)),
            "assistant" => {
                if content.trim().is_empty() {
                    "ASSISTANT: [tool call only]\n".to_string()
                } else {
                    format!("ASSISTANT: {}\n", stub(&content, STUB_CHARS))
                }
            }
            "tool" => {
                let name = message.tool_name.as_deref().unwrap_or("tool");
                format!("TOOL ({name}): {}…\n", stub(&content, STUB_CHARS / 2))
            }
            other => format!("{other}: {}\n", stub(&content, STUB_CHARS)),
        };
        if chars + line.chars().count() > MAX_CHARS {
            body.push_str("… (truncated)\n");
            break;
        }
        body.push_str(&line);
        chars += line.chars().count();
    }
    // One summary covers one span, so a new one supersedes the old boundary
    // rather than stacking a second: after a re-compaction the reader must not
    // be shown a stale span alongside the current one.
    let replace_index = app
        .entries_mut()
        .iter()
        .rposition(|entry| entry.compacted.is_some());
    if let Some(index) = replace_index {
        app.set_compacted(index, folded.len(), body);
        return;
    }
    app.push_compacted(folded.len(), body);
}
