//! Tests for `/embed` parsing. No store and no network needed: this command's job in
//! `commands` is to turn a line into a request the front end can execute, and every
//! interesting decision is in that translation.

use super::*;

fn parse(line: &str) -> Command {
    Command::parse(line).unwrap_or_else(|| panic!("{line} should parse"))
}

fn action(line: &str) -> EmbedAction {
    match parse(line) {
        Command::Embed(action) => action,
        other => panic!("{line} parsed as {other:?}"),
    }
}

#[test]
fn a_bare_embed_reports_rather_than_indexing() {
    // Indexing is billed per token, and a bare command is what a curious user types
    // first. Reporting is the cheap, safe reading of an empty request.
    assert_eq!(action("/embed"), EmbedAction::Status);
    assert_eq!(action("/embed   "), EmbedAction::Status);
}

#[test]
fn kinds_are_collected_and_deduplicated() {
    assert_eq!(
        action("/embed notes"),
        EmbedAction::Index {
            kinds: vec![EmbedKind::Notes],
            rebuild: false,
        }
    );
    // Repeating a kind must not index it twice — that would be a second bill for one
    // corpus.
    assert_eq!(
        action("/embed notes notes note"),
        EmbedAction::Index {
            kinds: vec![EmbedKind::Notes],
            rebuild: false,
        }
    );
    assert_eq!(
        action("/embed memory transcript"),
        EmbedAction::Index {
            kinds: vec![EmbedKind::Memory, EmbedKind::Transcript],
            rebuild: false,
        }
    );
}

#[test]
fn all_expands_to_every_kind_in_the_canonical_order() {
    // The order is the *processing* order, and it is `ALL` rather than the typed order:
    // notes and memory are tens of rows, the transcript is thousands billed per token,
    // so the cheap half finishes first even when the user wrote it last.
    assert_eq!(
        action("/embed all"),
        EmbedAction::Index {
            kinds: EmbedKind::ALL.to_vec(),
            rebuild: false,
        }
    );
    assert_eq!(
        action("/embed transcript notes memory"),
        EmbedAction::Index {
            kinds: EmbedKind::ALL.to_vec(),
            rebuild: false,
        }
    );
}

#[test]
fn rebuild_is_a_flag_either_spelling_and_works_alone() {
    assert_eq!(
        action("/embed notes --rebuild"),
        EmbedAction::Index {
            kinds: vec![EmbedKind::Notes],
            rebuild: true,
        }
    );
    assert_eq!(
        action("/embed notes rebuild"),
        EmbedAction::Index {
            kinds: vec![EmbedKind::Notes],
            rebuild: true,
        }
    );
    // `--rebuild` with no kind is a request to clear *something*, so it must not decay
    // into the status report: the front end answers it with usage, which is
    // actionable, while a status report would ignore what was typed.
    assert_eq!(
        action("/embed --rebuild"),
        EmbedAction::Index {
            kinds: Vec::new(),
            rebuild: true,
        }
    );
}

#[test]
fn the_kind_words_accept_the_spellings_a_user_will_try() {
    for (word, kind) in [
        ("transcript", EmbedKind::Transcript),
        ("messages", EmbedKind::Transcript),
        ("recall", EmbedKind::Transcript),
        ("chat", EmbedKind::Transcript),
        ("notes", EmbedKind::Notes),
        ("note", EmbedKind::Notes),
        ("memory", EmbedKind::Memory),
        ("memories", EmbedKind::Memory),
        ("NOTES", EmbedKind::Notes),
    ] {
        assert_eq!(EmbedKind::parse(word), Some(kind), "word {word:?}");
    }
    assert_eq!(EmbedKind::parse("nonsense"), None);
    // A storage spelling is deliberately not a `/embed` spelling: `message` is what
    // `semantic_search`'s `kind` argument takes, and the two vocabularies are separate
    // because one names a corpus for a reader and one names an indexing run.
    assert_eq!(EmbedKind::parse("message"), None);
}

#[test]
fn the_storage_spelling_is_what_the_enum_reports() {
    assert_eq!(EmbedKind::Transcript.as_str(), "transcript");
    assert_eq!(EmbedKind::Notes.as_str(), "notes");
    assert_eq!(EmbedKind::Memory.as_str(), "memory");
    // `ALL` is ordered cheap-to-expensive and contains each kind once.
    assert_eq!(
        EmbedKind::ALL,
        [EmbedKind::Notes, EmbedKind::Memory, EmbedKind::Transcript]
    );
}

#[test]
fn embed_appears_in_help_and_is_reachable_from_handle() {
    // A command that parses but is missing from `COMMANDS` is invisible to `/help` and
    // to the TUI palette, which is how a feature ships undiscoverable.
    let usage = help_text();
    assert!(usage.contains("/embed"), "{usage}");
    assert!(usage.contains("--rebuild"), "{usage}");

    let mut ctx = HandleCtx::new();
    assert_eq!(
        ctx.handle("/embed notes"),
        Handled::Embed(EmbedAction::Index {
            kinds: vec![EmbedKind::Notes],
            rebuild: false,
        })
    );
}
