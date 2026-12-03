//! The assistant -> tool -> assistant request loop.

use std::sync::{Arc, Mutex};

use anyhow::Result;
use chat_protocol::{ChatMessage, ChatObserver, SessionOptions, ThinkingKwargs};
use permissions::{Action, Policy, Verdict};
use reqwest::Client;
use serde_json::Value;
use store::{NewMessage, Session, Store};
use tools::{execute_tool, tools};

use crate::stream::send_request;
use crate::wire::{ApiTool, ChatRequest};

/// Synthetic permission target for the model's `todo_*` tools.
pub(crate) const TODO_TARGET: &str = "todo:todos";

/// Steering messages typed while a turn is already running.
///
/// The UI owns the text; this handle is the shared mailbox between the event
/// loop (which fills it) and the turn (which drains it at tool boundaries). It
/// is cheap to clone, so the UI can hold a copy while the turn owns another.
#[derive(Clone, Default)]
pub struct Steering {
    pending: Arc<Mutex<Vec<String>>>,
}

impl Steering {
    /// Queues a message for the running turn. Returns `false` when the text is
    /// empty after trimming.
    pub fn push(&self, text: &str) -> bool {
        let text = text.trim();
        if text.is_empty() {
            return false;
        }
        // A poisoned lock only means another thread panicked mid-push; the
        // queue is still usable, so recover rather than dropping the message.
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(text.to_string());
        true
    }

    /// Removes and returns every queued message.
    pub fn drain(&self) -> Vec<String> {
        std::mem::take(
            &mut *self
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }

    /// Whether the user has queued anything the turn has not read yet.
    pub fn is_empty(&self) -> bool {
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_empty()
    }
}

/// Runs one user turn: sends the current history, executes any tool calls, and
/// appends every assistant/tool message to both `history` and the store.
///
/// The caller is responsible for appending the user message first. The function
/// reports thinking blocks, tool output, and the final assistant text through
/// `observer`; the REPL layer owns prompts and slash commands.
///
/// `steering` is drained at every tool boundary: a message typed mid-turn is
/// appended as a user message so the model reads it on the next request instead
/// of the user having to interrupt and retype it. When the model has already
/// produced its answer, the turn sends one more request so the steering message
/// is answered rather than dropped.
#[allow(clippy::too_many_arguments)]
pub async fn run_turn(
    client: &Client,
    session: &Session,
    api_key: &str,
    options: &SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    store: &mut Store,
    observer: &mut dyn ChatObserver,
    steering: &Steering,
) -> Result<()> {
    let clean_base = session.base_url.trim_end_matches('/');
    let chat_url = format!("{}/chat/completions", clean_base);

    let api_tools: Vec<ApiTool> = tools()
        .iter()
        .map(|t| ApiTool {
            r#type: "function".to_string(),
            function: t.clone(),
        })
        .collect();

    'tool_round: loop {
        // Anything typed while the previous step ran. Taking the queue empties
        // it, so a message is never sent to the model twice.
        let queued = steering.drain();
        if !queued.is_empty() {
            let text = queued.join("\n\n");
            history.push(ChatMessage {
                role: "user".to_string(),
                content: Some(text.clone()),
                tool_call_id: None,
                tool_calls: None,
            });
            store.append_message(&session.id, *next_seq, &NewMessage::user(&text))?;
            *next_seq += 1;
            observer.steering(&text);
        }

        let payload = ChatRequest {
            model: session.model.clone(),
            messages: history.clone(),
            stream: options.stream,
            chat_template_kwargs: ThinkingKwargs {
                thinking: options.thinking,
            },
            tools: Some(api_tools.clone()),
            tool_choice: Some(options.tool_choice.clone()),
        };

        let mut chat_req = client.post(&chat_url).json(&payload);
        if !api_key.is_empty() {
            chat_req = chat_req.bearer_auth(api_key);
        }

        let (msg, streamed) =
            match send_request(chat_req, options.stream, options.thinking, observer).await {
                Ok(result) => result,
                Err(error) => {
                    observer.error(&error);
                    break 'tool_round;
                }
            };

        // Streaming already forwarded reasoning deltas; only non-streamed
        // reasoning needs the complete block reported here.
        if !streamed.reasoning
            && options.thinking
            && let Some(reasoning) = msg
                .reasoning_content
                .as_deref()
                .map(str::trim)
                .filter(|reasoning| !reasoning.is_empty())
        {
            observer.thinking(reasoning);
        }

        // Persist the assistant message exactly as it will be replayed.
        let tool_calls_json = if msg.tool_calls.is_empty() {
            None
        } else {
            Some(serde_json::to_string(&msg.tool_calls)?)
        };
        history.push(ChatMessage {
            role: msg.role,
            content: msg.content.clone(),
            tool_call_id: None,
            tool_calls: if msg.tool_calls.is_empty() {
                None
            } else {
                Some(msg.tool_calls.clone())
            },
        });
        store.append_message(
            &session.id,
            *next_seq,
            &NewMessage::assistant(
                msg.content.as_deref(),
                tool_calls_json.as_deref(),
                msg.reasoning_content.as_deref(),
            ),
        )?;
        *next_seq += 1;

        // Streamed content was already printed/appended as it arrived. For a
        // non-streamed response, show any content even when tool calls follow.
        if !streamed.assistant {
            match msg.content.as_deref().filter(|content| !content.is_empty()) {
                Some(content) => observer.assistant(content),
                None if msg.tool_calls.is_empty() => observer.assistant("(no content)"),
                None => {}
            }
        }

        if msg.tool_calls.is_empty() {
            // The model finished its answer. If the user steered while it was
            // generating, answering with a fresh request is better than
            // dropping their message until after the current answer, so go
            // around once more. With nothing queued this is the normal exit.
            if steering.is_empty() {
                break 'tool_round;
            }
            continue 'tool_round;
        }

        // Execute each tool call and feed results back.
        for call in msg.tool_calls {
            observer.tool_call(&call.function.name, &call.function.arguments);
            let args: Value = serde_json::from_str(&call.function.arguments).unwrap_or(Value::Null);
            let tool_name = call.function.name.clone();

            // Permission check: a session with no stored rules stays
            // unrestricted (the historical behavior), while a session whose
            // rules came from an activated agent is evaluated deny-by-default.
            let action = action_for_tool(&tool_name, &args);

            let policy = if session.permissions.is_empty() {
                Policy::allow_all()
            } else {
                session
                    .permissions
                    .iter()
                    .cloned()
                    .fold(Policy::new(), |policy, rule| policy.with_rule(rule))
            };
            let denial = match policy.allows(&action) {
                Ok(Verdict::Allowed) => None,
                Ok(Verdict::Denied) => Some(format!(
                    "permission denied: {} {}",
                    action.kind_label(),
                    action.target
                )),
                Err(error) => Some(format!("permission check failed: {error}")),
            };
            if let Some(reason) = denial {
                let result_str = format!("[tool error: {}]\n{}", call.function.name, reason);
                let is_error = true;
                observer.tool_result(&call.function.name, &result_str, is_error);
                store.append_message(
                    &session.id,
                    *next_seq,
                    &NewMessage::tool(&call.id, &call.function.name, &result_str, is_error),
                )?;
                *next_seq += 1;
                history.push(ChatMessage {
                    role: "tool".to_string(),
                    content: Some(result_str),
                    tool_call_id: Some(call.id),
                    tool_calls: None,
                });
                continue;
            }

            // Run blocking tool work off the async worker so the UI can paint
            // the request while a slow command runs.
            let result =
                match tokio::task::spawn_blocking(move || execute_tool(&tool_name, &args)).await {
                    Ok(result) => result,
                    Err(error) => Err(format!("tool task failed: {}", error)),
                };
            let is_error = result.is_err();
            let result_str = match result {
                Ok(text) => format!("[tool result: {}]\n{}", call.function.name, text),
                Err(e) => format!("[tool error: {}]\n{}", call.function.name, e),
            };
            observer.tool_result(&call.function.name, &result_str, is_error);

            store.append_message(
                &session.id,
                *next_seq,
                &NewMessage::tool(&call.id, &call.function.name, &result_str, is_error),
            )?;
            *next_seq += 1;

            history.push(ChatMessage {
                role: "tool".to_string(),
                content: Some(result_str),
                tool_call_id: Some(call.id),
                tool_calls: None,
            });
        }
        // Loop again so the model sees the tool results.
    }

    Ok(())
}

/// Maps a tool call to the permission action it represents.
///
/// Path-based tools are checked against the path they touch (defaulting to the
/// working directory when the argument is omitted). Tools added later fall
/// through as commands, so they still go through the policy instead of
/// bypassing it on restricted sessions or being denied on unrestricted ones.
pub(crate) fn action_for_tool(tool_name: &str, args: &Value) -> Action {
    let arg = |key: &str| args.get(key).and_then(Value::as_str).unwrap_or("");
    let path_or_cwd = |key: &str| match arg(key) {
        "" => ".",
        path => path,
    };
    match tool_name {
        "read_file" | "read_lines" => Action::read_file(arg("path")),
        "list_dir" | "grep" => Action::read_file(path_or_cwd("path")),
        "find_files" => Action::read_file(path_or_cwd("base")),
        "write_file" | "str_replace" => Action::write_file(arg("path")),
        "bash" => Action::run_command(arg("command")),
        "execute" => Action::run_command(arg("program")),
        "web_fetch" => Action::network(arg("url")),
        "web_search" => Action::network(arg("query")),
        // TODO items live in session memory, not on disk, so they use a
        // synthetic `todo:todos` target under the normal read/write kinds.
        "todo_list" => Action::read_file(TODO_TARGET),
        "todo_add" | "todo_toggle" | "todo_rename" | "todo_remove" => {
            Action::write_file(TODO_TARGET)
        }
        _ => Action::run_command(tool_name),
    }
}
