use super::*;

#[test]
fn memory_command_parses_list_and_remove() {
    assert_eq!(
        Command::parse("/memory"),
        Some(Command::Memory(MemoryAction::List))
    );
    assert_eq!(
        Command::parse("/memory list"),
        Some(Command::Memory(MemoryAction::List))
    );
    assert_eq!(
        Command::parse("/memory remove abc123"),
        Some(Command::Memory(MemoryAction::Remove("abc123".to_string())))
    );
    // `remove` without an id is not a removal: show the list instead of failing,
    // because the user almost certainly wanted to see the ids.
    assert_eq!(
        Command::parse("/memory remove"),
        Some(Command::Memory(MemoryAction::List))
    );
}

#[test]
fn memory_command_parses_edit_and_path() {
    // An edited body contains spaces, so everything after the id is the new text.
    assert_eq!(
        Command::parse("/memory edit abc123 the build is quiet now"),
        Some(Command::Memory(MemoryAction::Edit(
            "abc123".to_string(),
            "the build is quiet now".to_string()
        )))
    );
    // An id with no text cannot be a write: it opens the file in an editor instead
    // of blanking a fact the user cannot see from the prompt.
    assert_eq!(
        Command::parse("/memory edit abc123"),
        Some(Command::Memory(MemoryAction::EditFile(
            "abc123".to_string()
        )))
    );
    assert_eq!(
        Command::parse("/memory path"),
        Some(Command::Memory(MemoryAction::Path))
    );
    // An unknown word still lists, so a typo shows the ids rather than an error.
    assert_eq!(
        Command::parse("/memory edit"),
        Some(Command::Memory(MemoryAction::List))
    );
}

#[test]
fn dream_command_parses() {
    assert_eq!(Command::parse("/dream"), Some(Command::Dream));
}
