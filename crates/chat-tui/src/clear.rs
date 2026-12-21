//! `/clear`'s fresh session.

use super::*;

/// Start a fresh session after a `/clear`.
///
/// Split out of the `CommandOutcome::Clear` arm because that arm also owns the
/// turn that writes the handoff, and the reset is the half that must only run
/// once the file has been verified.
pub(super) fn reset_after_clear(chat: &mut ChatSession) -> Result<()> {
    chat.start_new()?;
    chat.info(format!(
        "Started new session {} from HANDOFF.md.",
        crate::short_session_id(&chat.row().id)
    ));
    Ok(())
}
