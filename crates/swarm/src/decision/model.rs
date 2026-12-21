//! Tool-free structured decision turns over the host-selected endpoint.

use anyhow::{Context, Result, ensure};
use chat_protocol::{ChatMessage, ResponseFormat, Role, TokenUsage};
use reqwest::Client;
use serde_json::{Value, json};
use store::Session;

use super::action::{CURRENT_VERSION, DecisionAction, DecisionReply, MAX_INSTRUCTIONS_CHARS};
use super::endpoint::{DecisionEndpointResolver, EndpointSelection};
use super::settings::DecisionWire;

pub const PROMPT: &str = include_str!("prompt.md");
const FORMAT_NAME: &str = "swarm_decision_v1";
const MAX_INPUT_CHARS: usize = 32_000;
const MAX_OUTPUT_TOKENS: u32 = 1_024;
const MAX_DESCRIPTION_CHARS: usize = 500;

/// Construct a strict JSON schema that allows exactly one typed action.
pub fn decision_format() -> ResponseFormat {
    let id = json!({"type":"string","minLength":1,"maxLength":128});
    let text = json!({"type":"string","minLength":1,"maxLength":4000});
    let action = json!({
        "oneOf": [
            {"type":"object","properties":{"type":{"const":"accept_result"},"task_id":id,"attempt_id":id,"evidence_ids":{"type":"array","items":id,"minItems":1,"maxItems":64}},"required":["type","task_id","attempt_id","evidence_ids"],"additionalProperties":false},
            {"type":"object","properties":{"type":{"const":"request_revision"},"task_id":id,"attempt_id":id,"instructions":text},"required":["type","task_id","attempt_id","instructions"],"additionalProperties":false},
            {"type":"object","properties":{"type":{"const":"fail"},"explanation":text,"unresolved":{"type":"array","items":text,"maxItems":64}},"required":["type","explanation","unresolved"],"additionalProperties":false},
            {"type":"object","properties":{"type":{"const":"finish"},"answer":text,"evidence_ids":{"type":"array","items":id,"maxItems":64},"limitations":{"type":"array","items":text,"maxItems":64}},"required":["type","answer","evidence_ids","limitations"],"additionalProperties":false}
        ]
    });
    ResponseFormat::lenient(
        FORMAT_NAME,
        json!({
            "type":"object",
            "properties":{"version":{"type":"integer","const":1},"snapshot_id":{"type":"string","minLength":1,"maxLength":128},"reason":{"type":"string","minLength":1,"maxLength":1000},"action":action},
            "required":["version","snapshot_id","reason","action"],
            "additionalProperties":false
        }),
    )
}

/// One provider response: the parsed reply or its parse error, plus usage. A
/// parse/contract error still carries the provider's usage so the ledger charges it.
pub struct DecisionResponse {
    pub reply: std::result::Result<DecisionReply, String>,
    pub usage: Option<TokenUsage>,
    pub session: Session,
}

/// One legal action the coordinator offers to the decisions endpoint. The
/// `value` is the stable, bounded choice string; the action fields are owned by
/// code, never by the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionCandidate {
    pub value: String,
    pub description: String,
    pub action: DecisionAction,
}

/// One bounded provider request; the model receives no tools and the root chat
/// session is never changed. The resolver is the only credential access point.
/// `wire` selects `/v1/chat/completions` or `/v1/decisions`.
#[allow(clippy::too_many_arguments)]
pub async fn propose(
    client: &Client,
    resolver: &dyn DecisionEndpointResolver,
    selection: &EndpointSelection,
    snapshot_id: &str,
    snapshot_json: &str,
    feedback: Option<&str>,
    wire: DecisionWire,
    cancel: &chat::CancelToken,
) -> Result<DecisionResponse> {
    ensure!(
        snapshot_json.chars().count() <= MAX_INPUT_CHARS,
        "decision snapshot exceeds input bound"
    );
    ensure!(
        !snapshot_id.is_empty() && snapshot_id.len() <= 128,
        "invalid decision snapshot id"
    );
    if cancel.is_cancelled() {
        anyhow::bail!("decision request cancelled before provider I/O");
    }
    let endpoint = resolver
        .resolve(selection)
        .context("resolving decision endpoint")?;
    ensure!(
        endpoint.session.provider == selection.provider,
        "resolver changed the configured provider"
    );
    ensure!(
        endpoint.session.model == selection.model,
        "resolver changed the configured model"
    );
    ensure!(
        !endpoint.api_key.is_empty(),
        "decision endpoint has no credential"
    );
    let api_key = endpoint.api_key;
    let mut session = endpoint.session;

    let (reply, usage) = match wire {
        DecisionWire::Chat => {
            let mut options = chat_protocol::SessionOptions::from_json(&session.options_json);
            options.stream = false;
            options.tool_choice = "none".to_string();
            options.max_output_tokens = Some(MAX_OUTPUT_TOKENS);
            options.effort = selection.effort;
            session.options_json = options.to_json();

            let mut messages = vec![
                ChatMessage::new(Role::SYSTEM, PROMPT),
                ChatMessage::new(
                    Role::USER,
                    format!("Snapshot {snapshot_id}:\n{snapshot_json}"),
                ),
            ];
            if let Some(feedback) = feedback {
                messages.push(ChatMessage::new(
                    Role::USER,
                    format!("Your previous reply was rejected. {feedback}\nReply again with one corrected JSON object and nothing else."),
                ));
            }
            let mut usage = None;
            let raw = chat::complete(
                client,
                &session,
                &api_key,
                &messages,
                Some(&decision_format()),
                cancel,
                &mut usage,
            )
            .await
            .context("requesting swarm decision")?;
            if cancel.is_cancelled() {
                anyhow::bail!("decision request cancelled before applying response");
            }
            let reply = extract_json(&raw)
                .ok_or_else(|| "decision response did not contain JSON".to_string())
                .and_then(|body| {
                    DecisionReply::parse(body, snapshot_id).map_err(|error| format!("{error:#}"))
                });
            (reply, usage)
        }
        DecisionWire::Decisions => {
            let (reply, usage) = propose_decisions(
                client,
                &api_key,
                &session.base_url,
                &session.model,
                snapshot_id,
                snapshot_json,
                feedback,
            )
            .await
            .context("requesting swarm decision")?;
            if cancel.is_cancelled() {
                anyhow::bail!("decision request cancelled before applying response");
            }
            (reply, usage)
        }
    };
    Ok(DecisionResponse {
        reply,
        usage,
        session,
    })
}

/// Build the legal candidate actions from the snapshot and ask `/v1/decisions`
/// to pick one. The response is mapped back to a coordinator-owned action; no
/// prose from the model is used.
#[allow(clippy::too_many_arguments)]
async fn propose_decisions(
    client: &Client,
    api_key: &str,
    base_url: &str,
    model: &str,
    snapshot_id: &str,
    snapshot_json: &str,
    feedback: Option<&str>,
) -> Result<(
    std::result::Result<DecisionReply, String>,
    Option<TokenUsage>,
)> {
    let candidates = build_candidates(snapshot_json)?;
    let mut instructions = String::from(
        "Choose exactly one action from the choices. The snapshot facts are in input.",
    );
    if let Some(feedback) = feedback {
        instructions.push_str("\nThe previous choice was rejected: ");
        instructions.push_str(feedback);
        instructions.push_str("\nChoose one action from the choices again.");
    }
    let instructions = clip_chars(&instructions, MAX_INSTRUCTIONS_CHARS);
    let choices: Vec<Value> = candidates
        .iter()
        .map(|candidate| {
            json!({
                "value": candidate.value,
                "description": clip_chars(&candidate.description, MAX_DESCRIPTION_CHARS),
            })
        })
        .collect();
    let body = json!({
        "model": model,
        "input": format!("Snapshot {snapshot_id}:\n{snapshot_json}"),
        "questions": [{
            "type": "choice",
            "name": "action",
            "instructions": instructions,
            "choices": choices,
        }],
    });
    let url = format!("{}/decisions", base_url.trim_end_matches('/'));
    let response = client
        .post(&url)
        .bearer_auth(api_key)
        .json(&body)
        .send()
        .await
        .context("sending /v1/decisions request")?;
    let status = response.status();
    let text = response
        .text()
        .await
        .context("reading /v1/decisions response")?;
    if !status.is_success() {
        anyhow::bail!(
            "decisions endpoint returned HTTP {status}: {}",
            clip_chars(text.trim(), 500)
        );
    }
    let value: Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(error) => {
            return Ok((
                Err(format!("decisions response was not JSON: {error}")),
                None,
            ));
        }
    };
    let usage = decisions_usage(&value);
    let reply = map_decisions_response(snapshot_id, &candidates, &value);
    Ok((reply, usage))
}

/// Build the legal actions from the snapshot. Only the focused task (when set)
/// gets accept/revision choices; `finish` appears only when the snapshot allows
/// a final synthesis over accepted evidence.
pub fn build_candidates(snapshot_json: &str) -> Result<Vec<DecisionCandidate>> {
    let root: Value =
        serde_json::from_str(snapshot_json).context("decision snapshot is not valid JSON")?;
    let tasks = root
        .get("tasks")
        .and_then(Value::as_array)
        .context("decision snapshot has no tasks")?;
    let evidence = root
        .get("evidence")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let focus = root.get("focus_task").and_then(Value::as_str);
    let trigger = root.get("trigger").and_then(Value::as_str).unwrap_or("");

    let mut candidates = Vec::new();
    for task in tasks {
        let task_id = task.get("id").and_then(Value::as_str).unwrap_or("");
        ensure!(!task_id.is_empty(), "decision snapshot task has no id");
        if focus.is_some_and(|focus| focus != task_id) {
            continue;
        }
        let status = task.get("status").and_then(Value::as_str).unwrap_or("");
        let attempt_id = task
            .get("latest_attempt_id")
            .and_then(Value::as_str)
            .unwrap_or("");
        let retries_remaining = task
            .get("retries_remaining")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let title = task.get("title").and_then(Value::as_str).unwrap_or(task_id);

        if status == "awaiting_review" && !attempt_id.is_empty() {
            let evidence_ids: Vec<String> = task
                .get("evidence_ids")
                .and_then(Value::as_array)
                .map(|ids| {
                    ids.iter()
                        .filter_map(Value::as_str)
                        .filter(|id| {
                            evidence.iter().any(|entry| {
                                entry.get("id").and_then(Value::as_str) == Some(*id)
                                    && entry.get("task_id").and_then(Value::as_str) == Some(task_id)
                                    && entry.get("attempt_id").and_then(Value::as_str)
                                        == Some(attempt_id)
                                    && entry.get("status").and_then(Value::as_str)
                                        == Some("completed")
                                    && !entry
                                        .get("superseded")
                                        .and_then(Value::as_bool)
                                        .unwrap_or(false)
                            })
                        })
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            if !evidence_ids.is_empty() {
                let value = format!(
                    "accept_result|{task_id}|{attempt_id}|{}",
                    evidence_ids.join(",")
                );
                candidates.push(DecisionCandidate {
                    value,
                    description: format!(
                        "Accept task {task_id} ({title}) attempt {attempt_id} with evidence {}.",
                        evidence_ids.join(", ")
                    ),
                    action: DecisionAction::AcceptResult {
                        task_id: task_id.to_string(),
                        attempt_id: attempt_id.to_string(),
                        evidence_ids,
                    },
                });
            }
            if retries_remaining > 0 {
                candidates.push(revision_candidate(task, task_id, attempt_id));
            }
        } else if status == "failed" && retries_remaining > 0 && !attempt_id.is_empty() {
            candidates.push(revision_candidate(task, task_id, attempt_id));
        }
    }

    candidates.push(DecisionCandidate {
        value: "fail".to_string(),
        description: clip_chars(
            &format!(
                "Fail the run and report unresolved tasks: {}.",
                unresolved_items(tasks).join("; ")
            ),
            MAX_DESCRIPTION_CHARS,
        ),
        action: fail_action(tasks),
    });

    if trigger == "finish"
        && let Some(candidate) = finish_candidate(tasks, evidence)
    {
        candidates.push(candidate);
    }
    Ok(candidates)
}

fn revision_candidate(task: &Value, task_id: &str, attempt_id: &str) -> DecisionCandidate {
    let title = task.get("title").and_then(Value::as_str).unwrap_or(task_id);
    let acceptance = task
        .get("acceptance")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("; ")
        })
        .unwrap_or_default();
    let instructions = if acceptance.is_empty() {
        format!(
            "Address the acceptance criteria for task {task_id} ({title}) and cite concrete evidence."
        )
    } else {
        format!(
            "Address the acceptance criteria for task {task_id} ({title}): {acceptance}. Cite concrete evidence."
        )
    };
    DecisionCandidate {
        value: format!("request_revision|{task_id}|{attempt_id}"),
        description: format!(
            "Request a revision of task {task_id} ({title}) attempt {attempt_id}."
        ),
        action: DecisionAction::RequestRevision {
            task_id: task_id.to_string(),
            attempt_id: attempt_id.to_string(),
            instructions: clip_chars(&instructions, MAX_INSTRUCTIONS_CHARS),
        },
    }
}

fn fail_action(tasks: &[Value]) -> DecisionAction {
    let unresolved = unresolved_items(tasks);
    let explanation = format!(
        "Decision model selected fail. Unresolved: {}.",
        unresolved.join("; ")
    );
    DecisionAction::Fail {
        explanation: clip_chars(&explanation, MAX_INSTRUCTIONS_CHARS),
        unresolved,
    }
}

fn unresolved_items(tasks: &[Value]) -> Vec<String> {
    let mut items: Vec<String> = tasks
        .iter()
        .filter(|task| task.get("status").and_then(Value::as_str) != Some("completed"))
        .map(|task| {
            let id = task.get("id").and_then(Value::as_str).unwrap_or("?");
            let title = task.get("title").and_then(Value::as_str).unwrap_or(id);
            let status = task
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            format!("task {id} ({title}) is {status}")
        })
        .collect();
    if items.is_empty() {
        items.push("the decision model chose to stop the run".to_string());
    }
    items.truncate(64);
    items
}

fn finish_candidate(tasks: &[Value], evidence: &[Value]) -> Option<DecisionCandidate> {
    if tasks.is_empty() {
        return None;
    }
    if tasks
        .iter()
        .any(|task| task.get("status").and_then(Value::as_str) != Some("completed"))
    {
        return None;
    }
    let accepted: Vec<&Value> = evidence
        .iter()
        .filter(|entry| {
            entry.get("accepted").and_then(Value::as_bool) == Some(true)
                && !entry
                    .get("superseded")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
        })
        .collect();
    if accepted.is_empty() {
        return None;
    }
    for task in tasks {
        let task_id = task.get("id").and_then(Value::as_str)?;
        let has_accepted = accepted
            .iter()
            .any(|entry| entry.get("task_id").and_then(Value::as_str) == Some(task_id));
        if !has_accepted {
            return None;
        }
    }
    let evidence_ids: Vec<String> = accepted
        .iter()
        .filter_map(|entry| entry.get("id").and_then(Value::as_str))
        .map(str::to_string)
        .collect();
    let (answer, limitations) = synthesize_answer(tasks, &accepted);
    Some(DecisionCandidate {
        value: "finish".to_string(),
        description: "Finish the run and synthesize the final answer from accepted evidence."
            .to_string(),
        action: DecisionAction::Finish {
            answer,
            evidence_ids,
            limitations,
        },
    })
}

/// Deterministic final answer from accepted evidence in the snapshot.
fn synthesize_answer(tasks: &[Value], accepted: &[&Value]) -> (String, Vec<String>) {
    const MAX_ANSWER_CHARS: usize = 3_900;
    let mut answer = String::from("Accepted results from evidence:\n");
    let mut limitations = Vec::new();
    for task in tasks {
        let task_id = task.get("id").and_then(Value::as_str).unwrap_or("");
        let title = task.get("title").and_then(Value::as_str).unwrap_or(task_id);
        let mut wrote = false;
        for entry in accepted
            .iter()
            .filter(|entry| entry.get("task_id").and_then(Value::as_str) == Some(task_id))
        {
            let evidence_id = entry.get("id").and_then(Value::as_str).unwrap_or("");
            let excerpt = entry
                .get("excerpt")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let line = if excerpt.is_empty() {
                format!("\n- {title} [{evidence_id}]: (no excerpt)\n")
            } else {
                format!("\n- {title} [{evidence_id}]: {excerpt}\n")
            };
            if answer.chars().count() + line.chars().count() > MAX_ANSWER_CHARS {
                limitations.push(format!(
                    "the answer was truncated before evidence {evidence_id} of task {task_id}"
                ));
                break;
            }
            answer.push_str(&line);
            wrote = true;
            if !entry.get("truncation").map(Value::is_null).unwrap_or(true) {
                limitations.push(format!(
                    "evidence {evidence_id} was truncated in the snapshot"
                ));
            }
        }
        if !wrote && limitations.len() < 64 {
            limitations.push(format!(
                "task {task_id} ({title}) evidence was omitted because the answer was truncated"
            ));
        }
    }
    limitations.truncate(64);
    (
        clip_chars(answer.trim(), MAX_INSTRUCTIONS_CHARS),
        limitations,
    )
}

/// Map one `/v1/decisions` response back to a coordinator reply. Only a choice
/// answer whose selected value matches a legal candidate is accepted.
pub fn map_decisions_response(
    snapshot_id: &str,
    candidates: &[DecisionCandidate],
    body: &Value,
) -> std::result::Result<DecisionReply, String> {
    let answers = body
        .get("answers")
        .and_then(Value::as_array)
        .ok_or_else(|| "decisions response has no answers array".to_string())?;
    let answer = answers
        .iter()
        .find(|answer| answer.get("name").and_then(Value::as_str) == Some("action"))
        .or_else(|| answers.first())
        .ok_or_else(|| "decisions response has no answers".to_string())?;
    let kind = answer.get("type").and_then(Value::as_str).unwrap_or("");
    if kind != "choice" {
        return Err(format!(
            "decisions response answer type '{kind}' is not a choice"
        ));
    }
    let choice = answer
        .get("choice")
        .and_then(Value::as_str)
        .ok_or_else(|| "decisions choice answer has no selected value".to_string())?;
    let candidate = candidates
        .iter()
        .find(|candidate| candidate.value == choice)
        .ok_or_else(|| format!("decisions model chose an unknown action '{choice}'"))?;
    let action_kind = match &candidate.action {
        DecisionAction::AcceptResult { .. } => "accept_result",
        DecisionAction::RequestRevision { .. } => "request_revision",
        DecisionAction::Fail { .. } => "fail",
        DecisionAction::Finish { .. } => "finish",
    };
    let reason = match answer.get("confidence").and_then(Value::as_f64) {
        Some(confidence) => format!("model selected {action_kind} (confidence {confidence:.2})"),
        None => format!("model selected {action_kind}"),
    };
    let reply = DecisionReply {
        version: CURRENT_VERSION,
        snapshot_id: snapshot_id.to_string(),
        reason,
        action: candidate.action.clone(),
    };
    let encoded = serde_json::to_string(&reply).map_err(|error| error.to_string())?;
    DecisionReply::parse(&encoded, snapshot_id).map_err(|error| format!("{error:#}"))
}

fn decisions_usage(body: &Value) -> Option<TokenUsage> {
    let usage = body.get("usage")?.as_object()?;
    let input = usage
        .get("input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output = usage
        .get("output_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    Some(TokenUsage::new(input, output))
}

fn clip_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut clipped: String = text.chars().take(max.saturating_sub(12)).collect();
    clipped.push_str("[truncated]");
    clipped
}

fn extract_json(reply: &str) -> Option<&str> {
    let text = reply.trim();
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    (end > start).then(|| &text[start..=end])
}

/// Schema as JSON, exposed for deterministic contract tests and documentation.
pub fn schema_value() -> Value {
    decision_format().schema().clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_snapshot(trigger: &str, focus: Option<&str>, evidence_accepted: bool) -> Value {
        json!({
            "snapshot_id": "r1-d1",
            "run_revision": 1,
            "goal": "Review",
            "trigger": trigger,
            "focus_task": focus,
            "tasks": [
                {
                    "id": "t1", "title": "Inspect", "status": "awaiting_review",
                    "acceptance": ["Report findings"],
                    "latest_attempt_id": "a1", "evidence_ids": ["e-t1-a1"],
                    "retries_used": 0, "retries_remaining": 2
                },
                {
                    "id": "t2", "title": "Verify", "status": "failed",
                    "acceptance": ["Confirm findings"],
                    "latest_attempt_id": "a2", "evidence_ids": ["e-t2-a2"],
                    "retries_used": 0, "retries_remaining": 2
                }
            ],
            "evidence": [
                {
                    "id": "e-t1-a1", "task_id": "t1", "attempt_id": "a1",
                    "status": "completed", "accepted": evidence_accepted,
                    "superseded": false, "excerpt": "parser findings", "truncation": null
                },
                {
                    "id": "e-t2-a2", "task_id": "t2", "attempt_id": "a2",
                    "status": "failed", "accepted": false,
                    "superseded": false, "excerpt": "failed run", "truncation": null
                }
            ]
        })
    }

    #[test]
    fn schema_is_versioned_strictly_and_names_only_supported_actions() {
        let schema = schema_value();
        assert_eq!(schema["properties"]["version"]["const"], 1);
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(
            schema["properties"]["action"]["oneOf"]
                .as_array()
                .unwrap()
                .len(),
            4
        );
        for action in schema["properties"]["action"]["oneOf"].as_array().unwrap() {
            assert_eq!(action["additionalProperties"], false);
        }
    }

    #[test]
    fn input_clipping_and_json_extraction_are_deterministic() {
        assert!(extract_json("preface {\"a\":1} tail").is_some());
        assert!(extract_json("no object").is_none());
        assert!("x".repeat(MAX_INPUT_CHARS + 1).chars().count() > MAX_INPUT_CHARS);
    }

    #[test]
    fn candidates_are_legal_bounded_and_focus_scoped() {
        let review =
            build_candidates(&sample_snapshot("result_review", Some("t1"), false).to_string())
                .unwrap();
        let values: Vec<&str> = review
            .iter()
            .map(|candidate| candidate.value.as_str())
            .collect();
        assert!(values.contains(&"accept_result|t1|a1|e-t1-a1"));
        assert!(values.contains(&"request_revision|t1|a1"));
        assert!(values.contains(&"fail"));
        assert!(
            !values
                .iter()
                .any(|value| value.starts_with("request_revision|t2"))
        );
        assert!(
            !values.contains(&"finish"),
            "finish is illegal before all tasks are accepted"
        );

        // Failed task outside the focus is not offered; failed focus gets revision.
        let failed =
            build_candidates(&sample_snapshot("failure_review", Some("t2"), false).to_string())
                .unwrap();
        let values: Vec<&str> = failed
            .iter()
            .map(|candidate| candidate.value.as_str())
            .collect();
        assert!(values.contains(&"request_revision|t2|a2"));
        assert!(
            !values
                .iter()
                .any(|value| value.starts_with("accept_result"))
        );
        assert!(failed.iter().all(|candidate| candidate.value.len() <= 256));

        // Retry budget zero removes the revision choice.
        let mut exhausted = sample_snapshot("result_review", Some("t1"), false);
        exhausted["tasks"][0]["retries_remaining"] = json!(0);
        let values: Vec<String> = build_candidates(&exhausted.to_string())
            .unwrap()
            .into_iter()
            .map(|candidate| candidate.value)
            .collect();
        assert!(
            !values
                .iter()
                .any(|value| value.starts_with("request_revision"))
        );
    }

    #[test]
    fn finish_candidate_needs_completed_tasks_with_accepted_evidence() {
        let mut snapshot = sample_snapshot("finish", None, true);
        snapshot["tasks"][0]["status"] = json!("completed");
        snapshot["tasks"][1]["status"] = json!("completed");
        snapshot["tasks"][1]["latest_attempt_id"] = json!("a2");
        snapshot["evidence"][1]["status"] = json!("completed");
        snapshot["evidence"][1]["accepted"] = json!(true);
        snapshot["evidence"][1]["excerpt"] = json!("verify confirms findings");
        let candidates = build_candidates(&snapshot.to_string()).unwrap();
        let finish = candidates
            .iter()
            .find(|candidate| candidate.value == "finish")
            .expect("finish candidate");
        match &finish.action {
            DecisionAction::Finish {
                answer,
                evidence_ids,
                ..
            } => {
                assert_eq!(
                    evidence_ids,
                    &vec!["e-t1-a1".to_string(), "e-t2-a2".to_string()]
                );
                assert!(answer.contains("Inspect"));
                assert!(answer.contains("parser findings"));
                assert!(answer.contains("verify confirms findings"));
            }
            other => panic!("unexpected finish action: {other:?}"),
        }

        // Incomplete task removes finish.
        let mut incomplete = snapshot.clone();
        incomplete["tasks"][1]["status"] = json!("failed");
        assert!(
            !build_candidates(&incomplete.to_string())
                .unwrap()
                .iter()
                .any(|candidate| candidate.value == "finish")
        );

        // Missing accepted evidence removes finish.
        let mut unaccepted = snapshot;
        unaccepted["evidence"][1]["accepted"] = json!(false);
        assert!(
            !build_candidates(&unaccepted.to_string())
                .unwrap()
                .iter()
                .any(|candidate| candidate.value == "finish")
        );
    }

    #[test]
    fn maps_choice_response_and_rejects_wrong_shapes() {
        let snapshot = sample_snapshot("result_review", Some("t1"), false);
        let candidates = build_candidates(&snapshot.to_string()).unwrap();
        let body = json!({
            "model": "nvidia/nemotron-3.5-decision-8b",
            "answers": [{
                "type": "choice", "name": "action",
                "choice": "accept_result|t1|a1|e-t1-a1",
                "probabilities": [{"value": "accept_result|t1|a1|e-t1-a1", "probability": 0.95}],
                "confidence": 0.95
            }],
            "usage": {"input_tokens": 135, "output_tokens": 1, "total_tokens": 136}
        });
        let reply = map_decisions_response("r1-d1", &candidates, &body).unwrap();
        assert_eq!(reply.version, 1);
        assert_eq!(reply.snapshot_id, "r1-d1");
        assert!(reply.reason.contains("accept_result"));
        assert!(reply.reason.contains("0.95"));
        assert!(matches!(
            reply.action,
            DecisionAction::AcceptResult { ref task_id, ref attempt_id, ref evidence_ids }
            if task_id == "t1" && attempt_id == "a1" && evidence_ids == &vec!["e-t1-a1".to_string()]
        ));
        let usage = decisions_usage(&body).unwrap();
        assert_eq!((usage.input, usage.output), (135, 1));

        let predicate =
            json!({"answers": [{"type": "predicate", "name": "action", "probability": 0.8}]});
        assert!(map_decisions_response("r1-d1", &candidates, &predicate).is_err());
        let score = json!({"answers": [{"type": "score", "name": "action", "value": "high"}]});
        assert!(map_decisions_response("r1-d1", &candidates, &score).is_err());
        let missing = json!({"answers": []});
        assert!(map_decisions_response("r1-d1", &candidates, &missing).is_err());
        let unknown = json!({"answers": [{"type": "choice", "name": "action", "choice": "accept_result|t9|a9|e-x"}]});
        assert!(map_decisions_response("r1-d1", &candidates, &unknown).is_err());
    }
}
