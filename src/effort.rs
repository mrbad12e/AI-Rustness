use chat::{Dialect, SessionOptions};

/// Prints what a chosen effort level actually becomes on this endpoint.
///
/// Silent when the level is sent verbatim, when the endpoint has no effort
/// control, or when thinking is off: a note on every command would be noise, and
/// the point is to speak only when the request differs from the request.
pub(super) fn print_effort_note_for(
    dialect: Dialect,
    base_url: &str,
    model: &str,
    provider: &str,
    options: &SessionOptions,
) {
    if let Some(note) = chat::effective_effort_note(
        dialect,
        provider,
        base_url,
        model,
        options.reasoning_adapter,
        options,
    ) {
        eprintln!("effort: {note}");
    }
}
