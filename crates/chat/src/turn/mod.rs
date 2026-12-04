//! The tool loop, the permission gate, and the delegation hook.
//!
//! The loop is split in three so a sub-agent can reuse it:
//!
//! - [`run_turn`] is what the REPL, the TUI, and schedules call. It derives the
//!   full tool list and adapts `&mut dyn Approver` to [`ApprovalFlow`].
//! - [`run_turn_with`] is the same loop with an explicit tool set, a
//!   non-recursive approver type, and no steering. A sub-agent calls this one.
//! - `run_turn_inner` is the shared body. It is not generic: the `subagent`
//!   branch calls back into `run_turn_with`, so every frame that recurses has to
//!   be a boxed future rather than a type parameter that would grow with it.
//!
//! ## Cancellation
//!
//! [`CancelToken`] is shared between a UI event loop and a running turn. The
//! turn checks it at tool boundaries — before each model request and before
//! each tool call — instead of being dropped mid-flight. A cancelled turn
//! writes a normal `[tool error: <tool>] cancelled before this tool ran`
//! result for every tool call it does not run, so the transcript stays
//! replayable and the model can react if the session is resumed. A tool that
//! has already started runs to completion: a `bash` command is bounded by its
//! own timeout, and this token never interrupts it.

use std::sync::{Arc, Mutex};

use anyhow::Result;
use chat_protocol::{ChatMessage, ChatObserver, SessionOptions, ThinkingKwargs};
use permissions::{
    combine, AccessGrant, Action, Approval, ApprovalRequest, Approver, Policy, Rule, Verdict,
};
use reqwest::Client;
use serde_json::Value;
use store::{NewMessage, Session, Store};
use tools::{execute_tool, tools};

use crate::cancel::CancelToken;
use crate::stream::send_request;
use crate::subagent::{StepCounter, TurnReport};
use crate::wire::{ApiTool, ChatRequest};

/// Synthetic permission target for the model's `todo_*` tools.
pub(crate) const TODO_TARGET: &str = "todo:todos";

/// The tool the model uses to ask for a directory the sandbox does not expose.
pub(crate) const REQUEST_ACCESS_TOOL: &str = "request_access";

/// The tool that delegates work to a sub-agent.
pub(crate) const SUBAGENT_TOOL: &str = "subagent";

/// How long a turn waits for a human `ask` answer. `poll` is answered by the
/// UI's event loop. A person deciding needs minutes, so the cap is generous;
/// but it is a *backstop* for an unanswered prompt (user walked away, terminal
/// detached, or no panel was ever raised), so the wait is announced first and
/// never runs forever.
const APPROVAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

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

/// How a run of the tool loop answers an `ask` verdict.
///
/// A sub-agent run borrows the parent's approver, and the borrow has to outlive
/// the (boxed) nested future. Naming the shape here keeps `run_turn_with`
/// monomorphic instead of generic over the approver, which would make the
/// recursion in [`run_turn_with`] infinitely sized.
pub type ApprovalFlow<'a> = &'a mut (dyn Approver + 'a);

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
///
/// `cancel` is shared with the UI event loop. When it is set, the turn stops at
/// the next tool boundary: it writes a normal
/// `[tool error: <tool>] cancelled before this tool ran` result for every tool
/// call it does not run, and returns [`TurnReport`] with `cancelled: true`.
/// A tool that has already started runs to completion — this token never
/// interrupts an in-flight command.
#[allow(clippy::too_many_arguments)]
pub async fn run_turn(
    client: &Client,
    session: &mut Session,
    api_key: &str,
    options: &SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    store: &mut Store,
    observer: &mut dyn ChatObserver,
    approver: &mut dyn Approver,
    steering: &Steering,
    cancel: &CancelToken,
) -> Result<TurnReport> {
    let available: Vec<&str> = tools().iter().map(|spec| spec.name).collect();
    run_turn_inner(
        client,
        session,
        api_key,
        options,
        history,
        next_seq,
        store,
        observer,
        &mut *approver,
        steering,
        cancel,
        &available,
        // An interactive turn is bounded by the user's patience and Esc, not by a
        // tool-call budget.
        None,
    )
    .await
}

/// One run of the tool loop with an explicit tool set and a non-recursive
/// approver type.
///
/// This is the entry point a sub-agent uses: it gets its own tool list, no
/// steering (nobody types at a delegated run), and an approver that cannot pose
/// a question to a UI that is not there. Boxed because the `subagent` branch
/// calls back into it, and a plain recursive `async fn` has no size.
///
/// `counter` counts the tool calls this run executes. `None` means the count is
/// not wanted, which is what an interactive turn passes; the count comes back in
/// [`TurnReport::steps`].
///
/// A sub-agent inherits its parent's [`CancelToken`]: when the user stops the
/// turn, the delegation stops at its next tool boundary too, and it does not
/// finish its own tool loop after the user gave up.
#[allow(clippy::too_many_arguments)]
pub async fn run_turn_with<'a>(
    client: &'a Client,
    session: &'a mut Session,
    api_key: &'a str,
    options: &'a SessionOptions,
    history: &'a mut Vec<ChatMessage>,
    next_seq: &'a mut i64,
    store: &'a mut Store,
    observer: &'a mut dyn ChatObserver,
    approval: ApprovalFlow<'a>,
    tool_names: &'a [&'a str],
    cancel: &'a CancelToken,
    counter: Option<StepCounter>,
) -> Result<TurnReport> {
    Box::pin(run_turn_inner(
        client,
        session,
        api_key,
        options,
        history,
        next_seq,
        store,
        observer,
        approval,
        &Steering::default(),
        cancel,
        tool_names,
        counter,
    ))
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_turn_inner<'a>(
    client: &'a Client,
    session: &'a mut Session,
    api_key: &'a str,
    options: &'a SessionOptions,
    history: &'a mut Vec<ChatMessage>,
    next_seq: &'a mut i64,
    store: &'a mut Store,
    observer: &'a mut dyn ChatObserver,
    approval: ApprovalFlow<'a>,
    steering: &'a Steering,
    cancel: &'a CancelToken,
    tool_names: &'a [&'a str],
    counter: Option<StepCounter>,
) -> Result<TurnReport> {
    let mut counter = counter;
    let clean_base = session.base_url.trim_end_matches('/');
    let chat_url = format!("{}/chat/completions", clean_base);

    // Directory grants belong to the session row, not to the process: reset the
    // sandbox registry at every turn so a one-turn `y` approval from an earlier
    // turn (or a different session) cannot linger.
    //
    // A nested run does this too, and `run_subagent` saves and restores the
    // parent's set around it: without the restore, the child's empty grant list
    // would take away directories the user approved for the parent's remaining
    // steps, and only a `dyn`-free borrow stops that — the restore has to happen
    // in the delegation frame, which is where the parent's value is still known.
    tools::sandbox::set_access_grants(session.sandbox_grants.clone());

    let offered: Vec<&tools::ToolSpec> = tools()
        .iter()
        .filter(|spec| tool_names.contains(&spec.name))
        .collect();
    let api_tools: Vec<ApiTool> = offered
        .iter()
        .map(|t| ApiTool {
            r#type: "function".to_string(),
            function: (*t).clone(),
        })
        .collect();

    'tool_round: loop {
        // The user can ask the turn to stop. We honour it at tool boundaries
        // only: an in-flight request finishes, and a tool that has already
        // started runs to completion. Stopping here means the transcript stays
        // valid — every tool call the model made gets a result row.
        if cancel.is_cancelled() {
            observer.info("Turn cancelled at the next tool boundary.");
            break 'tool_round;
        }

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
            match Box::pin(send_request(chat_req, options.stream, options.thinking, observer))
                .await
            {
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
            // A cancelled turn must not start another tool call. Every call in
            // the batch still gets a result row, because an unanswered tool
            // call is exactly the half-written state this cancellation exists
            // to prevent. The flag is captured *before* the check so the result
            // written after the tool returns can say whether this call was the
            // one already running when the user asked to stop.
            let cancelled_before = cancel.is_cancelled();
            if cancelled_before {
                let result_str = cancellation_result(&call.function.name);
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

            observer.tool_call(&call.function.name, &call.function.arguments);
            let args: Value = serde_json::from_str(&call.function.arguments).unwrap_or(Value::Null);
            let tool_name = call.function.name.clone();

            // Permission check: a session with no stored rules stays
            // unrestricted (the historical behavior). Otherwise the policy is
            // evaluated on two axes: whether this tool may run, and what the
            // call touches (a path, a command line, or a URL).
            let access_request = tool_name == REQUEST_ACCESS_TOOL;
            let delegated = tool_name == SUBAGENT_TOOL;
            let access_grant = if access_request {
                access_grant_for_args(&args)
            } else {
                None
            };
            let tool_action = Action::tool(&tool_name);
            // A directory request is decided by the user, not by the folder
            // policy: the targets it names are exactly what the policy has not
            // seen yet. The tool axis can still deny the tool outright.
            let target_action = if access_request || delegated {
                None
            } else {
                action_for_tool(&tool_name, &args)
            };
            let command = command_for_tool(&tool_name, &args);

            let policy = policy_for_session(session);

            let mut asked: Vec<Action> = Vec::new();
            let tool_verdict = policy.allows(&tool_action).unwrap_or(Verdict::Denied);
            if tool_verdict == Verdict::Ask {
                asked.push(tool_action.clone());
            }
            let target_verdict = match &command {
                Some(command) => match policy.allows_bash(command) {
                    Ok(result) => {
                        asked.extend(result.asks);
                        result.verdict
                    }
                    Err(_) => Verdict::Denied,
                },
                None => match &target_action {
                    Some(action) => {
                        let verdict = policy.allows(action).unwrap_or(Verdict::Denied);
                        if verdict == Verdict::Ask {
                            asked.push(action.clone());
                        }
                        verdict
                    }
                    None => Verdict::Allowed,
                },
            };
            let mut verdict = combine(tool_verdict, target_verdict);
            // What the approver is shown, and what a session approval grants.
            let display_action = access_grant.as_ref().map(|grant| {
                if grant.write {
                    Action::write_file(&grant.path)
                } else {
                    Action::read_file(&grant.path)
                }
            });
            if access_request {
                // Consent is the point of the tool, so a permissive policy
                // (including an unrestricted session) must not skip the prompt.
                // A path that is already covered needs no second answer, and
                // malformed arguments fall through to the tool's own error.
                verdict = if verdict == Verdict::Denied {
                    Verdict::Denied
                } else if access_grant
                    .as_ref()
                    .is_none_or(|grant| already_granted(grant))
                {
                    Verdict::Allowed
                } else {
                    Verdict::Ask
                };
                // The tool axis asks about `request_access`, but the user needs
                // to see the directory and mode.
                asked.clear();
                if let Some(action) = &display_action {
                    asked.push(action.clone());
                }
            }
            let approval_target = if access_request {
                display_action.as_ref()
            } else {
                target_action.as_ref()
            };

            let mut session_grant = false;
            let denial = match verdict {
                Verdict::Allowed => None,
                Verdict::Denied => Some(match &target_action {
                    Some(action) => format!(
                        "permission denied: {} {}",
                        action.kind_label(),
                        action.target
                    ),
                    None => format!("permission denied: tool {}", tool_name),
                }),
                Verdict::Ask => {
                    let request = ApprovalRequest {
                        tool: &tool_name,
                        actions: &asked,
                        target: approval_target,
                    };
                    // Say which call is waiting before polling. A UI that fails
                    // to raise a panel otherwise leaves the turn silent for
                    // APPROVAL_TIMEOUT, with nothing on screen to explain it.
                    observer.warning(&format!(
                        "waiting for permission: {}",
                        request.summary()
                    ));
                    // `poll` lets the UI answer on its own event loop instead of
                    // blocking the turn thread; the sleep only paces the retry.
                    let deadline = tokio::time::Instant::now() + APPROVAL_TIMEOUT;
                    let answer = loop {
                        if let Some(answer) = approval.poll(&request) {
                            break Some(answer);
                        }
                        if tokio::time::Instant::now() >= deadline {
                            break None;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    };
                    match answer {
                        Some(Approval::Once) => None,
                        Some(Approval::Session) => {
                            if access_request {
                                // The grant itself becomes the session's
                                // permission (see `policy_for_session`), so no
                                // rule is inserted here. Persisting happens after
                                // the tool has validated the directory.
                                session_grant = true;
                            } else {
                                // Rules are first-match-wins, so a session grant has
                                // to precede the ask that produced it.
                                for action in &asked {
                                    session.permissions.insert(0, Rule::allow_action(action));
                                }
                                if let Err(error) =
                                    store.update_permissions(&session.id, &session.permissions)
                                {
                                    observer.warning(&format!(
                                        "could not save the session permission grant: {error:#}"
                                    ));
                                }
                            }
                            None
                        }
                        Some(Approval::Deny) => Some(format!(
                            "permission denied by the user: {}",
                            request.summary()
                        )),
                        None => {
                            let seconds = APPROVAL_TIMEOUT.as_secs();
                            observer.warning(&format!(
                                "permission request not answered within {seconds}s; denying {}",
                                request.summary()
                            ));
                            Some(format!(
                                "permission denied: no answer within {seconds}s"
                            ))
                        }
                    }
                }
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

            // A delegation is handled here rather than in `execute_tool`, which is
            // synchronous and cannot await the nested run. It is boxed for the
            // same reason `run_turn_with` is: the callee is this function.
            if let Some(counter) = counter.as_mut() {
                counter.record();
            }
            let result = if delegated {
                Box::pin(delegate(
                    client,
                    session,
                    api_key,
                    store,
                    observer,
                    &args,
                    tool_names,
                    cancel,
                    approval,
                ))
                .await
            } else {
                // Run blocking tool work off the async worker so the UI can
                // paint the request while a slow command runs.
                let name = tool_name.clone();
                let args = args.clone();
                match tokio::task::spawn_blocking(move || execute_tool(&name, &args)).await {
                    Ok(result) => result,
                    Err(error) => Err(format!("tool task failed: {}", error)),
                }
            };
            let is_error = result.is_err();
            let mut result_str = match result {
                Ok(text) => format!("[tool result: {}]\n{}", call.function.name, text),
                Err(e) => format!("[tool error: {}]\n{}", call.function.name, e),
            };
            // This call started before the cancel request and ran to
            // completion: it cannot be interrupted, so the model is told that
            // its output is whole but may be unwanted, instead of the report
            // suggesting the turn stopped before it.
            if !cancelled_before && cancel.is_cancelled() {
                result_str.push_str(
                    "\n\n[cancelled: the user stopped the turn while this tool was \
                     already running, so it was allowed to finish]",
                );
            }
            observer.tool_result(&call.function.name, &result_str, is_error);

            // The tool has validated the directory and installed the grant in the
            // process-wide sandbox registry. Only a session approval makes it
            // part of the row, and only *this* call's grant: an earlier `y`
            // approval in the same turn stays one-turn.
            if session_grant
                && !is_error
                && let Some(grant) = &access_grant
            {
                match session
                    .sandbox_grants
                    .iter_mut()
                    .find(|existing| existing.path == grant.path)
                {
                    Some(existing) => existing.write |= grant.write,
                    None => session.sandbox_grants.push(grant.clone()),
                }
                if let Err(error) =
                    store.update_sandbox_grants(&session.id, &session.sandbox_grants)
                {
                    observer.warning(&format!(
                        "could not save the session access grant: {error:#}"
                    ));
                }
            }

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

    let steps = counter
        .as_ref()
        .map(|counter| counter.steps())
        .unwrap_or(0);
    Ok(TurnReport {
        steps,
        cancelled: cancel.is_cancelled(),
    })
}

/// Runs one delegation and turns its report into the parent's tool result.
///
/// Every failure — no host installed, an unknown agent, a provider that is not
/// saved, a nested request error — becomes an `Err` here, which `run_turn_inner`
/// records as an ordinary `[tool error: subagent]` row. The parent model can then
/// correct the request; the alternative (ending the parent's turn) would lose the
/// work already done in it.
async fn delegate(
    client: &Client,
    session: &mut Session,
    api_key: &str,
    store: &mut Store,
    observer: &mut dyn ChatObserver,
    args: &Value,
    tool_names: &[&str],
    cancel: &CancelToken,
    approval: ApprovalFlow<'_>,
) -> Result<String, String> {
    let request =
        crate::subagent::SubagentRequest::parse(args).map_err(|error| format!("{:#}", error))?;
    observer.info(&format!(
        "delegating to {}{} …",
        if request.agent.is_empty() {
            "a sub-agent".to_string()
        } else {
            format!("agent '{}'", request.agent)
        },
        if request.task.chars().count() > 120 {
            format!(": {}…", request.task.chars().take(120).collect::<String>())
        } else {
            format!(": {}", request.task)
        }
    ));
    let report = crate::subagent::run_subagent(
        client,
        store,
        session,
        api_key,
        tool_names,
        &request,
        observer,
        approval,
        cancel,
    )
    .await
    .map_err(|error| format!("{:#}", error))?;
    let text = report.to_tool_text();
    observer.info(&format!(
        "sub-agent {} finished ({} tool call(s), session {}).",
        if report.agent.is_empty() {
            "run".to_string()
        } else {
            format!("'{}'", report.agent)
        },
        report.steps,
        report.session_id
    ));
    Ok(text)
}

/// Maps a tool call to the target action it represents, if any.
///
/// Path-based tools are checked against the path they touch (defaulting to the
/// working directory when the argument is omitted). Tools with no filesystem,
/// command, or network target (the knowledge tools) return `None`: the tool
/// axis decides them, and inventing a command target would deny them by
/// accident.
pub(crate) fn action_for_tool(tool_name: &str, args: &Value) -> Option<Action> {
    let arg = |key: &str| args.get(key).and_then(Value::as_str).unwrap_or("");
    let path_or_cwd = |key: &str| match arg(key) {
        "" => ".",
        path => path,
    };
    match tool_name {
        "read_file" | "read_lines" => Some(Action::read_file(arg("path"))),
        "list_dir" | "grep" => Some(Action::read_file(path_or_cwd("path"))),
        "find_files" => Some(Action::read_file(path_or_cwd("base"))),
        "write_file" | "str_replace" => Some(Action::write_file(arg("path"))),
        "bash" => Some(Action::run_command(arg("command"))),
        "execute" => Some(Action::run_command(arg("program"))),
        "web_fetch" => Some(Action::network(arg("url"))),
        "web_search" => Some(Action::network(arg("query"))),
        // A directory request is answered by the user, not by the path policy;
        // `run_turn` supplies the display action from the grant instead.
        "request_access" => None,
        // TODO items live in session memory, not on disk, so they use a
        // synthetic `todo:todos` target under the normal read/write kinds.
        "todo_list" => Some(Action::read_file(TODO_TARGET)),
        "todo_add" | "todo_toggle" | "todo_rename" | "todo_remove" => {
            Some(Action::write_file(TODO_TARGET))
        }
        // The knowledge tools have no target axis; the tool axis governs them.
        "recall" | "note_add" | "note_search" | "memory_add" | "memory_search" => None,
        // A delegation names an agent, not a path or a command: the tool axis
        // governs it, and the sub-agent's own calls carry the real targets.
        "subagent" => None,
        _ => None,
    }
}

/// The full command line for the tools that run one, so the shell policy can
/// inspect every program in it.
pub(crate) fn command_for_tool(tool_name: &str, args: &Value) -> Option<String> {
    let arg = |key: &str| args.get(key).and_then(Value::as_str).unwrap_or("");
    match tool_name {
        "bash" => Some(arg("command").to_string()),
        "execute" => {
            let program = arg("program");
            let args = args
                .get("args")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();
            Some(if args.is_empty() {
                program.to_string()
            } else {
                format!("{program} {args}")
            })
        }
        _ => None,
    }
}

/// The permission policy for one tool call: the session's own rules, preceded
/// by allow rules derived from its directory grants.
///
/// A grant is the sandbox counterpart of a rule. Without this, a directory the
/// user approved for `bash` would still be rejected for `write_file`, because
/// the default profile denies every absolute write before the generic allow
/// rules are reached.
pub(crate) fn policy_for_session(session: &Session) -> Policy {
    if session.permissions.is_empty() {
        return Policy::allow_all();
    }
    let mut rules = Vec::new();
    for grant in tools::sandbox::access_grants() {
        let path = grant.path.trim_end_matches('/').to_string();
        rules.push(Rule::allow_read(path.clone()));
        rules.push(Rule::allow_read(format!("{path}/**")));
        if grant.write {
            rules.push(Rule::allow_write(path.clone()));
            rules.push(Rule::allow_write(format!("{path}/**")));
        }
    }
    Policy::new()
        .with_rules(rules)
        .with_rules(session.permissions.iter().cloned())
}

/// The grant a `request_access` call asks for, or `None` when its arguments are
/// malformed or the path does not exist. The tool reports those cases itself,
/// so they must not produce a permission prompt.
pub(crate) fn access_grant_for_args(args: &Value) -> Option<AccessGrant> {
    let path = args.get("path").and_then(Value::as_str)?;
    let write = match args
        .get("access")
        .and_then(Value::as_str)
        .unwrap_or("read")
    {
        "read" => false,
        "write" => true,
        _ => return None,
    };
    let canonical = std::fs::canonicalize(path).ok()?;
    let canonical = canonical.to_string_lossy().to_string();
    // The tool rejects these too; returning `None` here means the user is not
    // asked to approve a directory that cannot be granted.
    if canonical == "/" || !std::path::Path::new(&canonical).is_dir() {
        return None;
    }
    Some(if write {
        AccessGrant::write(canonical)
    } else {
        AccessGrant::read(canonical)
    })
}

/// True when an existing grant already covers `wanted`, so asking again would
/// only cost the user another prompt.
fn already_granted(wanted: &AccessGrant) -> bool {
    tools::sandbox::access_grants()
        .iter()
        .any(|grant| grant.covers(wanted))
}

/// The result written for a tool call that a cancelled turn does not run.
///
/// Every tool call the model made gets a result row, because an unanswered
/// tool call leaves the store in a half-written state. This is pure so it can
/// be tested without an HTTP server.
pub(crate) fn cancellation_result(tool_name: &str) -> String {
    format!("[tool error: {tool_name}] cancelled before this tool ran")
}
