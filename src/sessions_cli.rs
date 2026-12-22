use std::error::Error;

use app::{clip, short_session_id};
use store::Store;

pub(super) fn print_sessions(store: &Store) -> Result<(), Box<dyn Error>> {
    let sessions = store.list_root_sessions(50)?;
    if sessions.is_empty() {
        println!("No saved sessions.");
        return Ok(());
    }
    println!(
        "{:<16}  {:<24}  {:>4}  {:<30}  {}",
        "ID", "UPDATED", "MSGS", "MODEL", "TITLE"
    );
    for session in sessions {
        let short_id = short_session_id(&session.id);
        println!(
            "{:<16}  {:<24}  {:>4}  {:<30}  {}",
            short_id,
            session.updated_at,
            session.message_count,
            clip(&session.model, 30),
            clip(&session.title, 60)
        );
    }
    Ok(())
}
