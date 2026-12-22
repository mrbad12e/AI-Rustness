//! End-to-end tests for `/export` and `/import`.
//!
//! They go through the real files and the real store rather than the private
//! renderers: the property that matters is "an exported session can be imported
//! and resumed", which a string comparison of the renderer would not prove.

use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use chat::{ChatMessage, Role, ToolCall};
use commands::ExportFormat as Format;
use store::{NewSession, Store};

use crate::transcript;

/// A scratch directory that deletes itself when the test ends.
struct Scratch(PathBuf);

impl Deref for Scratch {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // Never panic while unwinding from a failing assertion.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A directory plus a database inside it. The store drops first (fields drop in
/// declaration order), so the directory is never removed under an open handle.
struct ScratchStore {
    store: Store,
    #[allow(dead_code, reason = "held only to delete the directory on drop")]
    dir: Scratch,
}

impl ScratchStore {
    fn path(&self) -> &Path {
        &self.dir.0
    }
}

fn temp_store() -> ScratchStore {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let dir = Scratch(std::env::temp_dir().join(format!(
        "harness-transcript-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )));
    std::fs::create_dir_all(&*dir).unwrap();
    let store = Store::open(dir.join("t.db")).unwrap();
    ScratchStore { store, dir }
}

fn session(store: &mut Store) -> store::Session {
    store
        .create_session(NewSession {
            provider: "test",
            base_url: "http://localhost/v1",
            model: "test-model",
            cwd: "/tmp/project",
            system_prompt: "You are a test.",
            options_json: "{}",
            context_window: 0,
            permissions: &[],
            ..NewSession::default()
        })
        .unwrap()
}

fn message(role: &str, content: Option<&str>) -> ChatMessage {
    let mut message = ChatMessage::new(Role::from(role), content.unwrap_or_default());
    message.content = content.map(str::to_string);
    message
}

fn call() -> ToolCall {
    ToolCall::function("call-1", "read_file", r#"{"path":"a.txt"}"#)
}

/// A history with prose and one complete tool round, so both formats have
/// something to lose.
fn history() -> Vec<ChatMessage> {
    let system = message("system", Some("You are a test."));
    let user = message("user", Some("read a.txt"));
    let assistant_call = ChatMessage::from_response(Role::ASSISTANT, None, vec![call()]);
    let mut tool = message("tool", Some("[tool result: read_file]\ncontents of a.txt"));
    tool.tool_call_id = Some("call-1".to_string());
    let assistant = message("assistant", Some("It contains `contents`."));
    vec![system, user, assistant_call, tool, assistant]
}

#[test]
fn a_json_export_imports_back_into_a_new_session_unchanged() {
    let mut scratch = temp_store();
    let base = session(&mut scratch.store);
    let target = scratch.path().join("export.json");

    let outcome = transcript::export(
        &base,
        &history(),
        Format::Json,
        Some(&target),
        scratch.path(),
    )
    .unwrap();
    assert_eq!(outcome.messages, 4, "the system prompt is not a message");
    assert!(target.is_file());
    let text = std::fs::read_to_string(&target).unwrap();
    assert!(text.contains(transcript::FORMAT), "{text}");
    assert!(text.contains("\"tool_calls\""), "{text}");

    let imported = transcript::import(&mut scratch.store, &base, "{}", &target).unwrap();
    assert_eq!(imported.messages, 4);
    assert_ne!(imported.session.id, base.id);
    assert!(imported.warnings.is_empty(), "{:?}", imported.warnings);

    let loaded = scratch.store.load_session(&imported.session.id).unwrap();
    let rows: Vec<_> = loaded
        .messages
        .iter()
        .filter(|message| message.role != "system")
        .collect();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0].role, "user");
    assert_eq!(rows[0].content.as_deref(), Some("read a.txt"));
    assert_eq!(rows[1].role, "assistant");
    let calls = rows[1].tool_calls_json.as_deref().unwrap();
    assert!(calls.contains("read_file"), "{calls}");
    // The tool row keeps its linkage, its name and its success flag: a resume
    // replays these fields, not the rendered text.
    assert_eq!(rows[2].role, "tool");
    assert_eq!(rows[2].tool_call_id.as_deref(), Some("call-1"));
    assert_eq!(rows[2].tool_name.as_deref(), Some("read_file"));
    assert!(!rows[2].is_error);
    assert_eq!(rows[3].role, "assistant");
    assert_eq!(rows[3].content.as_deref(), Some("It contains `contents`."));
}

#[test]
fn a_markdown_export_is_readable_and_imports_the_prose_only() {
    let mut scratch = temp_store();
    let base = session(&mut scratch.store);
    let target = scratch.path().join("export.md");

    let outcome = transcript::export(
        &base,
        &history(),
        Format::Markdown,
        Some(&target),
        scratch.path(),
    )
    .unwrap();
    assert_eq!(outcome.format, Format::Markdown);
    let text = std::fs::read_to_string(&target).unwrap();
    // The headings are for humans; the markers are what the importer reads.
    assert!(text.contains("## You"), "{text}");
    assert!(text.contains("## Assistant"), "{text}");
    assert!(text.contains("### Tool result: read_file"), "{text}");
    assert!(
        text.contains("<!-- harness:transcript message=user -->"),
        "{text}"
    );

    let imported = transcript::import(&mut scratch.store, &base, "{}", &target).unwrap();
    // Only the user turn and the final assistant turn are prose; the tool round
    // is a section the importer skips by design.
    assert_eq!(imported.messages, 2);
    assert_eq!(imported.warnings.len(), 1, "{:?}", imported.warnings);
    assert!(
        imported.warnings[0].contains("JSON export"),
        "{:?}",
        imported.warnings
    );

    let loaded = scratch.store.load_session(&imported.session.id).unwrap();
    let roles: Vec<&str> = loaded
        .messages
        .iter()
        .filter(|message| message.role != "system")
        .map(|message| message.role.as_str())
        .collect();
    assert_eq!(roles, vec!["user", "assistant"]);
}

#[test]
fn a_bare_export_names_the_file_after_the_session() {
    let mut scratch = temp_store();
    let base = session(&mut scratch.store);

    let outcome = transcript::export(
        &base,
        &message_history(),
        Format::Markdown,
        None,
        scratch.path(),
    )
    .unwrap();
    let name = outcome
        .path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    assert!(name.starts_with("session-"), "{name}");
    assert!(name.ends_with(".md"), "{name}");
    assert!(outcome.path.is_file());
}

fn message_history() -> Vec<ChatMessage> {
    vec![message("user", Some("hello"))]
}

#[test]
fn a_path_without_an_extension_gets_the_chosen_one() {
    let mut scratch = temp_store();
    let base = session(&mut scratch.store);
    let target = scratch.path().join("transcript");

    let outcome = transcript::export(
        &base,
        &message_history(),
        Format::Json,
        Some(&target),
        scratch.path(),
    )
    .unwrap();
    assert_eq!(outcome.path, scratch.path().join("transcript.json"));
}

#[test]
fn a_transcript_that_ends_with_an_unanswered_tool_call_is_refused_and_leaves_no_session() {
    let mut scratch = temp_store();
    let base = session(&mut scratch.store);
    // An assistant tool call with no result would make a resumed turn fail on
    // the very first request, so the import must reject it.
    let broken = scratch.path().join("broken.json");
    std::fs::write(
        &broken,
        r#"{
          "format": "my-rust-harness.transcript",
          "version": 1,
          "messages": [
            {"role": "user", "content": "read it"},
            {"role": "assistant", "tool_calls": [
              {"id": "c1", "type": "function",
               "function": {"name": "read_file", "arguments": "{}"}}
            ]}
          ]
        }"#,
    )
    .unwrap();

    let error = transcript::import(&mut scratch.store, &base, "{}", &broken)
        .unwrap_err()
        .to_string();
    assert!(error.contains("no result for tool call"), "{error}");
    // The store must contain the base session only: a rejected import must not
    // leave a half-built transcript behind.
    assert!(
        scratch.store.list_sessions(100).unwrap().is_empty(),
        "a failed import created a session"
    );
}

#[test]
fn a_missing_or_foreign_file_is_an_error_not_an_empty_session() {
    let mut scratch = temp_store();
    let base = session(&mut scratch.store);

    let missing = scratch.path().join("nope.json");
    let error = transcript::import(&mut scratch.store, &base, "{}", &missing)
        .unwrap_err()
        .to_string();
    assert!(error.contains("reading"), "{error}");

    // Valid JSON that is not a transcript must be named as such rather than
    // parsed into an empty conversation.
    let foreign = scratch.path().join("foreign.json");
    std::fs::write(
        &foreign,
        r#"{"format":"something-else","version":1,"messages":[]}"#,
    )
    .unwrap();
    let error = transcript::import(&mut scratch.store, &base, "{}", &foreign)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("not 'my-rust-harness.transcript'"),
        "{error}"
    );

    let markdown = scratch.path().join("notes.md");
    std::fs::write(&markdown, "# my notes\n\nnothing to do with a transcript\n").unwrap();
    let error = transcript::import(&mut scratch.store, &base, "{}", &markdown)
        .unwrap_err()
        .to_string();
    assert!(error.contains("Markdown export"), "{error}");
}

#[test]
fn a_fenced_tool_output_cannot_close_its_own_markdown_fence() {
    let mut scratch = temp_store();
    let base = session(&mut scratch.store);
    let mut history = message_history();
    let mut tool = message("tool", Some("[tool result: bash]\n```\ninner fence\n```"));
    tool.tool_call_id = Some("c1".to_string());
    history.push(tool);

    let target = scratch.path().join("fences.md");
    transcript::export(
        &base,
        &history,
        Format::Markdown,
        Some(&target),
        scratch.path(),
    )
    .unwrap();
    let text = std::fs::read_to_string(&target).unwrap();
    // A body with a 3-backtick run must be wrapped in at least 4.
    assert!(text.contains("````text"), "{text}");
}

#[test]
fn an_image_survives_a_json_export_and_import() {
    let mut scratch = temp_store();
    let base = session(&mut scratch.store);
    let target = scratch.path().join("pictures.json");

    let mut history = message_history();
    history.push(ChatMessage::with_image(
        Role::USER,
        "[image: shot.png]",
        "image/png",
        &[1, 2, 3],
    ));
    transcript::export(&base, &history, Format::Json, Some(&target), scratch.path()).unwrap();

    let outcome = transcript::import(&mut scratch.store, &base, "{}", &target).unwrap();
    assert!(outcome.warnings.is_empty(), "{:?}", outcome.warnings);
    let loaded = scratch.store.load_session(&outcome.session.id).unwrap();
    let row = loaded
        .messages
        .iter()
        .find(|message| !message.assets.is_empty())
        .expect("the imported session kept the image");
    assert_eq!(row.assets[0].asset.mime, "image/png");
    assert_eq!(row.assets[0].data.as_deref(), Some(&[1, 2, 3][..]));
}

#[test]
fn a_markdown_export_names_an_image_instead_of_dropping_it_silently() {
    let mut scratch = temp_store();
    let base = session(&mut scratch.store);
    let target = scratch.path().join("pictures.md");
    let mut history = message_history();
    history.push(ChatMessage::with_image(
        Role::USER,
        "see this",
        "image/png",
        &[1],
    ));

    transcript::export(
        &base,
        &history,
        Format::Markdown,
        Some(&target),
        scratch.path(),
    )
    .unwrap();
    let text = std::fs::read_to_string(&target).unwrap();
    assert!(text.contains("1 image(s) attached"), "{text}");
    assert!(text.contains("use JSON to keep them"), "{text}");
}
