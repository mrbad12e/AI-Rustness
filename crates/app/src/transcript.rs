//! `/export` and `/import`: a transcript as a portable file.
//!
//! Sessions live only in SQLite, so the two formats answer two different
//! questions. **JSON** is the lossless one: every message, tool call, and tool
//! result is written so a file can be loaded back into a new session and the
//! conversation continues from it. **Markdown** is the readable one: a user can
//! open it, paste a section into an issue, or put it in a document, but tool
//! activity is rendered as prose sections rather than data, so importing a
//! Markdown export keeps only the user and assistant text.
//!
//! Both live here rather than in a front end because the REPL and the TUI print
//! them differently (stdout vs. a transcript block) but must produce byte-for-byte
//! the same file.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use chat::{ChatMessage, ToolCall};
// The parser owns the format enum: `/export out.json` and `/export json` are
// decided in `commands`, and the writer must not re-derive that.
use commands::ExportFormat as Format;
use store::{NewMessage, NewSession, Session, Store};

/// Marks a file as a harness transcript and pins the schema, so an import never
/// has to guess whether some other JSON happens to look like one.
pub const FORMAT: &str = "my-rust-harness.transcript";
/// Bumped only when the JSON shape changes incompatibly. An importer accepts
/// older versions and refuses newer ones.
///
/// 2 added `images`: the field is additive and an older importer would silently
/// drop a picture, which is the kind of loss a version bump exists to refuse.
pub const VERSION: u32 = 2;

/// What an export wrote, for the caller's confirmation line.
#[derive(Debug, Clone)]
pub struct ExportOutcome {
    pub path: PathBuf,
    pub format: Format,
    pub messages: usize,
    pub chars: usize,
}

/// What an import created, for the caller's confirmation line.
#[derive(Debug, Clone)]
pub struct ImportOutcome {
    pub session: Session,
    pub messages: usize,
    /// Non-fatal losses, e.g. tool activity dropped by a Markdown import.
    pub warnings: Vec<String>,
}

/// One decoded message, owned, so the decoder can hand it to the store without
/// borrowing the input text.
#[derive(Debug, Clone)]
struct ImportedMessage {
    role: String,
    content: Option<String>,
    tool_calls: Option<Vec<ToolCall>>,
    tool_call_id: Option<String>,
    tool_name: Option<String>,
    is_error: bool,
    /// Image parts as `data:` URLs, verbatim from the wire message. Empty for a
    /// Markdown import, which cannot carry bytes.
    images: Vec<String>,
}

struct Decoded {
    messages: Vec<ImportedMessage>,
    warnings: Vec<String>,
}

/// Writes `history` to `target`, or to a default name in `dir`.
///
/// The system prompt is not a message in the export: it is the harness's own
/// text, and an import deliberately starts with a fresh one. The conversation
/// itself (every non-system row) is copied verbatim.
pub fn export(
    session: &Session,
    history: &[ChatMessage],
    format: Format,
    target: Option<&Path>,
    dir: &Path,
) -> Result<ExportOutcome> {
    let messages: Vec<&ChatMessage> = history
        .iter()
        .filter(|message| !message.is_system())
        .collect();
    let text = match format {
        Format::Markdown => render_markdown(session, &messages),
        Format::Json => render_json(session, &messages)?,
    };
    let mut path = match target {
        Some(target) => expand_tilde(target),
        None => dir.join(default_name(session, format)),
    };
    if path.extension().is_none() {
        path.set_extension(format.extension());
    }
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    fs::write(&path, &text).with_context(|| format!("writing {}", path.display()))?;
    Ok(ExportOutcome {
        path,
        format,
        messages: messages.len(),
        chars: text.chars().count(),
    })
}

/// Reads `path` into a **new** session and writes its messages there.
///
/// The new session keeps the current provider, model and options (a transcript
/// is not a credential), but takes the current launch directory and the default
/// permission profile, exactly like `/new`. If any message fails to write, the
/// half-built session is deleted: an import must be all-or-nothing, or a resumed
/// session would replay a conversation that stops in the middle.
pub fn import(
    store: &mut Store,
    base: &Session,
    options_json: &str,
    path: &Path,
) -> Result<ImportOutcome> {
    let path = expand_tilde(path);
    let text = fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let mut decoded = decode(&text).map_err(|error| anyhow!("{error}"))?;
    let mut warnings = std::mem::take(&mut decoded.warnings);

    let cwd = std::env::current_dir()
        .map(|dir| dir.canonicalize().unwrap_or(dir).display().to_string())
        .unwrap_or_else(|_| base.cwd.clone());
    let system_prompt = chat::system_prompt();
    let session = store.create_session(NewSession {
        provider: &base.provider,
        base_url: &base.base_url,
        model: &base.model,
        cwd: &cwd,
        system_prompt: &system_prompt,
        options_json,
        context_window: base.context_window,
        permissions: &permissions::default_session_rules(&cwd),
        ..NewSession::default()
    })?;

    let mut imported = 0usize;
    for (offset, message) in decoded.messages.iter().enumerate() {
        let calls_json = match &message.tool_calls {
            Some(calls) => Some(serde_json::to_string(calls)?),
            None => None,
        };
        let row = NewMessage {
            role: &message.role,
            content: message.content.as_deref(),
            reasoning_content: None,
            tool_calls_json: calls_json.as_deref(),
            tool_call_id: message.tool_call_id.as_deref(),
            tool_name: message.tool_name.as_deref(),
            is_error: message.is_error,
        };
        let seq = 1 + offset as i64;
        // The bytes are written before the row, so the link can never point at
        // a file that was never stored. A decode failure drops that one image
        // with a warning rather than failing the whole import: the transcript is
        // still the thing the user asked for.
        let mut assets = Vec::new();
        for url in &message.images {
            match decode_data_url(url) {
                Some((mime, data)) => {
                    match store.put_asset(&data, &mime, &path.display().to_string()) {
                        Ok(asset) => assets.push(asset),
                        Err(error) => warnings.push(format!(
                            "could not store an image from {}: {error:#}",
                            path.display()
                        )),
                    }
                }
                None => warnings.push(format!(
                    "skipped an image from {}: not a base64 data URL",
                    path.display()
                )),
            }
        }
        if let Err(error) = store.append_message_with_assets(&session.id, seq, &row, &assets) {
            // The session and any rows already written must not survive a
            // failure: a partial transcript is a corrupt session, not a smaller
            // import.
            let _ = store.delete_session(&session.id);
            return Err(error).with_context(|| {
                format!(
                    "importing message {} of {} from {}; the new session was removed",
                    offset + 1,
                    decoded.messages.len(),
                    path.display()
                )
            });
        }
        imported += 1;
    }

    Ok(ImportOutcome {
        session,
        messages: imported,
        warnings,
    })
}

/// Decodes either export format. Exposed for tests; `import` is the real entry
/// point.
fn decode(text: &str) -> Result<Decoded, String> {
    let decoded = if text.trim_start().starts_with('{') {
        decode_json(text)?
    } else {
        decode_markdown(text)?
    };
    validate(&decoded.messages)?;
    if decoded.messages.is_empty() {
        return Err("the file contains no messages to import".to_string());
    }
    Ok(decoded)
}

fn default_name(session: &Session, format: Format) -> String {
    let short = session.id.get(..8).unwrap_or(&session.id);
    format!("session-{}.{}", short, format.extension())
}

/// Expands a leading `~` the way the file tools do, so `/export ~/notes.md`
/// means the home directory instead of a literal `~/` in the working tree.
fn expand_tilde(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    let Some(rest) = text.strip_prefix('~') else {
        return path.to_path_buf();
    };
    // `~user` is not expanded: only the current user's home is unambiguous.
    if !rest.is_empty() && !rest.starts_with('/') && !rest.starts_with('\\') {
        return path.to_path_buf();
    }
    match std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        Some(home) => {
            let mut full = PathBuf::from(home);
            full.push(rest.trim_start_matches(['/', '\\']));
            full
        }
        None => path.to_path_buf(),
    }
}

// ------------------------------------------------------------------ rendering

fn render_markdown(session: &Session, messages: &[&ChatMessage]) -> String {
    let mut out = String::new();
    let title = if session.title.trim().is_empty() {
        "Untitled session".to_string()
    } else {
        session.title.trim().to_string()
    };
    out.push_str(&format!("# Transcript: {title}\n\n"));
    out.push_str(&format!("- Session: `{}`\n", session.id));
    out.push_str(&format!(
        "- Model: `{}` / `{}`\n",
        session.provider, session.model
    ));
    out.push_str(&format!("- Working directory: `{}`\n", session.cwd));
    out.push_str(&format!(
        "- Exported by my-rust-harness ({FORMAT} v{VERSION})\n\n"
    ));
    out.push_str(
        "<!-- Markdown keeps the conversation readable. Tool calls and results \
         are shown for the record but skipped on import; export as JSON to reload \
         the exact transcript. -->\n\n",
    );

    for message in messages {
        let content = message.content.as_deref().unwrap_or("").trim_end();
        match message.role.as_str() {
            "user" => {
                out.push_str("## You\n\n");
                push_marker(&mut out, "user");
                out.push('\n');
                out.push_str(content);
                out.push_str("\n\n");
                push_image_note(&mut out, message);
                out.push_str("<!-- harness:transcript end -->\n\n");
            }
            "assistant" => {
                if !content.is_empty() {
                    out.push_str("## Assistant\n\n");
                    push_marker(&mut out, "assistant");
                    out.push('\n');
                    out.push_str(content);
                    out.push_str("\n\n");
                    push_image_note(&mut out, message);
                    out.push_str("<!-- harness:transcript end -->\n\n");
                }
                for call in message.tool_calls.iter().flatten() {
                    out.push_str(&format!("### Tool call: {}\n\n", call.function.name));
                    out.push_str(&fenced("json", &call.function.arguments));
                    out.push_str("\n\n");
                }
            }
            "tool" => {
                let content = message.content.as_deref().unwrap_or("");
                let (name, is_error) = tool_metadata(content);
                let label = if is_error {
                    "Tool error"
                } else {
                    "Tool result"
                };
                out.push_str(&format!(
                    "### {label}: {}\n\n",
                    name.as_deref().unwrap_or("tool")
                ));
                out.push_str(&fenced("text", content));
                out.push_str("\n\n");
            }
            other => {
                // Future roles (a provider that adds one) must not be silently
                // dropped from the record.
                out.push_str(&format!("## {other}\n\n"));
                out.push_str(&fenced("text", content));
                out.push_str("\n\n");
            }
        }
    }
    out
}

fn push_marker(out: &mut String, role: &str) {
    out.push_str(&format!("<!-- harness:transcript message={role} -->"));
}

/// Markdown names the pictures rather than carrying them: a base64 data URL in a
/// document is unreadable, and the format's import path is already lossy about
/// tool activity. JSON is the lossless export.
fn push_image_note(out: &mut String, message: &ChatMessage) {
    let images = message.parts.iter().filter(|part| part.is_image()).count();
    if images > 0 {
        out.push_str(&format!(
            "_[{images} image(s) attached; not included in a Markdown export — use JSON to keep them]_\n\n"
        ));
    }
}

/// Splits a `data:<mime>;base64,<payload>` URL into its type and bytes.
fn decode_data_url(url: &str) -> Option<(String, Vec<u8>)> {
    use base64::Engine;
    let rest = url.strip_prefix("data:")?;
    let (meta, payload) = rest.split_once(',')?;
    let mime = meta.strip_suffix(";base64")?;
    if mime.is_empty() {
        return None;
    }
    let data = base64::engine::general_purpose::STANDARD
        .decode(payload)
        .ok()?;
    Some((mime.to_string(), data))
}

/// A fence longer than any backtick run in the body, so a tool output that
/// contains a code block of its own cannot close the fence early.
fn fenced(language: &str, body: &str) -> String {
    let mut longest = 0usize;
    let mut run = 0usize;
    for character in body.chars() {
        if character == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    let fence = "`".repeat((longest + 1).max(3));
    if body.ends_with('\n') {
        format!("{fence}{language}\n{body}{fence}")
    } else {
        format!("{fence}{language}\n{body}\n{fence}")
    }
}

/// Recovers the tool name and error flag the harness prefixes onto every tool
/// message (`[tool result: name]`, `[tool error: name]`).
fn tool_metadata(content: &str) -> (Option<String>, bool) {
    let first = content.lines().next().unwrap_or("");
    if let Some(rest) = first.strip_prefix("[tool error: ") {
        return (rest.strip_suffix(']').map(str::to_string), true);
    }
    if let Some(rest) = first.strip_prefix("[tool result: ") {
        return (rest.strip_suffix(']').map(str::to_string), false);
    }
    (None, false)
}

// --------------------------------------------------------------------- JSON

#[derive(serde::Serialize, serde::Deserialize)]
struct JsonTranscript {
    #[serde(default)]
    format: String,
    #[serde(default)]
    version: u32,
    #[serde(default)]
    session: JsonSession,
    #[serde(default)]
    messages: Vec<JsonMessage>,
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct JsonSession {
    #[serde(default)]
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    provider: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    cwd: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
    #[serde(default)]
    system_prompt: String,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct JsonMessage {
    role: String,
    /// Image parts as `data:` URLs. Additive since version 2; absent in older
    /// files, which is exactly a transcript with no pictures.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    images: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tool_calls: Option<Vec<ToolCall>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    is_error: bool,
}

fn render_json(session: &Session, messages: &[&ChatMessage]) -> Result<String> {
    let messages: Vec<JsonMessage> = messages
        .iter()
        .map(|message| {
            let (tool_name, is_error) = match message.role.as_str() {
                "tool" => {
                    let (name, is_error) = tool_metadata(message.content.as_deref().unwrap_or(""));
                    (name, is_error)
                }
                _ => (None, false),
            };
            JsonMessage {
                role: message.role.as_str().to_string(),
                images: message
                    .parts
                    .iter()
                    .filter_map(|part| match part {
                        chat_protocol::ContentPart::ImageUrl { image_url } => {
                            Some(image_url.url.clone())
                        }
                        chat_protocol::ContentPart::Text { .. } => None,
                    })
                    .collect(),
                content: message.content.clone(),
                tool_calls: message.tool_calls.clone(),
                tool_call_id: message.tool_call_id.clone(),
                tool_name,
                is_error,
            }
        })
        .collect();
    let document = JsonTranscript {
        format: FORMAT.to_string(),
        version: VERSION,
        session: JsonSession {
            id: session.id.clone(),
            title: session.title.clone(),
            provider: session.provider.clone(),
            model: session.model.clone(),
            cwd: session.cwd.clone(),
            created_at: session.created_at.clone(),
            updated_at: session.updated_at.clone(),
            system_prompt: session.system_prompt.clone(),
        },
        messages,
    };
    let mut json = serde_json::to_string_pretty(&document)?;
    json.push('\n');
    Ok(json)
}

fn decode_json(text: &str) -> Result<Decoded, String> {
    let document: JsonTranscript = serde_json::from_str(text)
        .map_err(|error| format!("that is not a valid JSON transcript: {error}"))?;
    if document.format != FORMAT {
        return Err(format!(
            "the file's format is '{}', not '{FORMAT}'; /export json writes one",
            document.format
        ));
    }
    if document.version > VERSION {
        return Err(format!(
            "the file uses transcript version {}, newer than this harness understands ({VERSION})",
            document.version
        ));
    }
    let mut messages = Vec::new();
    for message in document.messages {
        if message.role == "system" {
            // The imported session starts with a fresh system prompt; a stored
            // prompt from another build would be stale instructions.
            continue;
        }
        let (derived_name, derived_error) = match message.role.as_str() {
            "tool" => tool_metadata(message.content.as_deref().unwrap_or("")),
            _ => (None, false),
        };
        let tool_name = message.tool_name.or(derived_name);
        messages.push(ImportedMessage {
            role: message.role,
            content: message.content,
            tool_calls: message.tool_calls,
            tool_call_id: message.tool_call_id,
            tool_name,
            is_error: message.is_error || derived_error,
            images: message.images,
        });
    }
    Ok(Decoded {
        messages,
        warnings: Vec::new(),
    })
}

// ----------------------------------------------------------------- Markdown

/// Starts a message. Returns the role the marker declares.
fn start_marker(line: &str) -> Option<&'static str> {
    let line = line.trim();
    let rest = line
        .strip_prefix("<!-- harness:transcript message=")?
        .strip_suffix("-->")?
        .trim();
    match rest {
        "user" => Some("user"),
        "assistant" => Some("assistant"),
        _ => None,
    }
}

fn is_end_marker(line: &str) -> bool {
    line.trim() == "<!-- harness:transcript end -->"
}

fn decode_markdown(text: &str) -> Result<Decoded, String> {
    let mut messages = Vec::new();
    let mut current: Option<(&'static str, String)> = None;
    let mut saw_marker = false;

    for line in text.lines() {
        if let Some(role) = start_marker(line) {
            // A start marker while a message is open means the previous export
            // omitted its end marker; flush rather than silently concatenating
            // two messages.
            flush(&mut current, &mut messages);
            current = Some((role, String::new()));
            saw_marker = true;
        } else if is_end_marker(line) {
            flush(&mut current, &mut messages);
        } else if let Some((_, body)) = current.as_mut() {
            body.push_str(line);
            body.push('\n');
        }
    }
    flush(&mut current, &mut messages);

    if !saw_marker {
        return Err(
            "this is neither a JSON transcript nor a Markdown export: no \
             <!-- harness:transcript message=… --> marker was found. /export writes both."
                .to_string(),
        );
    }

    let mut warnings = Vec::new();
    if text
        .lines()
        .any(|line| line.trim_start().starts_with("### Tool "))
    {
        warnings.push(
            "Markdown import keeps only the user and assistant text; tool calls and \
             results were skipped. Use the JSON export to keep them."
                .to_string(),
        );
    }
    Ok(Decoded { messages, warnings })
}

fn flush(current: &mut Option<(&'static str, String)>, messages: &mut Vec<ImportedMessage>) {
    let Some((role, body)) = current.take() else {
        return;
    };
    let content = body.trim_start_matches(['\n', '\r']).trim_end().to_string();
    if content.is_empty() {
        return;
    }
    messages.push(ImportedMessage {
        role: role.to_string(),
        content: Some(content),
        tool_calls: None,
        tool_call_id: None,
        tool_name: None,
        is_error: false,
        images: Vec::new(),
    });
}

// --------------------------------------------------------------- validation

/// A transcript the chat API would accept, before it is written.
///
/// This is the check that keeps a corrupted or hand-edited file from becoming a
/// session that fails on its first resumed turn: an assistant `tool_calls` row
/// must be followed by one result per call, and a tool result must belong to a
/// call that is actually pending.
fn validate(messages: &[ImportedMessage]) -> Result<(), String> {
    if messages.is_empty() {
        return Ok(());
    }
    if messages[0].role != "user" {
        return Err(format!(
            "a transcript must begin with a user message, not '{}'",
            messages[0].role
        ));
    }

    let mut pending: Vec<&str> = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        let position = index + 1;
        match message.role.as_str() {
            "user" => {
                if message.content.as_deref().unwrap_or("").trim().is_empty() {
                    return Err(format!("message {position} is an empty user message"));
                }
                if !pending.is_empty() {
                    return Err(format!(
                        "message {position} is a user message, but the tool result(s) for \
                         {} are still missing",
                        pending.join(", ")
                    ));
                }
            }
            "assistant" => {
                if !pending.is_empty() {
                    return Err(format!(
                        "message {position} is an assistant message, but the tool result(s) \
                         for {} are still missing",
                        pending.join(", ")
                    ));
                }
                let has_content = message
                    .content
                    .as_deref()
                    .is_some_and(|content| !content.trim().is_empty());
                let calls = message.tool_calls.as_deref().unwrap_or_default();
                if !has_content && calls.is_empty() {
                    return Err(format!("message {position} is an empty assistant message"));
                }
                for call in calls {
                    if call.id.trim().is_empty() || call.function.name.trim().is_empty() {
                        return Err(format!(
                            "message {position} has a tool call with no id or name"
                        ));
                    }
                    pending.push(&call.id);
                }
            }
            "tool" => {
                let Some(id) = message.tool_call_id.as_deref() else {
                    return Err(format!(
                        "message {position} is a tool result with no tool_call_id"
                    ));
                };
                if !pending.iter().any(|pending_id| *pending_id == id) {
                    return Err(format!(
                        "message {position} answers tool call '{id}', which is not pending"
                    ));
                }
                pending.retain(|pending_id| *pending_id != id);
            }
            other => {
                return Err(format!("message {position} has unsupported role '{other}'"));
            }
        }
    }
    if !pending.is_empty() {
        return Err(format!(
            "the transcript ends with no result for tool call(s) {}",
            pending.join(", ")
        ));
    }
    Ok(())
}
