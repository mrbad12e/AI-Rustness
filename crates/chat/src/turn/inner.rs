use chat_protocol::{Dialect, Role};

use crate::dialect;
use crate::stream::send_request;

use super::*;

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_turn_inner<'a>(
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
    tool_names: &'a [String],
    counter: Option<StepCounter>,
    init: bool,
) -> Result<TurnReport> {
    let mut explore = init;
    let mut init_written = false;
    let mut counter = counter;
    let mut metrics = counter
        .as_ref()
        .map(|_| crate::subagent::RequestMetrics::default());
    // The active API key: starts as the caller's key and is reassigned when a
    // fallback switch changes the provider. A local `String` rather than a
    // reborrow of the parameter, because the parameter is `&str` and the
    // fallback's key lives in the `FallbackTarget`.
    let mut active_api_key = api_key.to_string();
    // Which fallback entry to try next. Advanced when the current provider
    // exhausts its retries on a transient failure; reset is not needed because
    // a successful request never reaches the fallback code.
    let mut fallback_index: usize = 0;

    // The root session id of this turn: a child's `parent_id` is the leader's id,
    // and delegation is at most one level deep, so the whole delegation tree shares
    // this id. Tagging notes with it turns the notes table into a shared bus: a
    // later sub-agent can `note_search` scope "run" and read what an earlier one
    // recorded, and the leader sees the same pool.
    let note_run = if session.parent_id.is_empty() {
        session.id.clone()
    } else {
        session.parent_id.clone()
    };

    // The swarm run channel resolves its run from this session, so the session is
    // what travels — never a run id. `spawn` and `mailbox_send` look the run up
    // through it (`store::Store::run_for_orchestrator`), which is why a model cannot
    // address a foreign run and an ordinary session resolves to none.
    let swarm_session = tools::SwarmSession {
        session_id: session.id.clone(),
        parent_id: session.parent_id.clone(),
        agent: session.agent.clone(),
    };

    // TODO items belong to the session whose turn created them, not to the whole
    // delegation tree. The leader's plan and an explorer's checklist are separate
    // work: sharing one list made the pane unreadable and let either side toggle
    // the other's items. The label is display-only (the id is what scopes).
    let todo_owner = session.id.clone();
    let todo_label = if !session.agent.is_empty() {
        session.agent.clone()
    } else if session.parent_id.is_empty() {
        "leader".to_string()
    } else {
        "sub-agent".to_string()
    };

    // Directory grants belong to the session row and the user's project
    // approvals, not to the process: reset the sandbox registry at every turn so
    // a one-turn `y` approval from an earlier turn (or a different session)
    // cannot linger.
    //
    // A nested run does this too, and `run_subagent` saves and restores the
    // parent's set around it: without the restore, the child's grant list would
    // take away directories the user approved for the parent's remaining steps,
    // and only a `dyn`-free borrow stops that — the restore has to happen in the
    // delegation frame, which is where the parent's value is still known.
    tools::sandbox::set_access_grants(turn_grants(session));
    // The subset of those that outlives the turn: the session row and the user's
    // project approvals, but *not* a one-turn `y` answer. `background_exec` reads
    // this to refuse a job whose sandbox would keep a temporary grant alive for
    // as long as it runs (bwrap fixes its mounts at `exec`).
    tools::sandbox::set_persistent_grants(merge_grants(
        &session.sandbox_grants,
        &user_approvals(session).access,
    ));

    // Built once, at the turn boundary. `api_tools` is never rebuilt between
    // rounds: mutating the tool array mid-turn invalidates the provider's prompt
    // cache and can make the model's earlier reasoning about the available tools
    // wrong. A lazily connected server's tools therefore appear from the *next*
    // turn on, which is the documented lazy-connect behaviour.
    let mut offered: Vec<tools::ToolSpec> = tools()
        .iter()
        .filter(|spec| tool_names.iter().any(|n| n == spec.name.as_ref()))
        .filter(|spec| !init || spec.name == "write_file")
        .cloned()
        .collect();
    // MCP tools are discovered at runtime, so they cannot come from the static
    // list. They are filtered by the same `tool_names`, and a child's list never
    // contains an `mcp__` alias, so this is doubly excluded from sub-agents.
    if let Some(hub) = mcp::hub() {
        for spec in hub.tools() {
            if tool_names.iter().any(|n| n == spec.name.as_ref())
                && !offered.iter().any(|known| known.name == spec.name)
            {
                offered.push(spec);
            }
        }
    }
    // The tool specs are handed to the dialect as-is; each converts them into its
    // own declaration shape at plan time (`input_schema` for Anthropic, the
    // capitalised `Schema` vocabulary for Gemini). Building the OpenAI declaration
    // list here would force the two other dialects to unbuild it.

    // Why the loop stopped short, if it did. Set at the two `break 'tool_round`
    // sites that mean "something went wrong" and read into `TurnReport` at the
    // end; the cancellation break sets nothing because `cancelled` already says it.
    let mut failure: Option<String> = None;
    let mut guidance = crate::tool_guidance::Guidance::new(&offered, store);
    let extra = guidance.prompt(!session.parent_id.is_empty());

    // Every (tool, target) this turn has already refused, with the reason. It
    // outlives the round on purpose: the rules it is judged against do not
    // change between rounds, so a refusal stays true for the whole turn. See the
    // `repeat` handling below for why this exists.
    //
    // The alternative — removing a denied tool from `api_tools` — is not
    // available: that array is built once per turn and never rebuilt, because
    // mutating it invalidates the provider's prompt cache (see the note at its
    // definition). So the model keeps being offered the tool and has to be told
    // in words, in history, that asking is wasted.
    let mut denied_tools: std::collections::HashSet<(String, String, String)> =
        std::collections::HashSet::new();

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
            history.push(ChatMessage::new(Role::USER, text.clone()));
            store.append_message(&session.id, *next_seq, &NewMessage::user(&text))?;
            *next_seq += 1;
            observer.steering(&text);
        }

        let exploring = std::mem::take(&mut explore);
        let (msg, streamed) = if exploring {
            let args = serde_json::json!({
                "agent": "explorer",
                "scope": "repo",
                "task": "Inspect this repository read-only to prepare a short root AGENTS.md. Look at the README, manifests, CI and nearby docs for verified setup, build, test and lint commands, key directories, and important local conventions or gotchas. Report concrete findings with source paths. Omit guesses and generic AI advice. Do not create or edit files."
            });
            (
                crate::stream::ChatResponseMessage {
                    content: None,
                    tool_calls: vec![chat_protocol::ToolCall::function(
                        format!("init_explorer_{next_seq}"),
                        SUBAGENT_TOOL,
                        args.to_string(),
                    )],
                    role: "assistant".to_string(),
                    reasoning_content: None,
                },
                crate::stream::StreamedOutput::default(),
            )
        } else {
            // Recomputed each iteration, because a fallback switch changes
            // `session.base_url`, `session.model` *and* `session.dialect` — a fallback
            // may be a different vendor, not merely a different host, so the request has
            // to be rebuilt in the other protocol rather than re-pointed.
            let wire = dialect::wire_for(Dialect::parse(&session.dialect));
            let clean_base = session.base_url.trim_end_matches('/');

            // The request is rebuilt per attempt by `send_request`, which owns the
            // retry (`Failure::is_retryable` decides: a `429`/`5xx`, a timeout, or a
            // connection failure is retried; a failed stream is not, because its
            // deltas were already reported). The wait is interruptible by `cancel`, so
            // a wide retry budget cannot outlast Esc.
            //
            // `plan` is called inside the closure, not before it, so a retry cannot
            // re-send a body built for an endpoint the previous attempt already left.
            let mut plan_failure: Option<Failure> = None;
            let request_options =
                crate::effort_registry::request_options(&session.provider, &session.model, options);
            let planned = crate::tool_guidance::with_prompt(history, &extra, |messages| {
                dialect::dialect_plan_with_cap(
                    wire,
                    session.model.as_str(),
                    clean_base,
                    messages,
                    &request_options,
                    &offered,
                    None, // Structured output belongs to the tool-less one-shots.
                    active_api_key.as_str(),
                    options.max_output_tokens,
                )
            });
            let plan = match planned {
                Ok(plan) => Some(plan),
                Err(failure) => {
                    // A body that will not serialize is not a provider failure and
                    // retrying cannot fix it, so it ends the turn with the reason.
                    plan_failure = Some(failure);
                    None
                }
            };
            let Some(plan) = plan else {
                let error = plan_failure.expect("a missing plan always carries its failure");
                let message = error.message("chat request");
                failure = Some(message.clone());
                observer.error(&message);
                break 'tool_round;
            };

            let (msg, streamed) = match Box::pin(send_request(
                || {
                    let mut request = client
                        .post(plan.url())
                        .header(reqwest::header::CONTENT_TYPE, "application/json")
                        .json(plan.body());
                    // The endpoint already says which dialect it speaks, so the reply is
                    // read by the *same* wire — a retry cannot change one without the
                    // other.
                    request = plan.auth().apply(request);
                    request
                },
                wire,
                options.stream,
                options.thinking,
                observer,
                options,
                cancel,
            ))
            .await
            {
                Ok(result) => result,
                Err(error) => {
                    // A gateway that retired `/chat/completions` says so with a
                    // `400 chat_completions_disabled` (or a `404` naming the
                    // endpoint) and expects `/responses`. That is not a transient
                    // failure, so the retry policy stops on it — but the turn does
                    // not have to: the same conversation re-spoken in the Responses
                    // dialect works. The switch is persisted with the *stored*
                    // dialect, because a resumed session that kept `openai` would
                    // hit the same 400 on its first request.
                    if let Some(next) =
                        Dialect::parse(&session.dialect).after_chat_completions_disabled()
                        && dialect::chat_completions_disabled(&error)
                    {
                        session.dialect = next.as_str().to_string();
                        if let Err(err) = store.update_provider(
                            &session.id,
                            &session.provider,
                            &session.base_url,
                            &session.model,
                            &session.dialect,
                            session.context_window,
                        ) {
                            observer.warning(&format!(
                                "could not persist the switch to {}: {err:#}",
                                next.label()
                            ));
                        }
                        observer.info(&format!(
                            "the provider has disabled /chat/completions; switching this session \
                             to the {} and retrying",
                            next.label()
                        ));
                        continue 'tool_round;
                    }
                    // A transient failure may be recoverable by switching to a
                    // fallback provider. Only retryable failures (429, 5xx,
                    // connection, timeout) are worth trying — a bad key or a
                    // wrong model on the next provider would not help.
                    let fallbacks = super::fallbacks();
                    if error.is_retryable() && fallback_index < fallbacks.len() {
                        let next = &fallbacks[fallback_index];
                        fallback_index += 1;
                        observer.info(&format!(
                            "provider '{}' failed ({}), switching to fallback '{}' (model '{}')",
                            session.provider,
                            error.message("chat request"),
                            next.provider,
                            next.model,
                        ));
                        // Update the session in memory and in the store, so a
                        // resume keeps the provider it ended on.
                        session.provider = next.provider.clone();
                        session.base_url = next.base_url.clone();
                        session.model = next.model.clone();
                        session.context_window = 0; // Fallback targets don't advertise a window.
                        // A fallback may be a different vendor, so the protocol
                        // switches with the endpoint. Persisted together, because a
                        // resumed session that kept the old dialect would send an
                        // OpenAI body to an Anthropic URL.
                        session.dialect = next.dialect.as_str().to_string();
                        active_api_key = next.api_key.clone();
                        if let Err(err) = store.update_provider(
                            &session.id,
                            &session.provider,
                            &session.base_url,
                            &session.model,
                            &session.dialect,
                            session.context_window,
                        ) {
                            observer
                                .warning(&format!("could not persist fallback switch: {err:#}"));
                        }
                        // Retry the request with the new provider. The next
                        // iteration of the loop rebuilds the payload (which
                        // reads `session.model`) and the chat URL (which reads
                        // `session.base_url`).
                        continue 'tool_round;
                    }
                    // Keep the reason for the caller: `observer.error` is the
                    // only thing the *user* sees, and it writes no message row,
                    // so a delegation would otherwise lose the cause entirely.
                    //
                    // A cancellation is not an error to explain — the user did it
                    // and `cancelled`/`subagent.rs` already say so — so the advice
                    // line is reserved for a failure the user could act on.
                    let message = error.message("chat request");
                    failure = Some(message.clone());
                    observer.error(&message);
                    if let Some(advice) = error.advice() {
                        observer.warning(advice);
                    }
                    break 'tool_round;
                }
            };

            if let (Some(metrics), Some(counter)) = (&mut metrics, &counter) {
                let prompt = crate::subagent::PromptSample::measure(
                    history,
                    &extra,
                    plan.body(),
                    counter.note_chars,
                );
                metrics.record(
                    session,
                    msg.reasoning_content.as_deref(),
                    streamed.usage,
                    prompt,
                    msg.tool_calls.len(),
                );
            }
            (msg, streamed)
        };

        // The provider's own numbers for this request, recorded before anything
        // else is done with the reply. Every tool round is another request, and a
        // request that produced only tool calls still cost what it cost. A
        // provider that sent no `usage` is skipped rather than written as zero:
        // "unknown" and "free" are different answers to `/cost`, and a zero row
        // would count the request while contributing nothing to the total.
        //
        // Written here rather than reported to the caller because this loop is the
        // only place that sees every request, and it already holds the `Store`; a
        // failed write must not kill the turn, so it is a warning.
        if let Some(usage) = streamed.usage.filter(|usage| usage.is_reported())
            && let Err(error) = store.record_usage(
                &session.id,
                store::RequestKind::Chat,
                &session.model,
                usage.input,
                usage.output,
            )
        {
            observer.warning(&format!("could not record token usage: {error:#}"));
        }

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
        history.push(ChatMessage::from_response(
            msg.role.into(),
            msg.content.clone(),
            msg.tool_calls.clone(),
        ));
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
            if init {
                let message = "/init finished without creating AGENTS.md".to_string();
                observer.warning(&message);
                failure = Some(message);
                break 'tool_round;
            }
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
                history.push(ChatMessage::tool_result(call.id, result_str));
                continue;
            }

            observer.tool_call(&call.function.name, &call.function.arguments);
            let args: Value = serde_json::from_str(&call.function.arguments).unwrap_or(Value::Null);
            let tool_name = call.function.name.clone();
            let unavailable = !exploring && !tool_names.contains(&tool_name);
            let wrong_init_call = init
                && !exploring
                && (tool_name != "write_file"
                    || args.get("path").and_then(Value::as_str) != Some("AGENTS.md")
                    || args
                        .get("content")
                        .and_then(Value::as_str)
                        .is_none_or(|text| text.trim().is_empty()));
            if unavailable || wrong_init_call {
                let reason = if wrong_init_call {
                    "/init only permits creating AGENTS.md in the working directory"
                } else {
                    "this tool was not offered for this turn"
                };
                let result = format!("[tool error: {tool_name}]\n{reason}");
                observer.tool_result(&tool_name, &result, true);
                store.append_message(
                    &session.id,
                    *next_seq,
                    &NewMessage::tool(&call.id, &tool_name, &result, true),
                )?;
                *next_seq += 1;
                history.push(ChatMessage::tool_result(call.id, result));
                continue;
            }

            // Permission check: a session with no stored rules stays
            // unrestricted (the historical behavior). Otherwise the policy is
            // evaluated on two axes: whether this tool may run, and what the
            // call touches (a path, a command line, or a URL).
            let access_request = tool_name == REQUEST_ACCESS_TOOL;
            let delegated = tool_name == SUBAGENT_TOOL;
            // MCP tools are the only names in the `mcp__` namespace: built-ins
            // are all bare snake_case. The alias is local only — `hub.call`
            // looks it up and sends the server's real name. `action_for_tool`
            // deliberately returns `None` for these: a stdio server has no path,
            // command, or URL the harness can attribute, so `Action::tool`
            // above is the whole gate and `ask_tool("*")` makes it ask.
            let is_mcp = tool_name.starts_with(MCP_TOOL_PREFIX);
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
                action_for_tool(&tool_name, &args, true)
            };
            // The same target as the model spelled it. Resolution may only ever
            // narrow a permission: `/tmp/link` is allowed where it points and
            // denied as an absolute path, and honouring the resolved allow alone
            // would let a symlink be used to reach anything outside the roots.
            let raw_target_action = if access_request || delegated {
                None
            } else {
                action_for_tool(&tool_name, &args, false)
            };
            let command = command_for_tool(&tool_name, &args);

            let policy = policy_for_session(session);

            let mut asked: Vec<Action> = Vec::new();
            let mut denied_programs: Vec<String> = Vec::new();
            let tool_verdict = policy.allows(&tool_action).unwrap_or(Verdict::Denied);
            if tool_verdict == Verdict::Ask {
                asked.push(tool_action.clone());
            }
            let target_verdict = match &command {
                Some(command) => match policy.allows_bash(command) {
                    Ok(result) => {
                        asked.extend(result.asks);
                        denied_programs = result.denied;
                        result.verdict
                    }
                    Err(_) => Verdict::Denied,
                },
                None => match &target_action {
                    Some(action) => {
                        let verdict = policy.allows(action).unwrap_or(Verdict::Denied);
                        // Both forms must pass. The resolved action is the one the
                        // filesystem will really touch, and the raw one is what the
                        // model actually asked for; a denial from either is final.
                        let raw_verdict = match &raw_target_action {
                            Some(raw) if raw.target != action.target => {
                                policy.allows(raw).unwrap_or(Verdict::Denied)
                            }
                            _ => Verdict::Allowed,
                        };
                        let verdict = verdict.combine(raw_verdict);
                        if verdict == Verdict::Ask {
                            asked.push(action.clone());
                        }
                        verdict
                    }
                    None => Verdict::Allowed,
                },
            };
            // The two axes are kept apart until here so the message can name the
            // one that refused: a missing `bash` tool and a denied `ls` program
            // both arrive as a command-target denial otherwise. `combine` makes
            // either denial final, so testing `tool_verdict` alone is enough.
            let mut verdict = tool_verdict.combine(target_verdict);
            let path_target = target_action.as_ref().is_some_and(|action| {
                matches!(
                    action.kind,
                    permissions::ActionKind::ReadFile | permissions::ActionKind::WriteFile
                ) && !action.target.starts_with("todo:")
            });
            let cause = if verdict != Verdict::Denied {
                DenialCause::Target
            } else if tool_verdict == Verdict::Denied {
                DenialCause::Tool
            } else if !denied_programs.is_empty() {
                DenialCause::Programs(&denied_programs)
            } else if path_target {
                DenialCause::Path
            } else {
                // A target that is not a path or a program: a URL, a todo.
                DenialCause::Target
            };
            // What the approver is shown, and what a session approval grants.
            // A network grant has no path, so it is shown as the network target
            // it is; `read_file ""` would name no directory at all.
            let display_action = access_grant.as_ref().map(|grant| {
                if grant.network {
                    Action::network("access")
                } else if grant.write {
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
            // Answered "allow for this project" on a directory request. The
            // grant goes to the user's approvals file, not the session row.
            let mut project_grant = false;
            // A user allowance inserts a rule (or, for request_access, a
            // directory grant) that can turn an earlier denial into an allow in
            // this same turn. Refusals remembered before it are stale.
            let mut rules_widened = false;
            let denial = match verdict {
                Verdict::Allowed => None,
                Verdict::Denied => Some(match (&target_action, &raw_target_action) {
                    (Some(action), Some(raw)) if raw.target != action.target => format!(
                        "permission denied: {} {} (resolved to {})",
                        action.kind_label(),
                        raw.target,
                        action.target
                    ),
                    (Some(action), _) => format!(
                        "permission denied: {} {}",
                        action.kind_label(),
                        action.target
                    ),
                    (None, _) => format!("permission denied: tool {}", tool_name),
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
                    observer.warning(&format!("waiting for permission: {}", request.summary()));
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
                        Some(Approval::Once) => {
                            rules_widened = true;
                            None
                        }
                        Some(Approval::Session) => {
                            rules_widened = true;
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
                        Some(Approval::Project) => {
                            rules_widened = true;
                            // Both halves: the live rule lets this turn continue
                            // without re-asking, and the file makes the next
                            // session start already approved.
                            //
                            // A directory request has no `Rule` representation,
                            // but the user's approval file has an `access` array,
                            // so it can be project-scoped too. The grant is
                            // written after the tool validates the directory.
                            if access_request {
                                project_grant = true;
                            } else {
                                let rules: Vec<Rule> =
                                    asked.iter().map(Rule::allow_action).collect();
                                for rule in &rules {
                                    if let Err(error) = permissions::record_allowance(
                                        std::path::Path::new(&session.cwd),
                                        &rule.kind,
                                        &rule.pattern,
                                    ) {
                                        observer.warning(&format!(
                                            "could not save the project approval: {error}"
                                        ));
                                    }
                                }
                                remember_project_approval(&session.cwd, rules.clone());
                                // The cached settings are stale now; the delta cache
                                // carries this turn and the file the next one.
                                forget_project_settings(&session.cwd);
                            }
                            None
                        }
                        None => {
                            let seconds = APPROVAL_TIMEOUT.as_secs();
                            observer.warning(&format!(
                                "permission request not answered within {seconds}s; denying {}",
                                request.summary()
                            ));
                            Some(format!("permission denied: no answer within {seconds}s"))
                        }
                    }
                }
            };
            if rules_widened {
                denied_tools.clear();
            }
            // A denial is a policy decision and normally cannot flip inside a
            // turn: the rules only grow on approval, and the tool axis is never
            // relaxed here. So a second identical call against an unchanged
            // policy is already known to fail, and letting the model ask again
            // costs a full request for nothing. Measured: one delegation burned
            // four requests in three seconds re-issuing a denied `ls`, and the
            // burst tripped the provider's rate limit and killed the run.
            //
            // "Only grow" is why the cache is cleared whenever the user allows
            // something above: approval inserts rules at the front (or a
            // request_access grant adds a binding), so a path refused before
            // that can legitimately become allowed afterwards.
            //
            // The refusal is still *recorded* per call, because every tool call
            // needs a result row. It is also still pushed to history: the
            // assistant message that asked for it is already in history with
            // this `tool_call_id`, and a provider rejects a request whose
            // tool calls have no matching results. So a repeat is answered
            // briefly and told to stop, rather than dropped.
            //
            // Only a refusal the *policy* made is remembered. A refusal the
            // *user* made is deliberately not: `Approval::Deny` answers that
            // prompt only, and an approval timeout may be a UI that is slow or
            // absent, so neither is evidence that asking again would fail. Those
            // repeats are re-asked as before, which is also what makes a
            // timeout recoverable at all.
            //
            // The target is part of the key so the model is told once about each
            // thing it may not touch, not once about the tool.
            let remembered = matches!(verdict, Verdict::Denied);
            let denial_key = denial.map(|reason| {
                let target = match &command {
                    Some(command) => command.clone(),
                    None => target_action
                        .as_ref()
                        .map(|action| action.target.clone())
                        .unwrap_or_default(),
                };
                (tool_name.clone(), target, reason)
            });
            let repeat = remembered
                && denial_key
                    .as_ref()
                    .is_some_and(|key| denied_tools.contains(key));
            // Insert before the `if let` that moves the key out.
            if remembered && !repeat {
                if let Some(key) = denial_key.clone() {
                    denied_tools.insert(key);
                }
            }
            if let Some((_, _, reason)) = denial_key {
                guidance.reset_streak();
                let result_str = if repeat {
                    refused_result(
                        &call.function.name,
                        &format!("already refused this turn: {reason}"),
                    )
                } else {
                    denied_result(&call.function.name, &reason, cause)
                };
                let is_error = true;
                observer.tool_result(&call.function.name, &result_str, is_error);
                store.append_message(
                    &session.id,
                    *next_seq,
                    &NewMessage::tool(&call.id, &call.function.name, &result_str, is_error),
                )?;
                *next_seq += 1;
                if repeat {
                    observer.warning(&format!(
                        "{} was already refused this turn ({}); telling the model not to \
                         ask again",
                        call.function.name, reason
                    ));
                }
                history.push(ChatMessage::tool_result(call.id, result_str));
                if exploring {
                    let message = format!("/init stopped: {reason}");
                    observer.error(&message);
                    failure = Some(message);
                    break 'tool_round;
                }
                continue;
            }

            // An administrative request is answered by a human, so it is handled
            // here rather than in `execute_tool`: the dispatcher is shared with
            // batch and blocking callers that have no approver, and it refuses the
            // name outright. Nothing it returns grants a capability — the result is
            // what a witness can say and nothing more.
            if tool_name == admin::ADMIN_TOOL {
                if let Some(counter) = counter.as_mut() {
                    counter.record();
                }
                let result = Box::pin(admin::answer(
                    session,
                    tools::admin_settings(),
                    &call.id,
                    &args,
                    approval,
                    observer,
                    store,
                    cancel,
                ))
                .await;
                let is_error = result.is_err();
                let result_str = match result {
                    Ok(text) => format!("[tool result: {}]\n{}", call.function.name, text),
                    Err(error) => format!("[tool error: {}]\n{}", call.function.name, error),
                };
                observer.tool_result(&call.function.name, &result_str, is_error);
                store.append_message(
                    &session.id,
                    *next_seq,
                    &NewMessage::tool(&call.id, &call.function.name, &result_str, is_error),
                )?;
                *next_seq += 1;
                history.push(ChatMessage::tool_result(call.id, result_str));
                continue;
            }

            // A delegation is handled here rather than in `execute_tool`, which is
            // synchronous and cannot await the nested run. It is boxed for the
            // same reason `run_turn_with` is: the callee is this function.
            if let Some(counter) = counter.as_mut() {
                counter.record();
            }
            // The second half is the `read_image` payload, if this call produced
            // one. A tool returns a string, so the bytes travel out of band and
            // the runner below appends them as a user part: see `docs/images.md`.
            let (result, image) = if delegated {
                (
                    Box::pin(delegate(
                        client, options, session, api_key, store, observer, &args, tool_names,
                        cancel, approval, exploring,
                    ))
                    .await,
                    None,
                )
            } else if is_mcp {
                // An MCP call is awaited for the same reason a delegation is:
                // `execute_tool` is synchronous and runs on a blocking worker
                // that has no runtime to drive the server's stdio side. This
                // branch is deliberately *after* `delegated`, so a name can
                // never be both.
                //
                // The per-call timeout is the only bound on a hung server:
                // `CancelToken` is checked at tool boundaries, so a `tools/call`
                // that never answers would otherwise ignore Esc entirely.
                (
                    match mcp::hub() {
                        None => Err("mcp: no MCP client is installed in this process".to_string()),
                        Some(hub) => {
                            match tokio::time::timeout(
                                mcp::MCP_CALL_TIMEOUT,
                                hub.call(&tool_name, &args),
                            )
                            .await
                            {
                                Ok(result) => result,
                                Err(_) => Err(format!(
                                    "mcp: {} did not answer within {}s; the server may be hung",
                                    tool_name,
                                    mcp::MCP_CALL_TIMEOUT.as_secs()
                                )),
                            }
                        }
                    },
                    None,
                )
            } else {
                // Run blocking tool work off the async worker so the UI can
                // paint the request while a slow command runs. The note scope is
                // set inside the blocking task because that is the thread
                // `execute_tool` actually runs on.
                let name = tool_name.clone();
                let reads_image = name == "read_image";
                // The tool gets the same resolved path the policy just approved,
                // so the file checked and the file opened cannot differ. Only a
                // path argument is rewritten (see `with_resolved_paths`).
                let args = if init {
                    // Keep the literal destination: create_new refuses even a
                    // dangling symlink instead of following it to a missing target.
                    let mut args = args.clone();
                    args["create_new"] = Value::Bool(true);
                    args
                } else {
                    with_resolved_paths(&tool_name, &args)
                };
                let run = note_run.clone();
                let owner = todo_owner.clone();
                let label = todo_label.clone();
                let swarm = swarm_session.clone();
                match tokio::task::spawn_blocking(move || {
                    let result = tools::with_background_owner(Some(&owner), || {
                        tools::with_decision_owner(Some(&owner), Some(&label), || {
                            tools::with_todo_owner(Some(&owner), Some(&label), || {
                                tools::with_swarm_scope(Some(&swarm), || {
                                    tools::with_note_scope(Some(&run), || {
                                        execute_tool(&name, &args)
                                    })
                                })
                            })
                        })
                    });
                    // Read the bytes on the same worker that just validated the
                    // file, so the path the policy approved and the bytes attached
                    // cannot differ. A read that fails here is not a turn failure:
                    // the tool already reported what it found.
                    let image = if result.is_ok() && reads_image {
                        args.get("path")
                            .and_then(Value::as_str)
                            .and_then(|path| tools::load_image(path).ok())
                    } else {
                        None
                    };
                    (result, image)
                })
                .await
                {
                    Ok(pair) => pair,
                    Err(error) => (Err(format!("tool task failed: {}", error)), None),
                }
            };
            let hint = guidance.hint(&call.function.name, &args, result.as_deref());
            let is_error = result.is_err();
            let mut result_str = match result {
                Ok(text) => format!("[tool result: {}]\n{}", call.function.name, text),
                Err(e) => format!("[tool error: {}]\n{}", call.function.name, e),
            };
            if let Some(hint) = hint {
                result_str.push_str(&format!("\n\n[Harness hint] {hint}"));
            }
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
            if tool_name == REQUEST_ACCESS_TOOL && !is_error {
                // The grant is installed now; a path refused before it is stale.
                denied_tools.clear();
            }

            // The tool has validated the directory and installed the grant in the
            // process-wide sandbox registry. Only a session approval makes it
            // part of the row, and only *this* call's grant: an earlier `y`
            // approval in the same turn stays one-turn.
            if session_grant
                && !is_error
                && let Some(grant) = &access_grant
            {
                if grant.network {
                    if !session
                        .sandbox_grants
                        .iter()
                        .any(|existing| existing.network)
                    {
                        session.sandbox_grants.push(grant.clone());
                    }
                } else {
                    match session
                        .sandbox_grants
                        .iter_mut()
                        .find(|existing| existing.path == grant.path)
                    {
                        Some(existing) => existing.write |= grant.write,
                        None => session.sandbox_grants.push(grant.clone()),
                    }
                }
                if let Err(error) =
                    store.update_sandbox_grants(&session.id, &session.sandbox_grants)
                {
                    observer.warning(&format!(
                        "could not save the session access grant: {error:#}"
                    ));
                }
            }
            // A project grant is not a session row entry: the user's approvals
            // file is the durable half, and `turn_grants` re-adds it at the
            // start of every turn (including a resumed session or a sub-agent
            // sharing this project). The tool already installed it in the
            // process registry for the rest of this turn.
            if project_grant
                && !is_error
                && let Some(grant) = &access_grant
            {
                if let Err(error) =
                    permissions::record_access_grant(std::path::Path::new(&session.cwd), grant)
                {
                    observer.warning(&format!("could not save the project access grant: {error}"));
                }
                forget_project_settings(&session.cwd);
            }

            store.append_message(
                &session.id,
                *next_seq,
                &NewMessage::tool(&call.id, &call.function.name, &result_str, is_error),
            )?;
            *next_seq += 1;

            let init_error =
                (exploring && is_error).then(|| format!("/init stopped: {result_str}"));
            history.push(ChatMessage::tool_result(call.id, result_str));
            if let Some(message) = init_error {
                observer.error(&message);
                failure = Some(message);
                break 'tool_round;
            }
            if init && !exploring && !is_error {
                init_written = true;
                observer.info("Created AGENTS.md from the explorer's findings.");
            }

            // The image a `read_image` call just validated. It travels as a user
            // message rather than a tool part: that is the shape every supported
            // provider accepts, and it keeps `role: "tool"` a string row.
            if let Some(image) = image {
                let caption = format!(
                    "[image from read_image: {} ({})]",
                    image.path,
                    image.label()
                );
                let assets: Vec<store::AssetRef> =
                    match store.put_asset(&image.data, &image.mime, &image.path) {
                        Ok(asset) => vec![asset],
                        Err(error) => {
                            observer.warning(&format!(
                            "could not keep the image, so it will not survive a resume: {error:#}"
                        ));
                            Vec::new()
                        }
                    };
                observer.info(&format!(
                    "attached {} ({}) so the model can look at it",
                    image.path,
                    image.label()
                ));
                history.push(ChatMessage::with_image(
                    Role::USER,
                    caption.clone(),
                    &image.mime,
                    &image.data,
                ));
                store.append_message_with_assets(
                    &session.id,
                    *next_seq,
                    &NewMessage::user(&caption),
                    &assets,
                )?;
                *next_seq += 1;
            }
        }
        if init_written {
            break 'tool_round;
        }
        // Loop again so the model sees the tool results.
    }

    let steps = counter.as_ref().map(|counter| counter.steps()).unwrap_or(0);
    Ok(TurnReport {
        metrics,
        steps,
        cancelled: cancel.is_cancelled(),
        failure,
    })
}

/// Runs one delegation and turns its report into the parent's tool result.
///
/// Every failure — no host installed, an unknown agent, a provider that is not
/// saved, a nested request error — becomes an `Err` here, which `run_turn_inner`
/// records as an ordinary `[tool error: subagent]` row. The parent model can then
/// correct the request; the alternative (ending the parent's turn) would lose the
/// work already done in it.
pub(super) async fn delegate(
    client: &Client,
    options: &SessionOptions,
    session: &mut Session,
    api_key: &str,
    store: &mut Store,
    observer: &mut dyn ChatObserver,
    args: &Value,
    tool_names: &[String],
    cancel: &CancelToken,
    approval: ApprovalFlow<'_>,
    require_findings: bool,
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
    // `/init` grants the explorer only repository inspection tools, even if
    // the installed persona would normally be allowed to write.
    let read_only;
    let tool_names = if require_findings {
        read_only = tool_names
            .iter()
            .filter(|name| name.as_str() != "write_file")
            .cloned()
            .collect::<Vec<_>>();
        &read_only
    } else {
        tool_names
    };
    let report = crate::subagent::run_subagent(
        client, options, store, session, api_key, tool_names, &request, observer, approval, cancel,
    )
    .await
    .map_err(|error| format!("{:#}", error))?;
    if require_findings {
        if let Some(reason) = report.stopped.as_deref() {
            return Err(format!("explorer stopped: {reason}"));
        }
        if report.cancelled || report.answer.trim().is_empty() || report.steps == 0 {
            return Err("explorer did not return repository findings".to_string());
        }
    }
    let text = report.to_tool_text();
    observer.info(&format!(
        "sub-agent {} finished ({} tool call(s), session {}). {}",
        if report.agent.is_empty() {
            "run".to_string()
        } else {
            format!("'{}'", report.agent)
        },
        report.steps,
        report.session_id,
        report.diagnostics.lines().next().unwrap_or_default(),
    ));
    Ok(text)
}
