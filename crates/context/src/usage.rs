use chat_protocol::ChatMessage;

/// Approximate token count, used for user-facing reporting rather than billing.
pub fn estimate_tokens(history: &[ChatMessage]) -> usize {
    const CHARS_PER_TOKEN: usize = 4;
    // Conservative high-detail estimate for a large image; used for the gauge,
    // never billing.
    const IMAGE_TOKENS: usize = 1_200;

    history
        .iter()
        .map(|message| {
            let content = message.content.as_deref().unwrap_or("").chars().count();
            let calls: usize = message
                .tool_calls
                .as_ref()
                .map(|calls| {
                    calls
                        .iter()
                        .map(|call| {
                            call.function.name.chars().count()
                                + call.function.arguments.chars().count()
                        })
                        .sum()
                })
                .unwrap_or(0);
            let images = message.parts.iter().filter(|part| part.is_image()).count();
            (content + calls) / CHARS_PER_TOKEN + 4 + images * IMAGE_TOKENS
        })
        .sum()
}
