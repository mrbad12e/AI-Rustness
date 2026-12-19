use super::*;
use chat_protocol::ThinkingEffort;
use tui::SessionChoice;

pub(super) fn open_effort_picker(chat: &mut ChatSession<'_>) {
    let supported = chat::supported_efforts(
        chat::Dialect::parse(&chat.session.dialect),
        &chat.session.provider,
        &chat.session.base_url,
        &chat.session.model,
        chat.options.reasoning_adapter,
    );
    let selected = chat.options.effort.map(|level| level.as_str());
    let mut items = Vec::with_capacity(supported.len() + 2);
    items.push(SessionChoice {
        id: "default".into(),
        title: format!(
            "{}Provider default",
            if selected.is_none() { "● " } else { "○ " }
        ),
        detail: "Use the provider's default reasoning setting".into(),
    });
    for effort in &supported {
        let effort = *effort;
        let mut options = chat.options.clone();
        options.effort = Some(effort);
        options.thinking = true;
        let detail = match chat::effective_effort_note(
            chat::Dialect::parse(&chat.session.dialect),
            &chat.session.provider,
            &chat.session.base_url,
            &chat.session.model,
            chat.options.reasoning_adapter,
            &options,
        ) {
            Some(note) => note,
            None if chat::effective_effort_note(
                chat::Dialect::parse(&chat.session.dialect),
                &chat.session.provider,
                &chat.session.base_url,
                &chat.session.model,
                chat.options.reasoning_adapter,
                &chat::SessionOptions {
                    thinking: true,
                    effort: Some(effort),
                    ..chat.options.clone()
                },
            )
            .is_none() =>
            {
                "Provider accepts this level".into()
            }
            None => "Reasoning is disabled for this model".into(),
        };
        items.push(SessionChoice {
            id: effort.as_str().into(),
            title: format!(
                "{}{}",
                if selected == Some(effort.as_str()) {
                    "● "
                } else {
                    "○ "
                },
                effort
            ),
            detail,
        });
    }
    items.push(SessionChoice {
        id: "off".into(),
        title: format!(
            "{}Thinking off",
            if !chat.options.thinking {
                "● "
            } else {
                "○ "
            }
        ),
        detail: "Disable reasoning".into(),
    });
    let selected_index = if !chat.options.thinking {
        items.len() - 1
    } else {
        selected
            .and_then(|level| supported.iter().position(|effort| effort.as_str() == level))
            .map(|index| index + 1)
            .unwrap_or(0)
    };
    chat.app.open_effort(items, selected_index);
}

pub(super) fn set_effort(chat: &mut ChatSession<'_>, level: &str) -> Result<()> {
    let mut options = chat.options.clone();
    match level {
        "default" => {
            options.effort = None;
            options.thinking = true;
        }
        "off" => options.thinking = false,
        _ => options.set_effort(level).map_err(anyhow::Error::msg)?,
    }
    chat.store
        .update_options(&chat.session.id, &options.to_json())?;
    chat.options = options;
    chat.app.set_thinking(chat.options.thinking);
    chat.app
        .set_title(effort_session_title(&chat.session, &chat.options));
    chat.sync_effort_status();
    let note = chat::effective_effort_note(
        chat::Dialect::parse(&chat.session.dialect),
        &chat.session.provider,
        &chat.session.base_url,
        &chat.session.model,
        chat.options.reasoning_adapter,
        &chat.options,
    );
    chat.info(commands::effort_confirmation(
        level,
        chat.options.thinking,
        note.as_deref(),
    ));
    Ok(())
}

pub(super) fn effort_session_title(session: &Session, options: &SessionOptions) -> String {
    let effort = if !options.thinking {
        "off".to_string()
    } else {
        options
            .effort
            .map_or_else(|| "default".to_string(), |level| level.to_string())
    };
    format!(
        "{}  ·  {}  ·  {}  ·  session {}",
        session.provider,
        session.model,
        effort,
        crate::short_session_id(&session.id)
    )
}
