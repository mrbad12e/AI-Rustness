use super::*;

#[tokio::test]
async fn a_one_shot_completion_speaks_the_sessions_dialect() {
    let anthropic_reply = r#"{"id":"m","type":"message","role":"assistant","content":[{"type":"text","text":"You are a reviewer."}],"stop_reason":"end_turn","usage":{"input_tokens":5,"output_tokens":4}}"#;
    let (base_url, captured) = serve(vec![anthropic_reply.to_string()], "application/json");

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, session, _cleanup) =
        session_on(chat_protocol::Dialect::Anthropic, &base_url, &options);
    let _ = &mut store;

    let mut usage = None;
    let text = crate::complete(
        &reqwest::Client::new(),
        &session,
        "",
        &[ChatMessage::new(Role::USER, "write a prompt")],
        None,
        &CancelToken::default(),
        &mut usage,
    )
    .await
    .expect("the reply parses in this dialect");
    assert_eq!(text, "You are a reviewer.");
    // The counts come from `input_tokens`/`output_tokens`, not the OpenAI names.
    let usage = usage.expect("usage is reported");
    assert_eq!(usage.input, 5);
    assert_eq!(usage.output, 4);

    let requests = captured.lock().unwrap();
    assert_eq!(requests[0].path, "/messages");
    assert_eq!(requests[0].header("anthropic-version"), Some("2023-06-01"));
    // Streamed even though the session's stored option says otherwise: a relay may
    // refuse a non-streamed body, and a one-shot has no user to retry it.
    assert_eq!(requests[0].body["stream"], true, "{}", requests[0].body);
    // No tools are offered: this is the one-shot path, and a `tools` array here
    // would invite a reply the caller cannot answer.
    assert!(
        requests[0].body.get("tools").is_none(),
        "{}",
        requests[0].body
    );
}

/// A one-shot must ask for a stream and put the deltas back together. It used to ask
/// for one body, which a growing number of relays refuse outright — one answers
/// `400 {"type":"upstream_error"}` with no field to correct — and a background
/// summarization has nobody to ask for a retry.
#[tokio::test]
async fn a_one_shot_streams_and_reassembles_the_reply() {
    let events = concat!(
        r#"data: {"choices":[{"delta":{"content":"one "}}]}"#,
        "\n\n",
        r#"data: {"choices":[{"delta":{"content":"line"}}]}"#,
        "\n\n",
        r#"data: {"choices":[],"usage":{"prompt_tokens":7,"completion_tokens":2}}"#,
        "\n\n",
    );
    let (base_url, captured) = serve(vec![events.to_string()], "text/event-stream");

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, session, _cleanup) =
        session_on(chat_protocol::Dialect::OpenAi, &base_url, &options);
    let _ = &mut store;

    let mut usage = None;
    let text = crate::complete(
        &reqwest::Client::new(),
        &session,
        "",
        &[ChatMessage::new(Role::USER, "summarize")],
        None,
        &CancelToken::default(),
        &mut usage,
    )
    .await
    .expect("the streamed reply parses");
    assert_eq!(text, "one line");
    assert_eq!(usage.map(|usage| usage.output), Some(2));

    let requests = captured.lock().unwrap();
    assert_eq!(requests[0].path, "/chat/completions");
    assert_eq!(requests[0].body["stream"], true, "{}", requests[0].body);
    assert!(
        requests[0].body.get("tools").is_none(),
        "{}",
        requests[0].body
    );
}

/// Compaction (`/compact`, `/dream`, `/memorize`) posts to OpenAI's Responses API,
/// which neither other provider has. Posting there anyway would produce a 404 that
/// reads as "the provider is down" rather than "that endpoint does not exist", so the
/// path falls back to the dialect's own tool-less chat shape.
#[tokio::test]
async fn compaction_uses_the_dialects_own_endpoint_when_there_is_no_responses_api() {
    let gemini_reply = r#"{"candidates":[{"content":{"parts":[{"text":"the summary"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":40,"candidatesTokenCount":6}}"#;
    let (base_url, captured) = serve(vec![gemini_reply.to_string()], "application/json");

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, session, _cleanup) =
        session_on(chat_protocol::Dialect::Gemini, &base_url, &options);
    let _ = &mut store;

    let mut usage = None;
    let text = crate::complete_responses(
        &reqwest::Client::new(),
        &session,
        "",
        "summarize this conversation",
        &mut usage,
    )
    .await
    .expect("the fallback reply parses");
    assert_eq!(text, "the summary");
    assert_eq!(usage.map(|usage| usage.input), Some(40));

    let requests = captured.lock().unwrap();
    // The dialect's streamed endpoint, *not* `/responses`. Streaming is not
    // cosmetic: a relay may refuse a non-streamed body, and this path has no user.
    assert!(
        requests[0].path.contains(":streamGenerateContent"),
        "{}",
        requests[0].path
    );
    assert!(
        requests[0].path.contains("alt=sse"),
        "a streamed Gemini reply is only streamed with alt=sse: {}",
        requests[0].path
    );
    assert!(
        !requests[0].path.contains("/responses"),
        "this provider has no Responses API: {}",
        requests[0].path
    );
    // The prompt travels as one user content, which is what a tool-less one-shot is.
    assert_eq!(
        requests[0].body["contents"][0]["parts"][0]["text"],
        serde_json::json!("summarize this conversation")
    );
}

// ------------------------------------------------------- structured output

/// A schema-carrying Gemini one-shot must declare `responseMimeType` **and**
/// `responseSchema`, and the schema must already be in this API's vocabulary:
/// capitalised type names, no `additionalProperties`. A lowercase `object` here is
/// the same 400 the tool declarations hit.
#[tokio::test]
async fn a_gemini_one_shot_declares_the_response_schema() {
    let gemini_reply = r#"{"candidates":[{"content":{"parts":[{"text":"{\"verdicts\":[]}"}]},"finishReason":"STOP"}]}"#;
    let (base_url, captured) = serve(vec![gemini_reply.to_string()], "application/json");

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, session, _cleanup) =
        session_on(chat_protocol::Dialect::Gemini, &base_url, &options);
    let _ = &mut store;

    let format = chat_protocol::ResponseFormat::lenient(
        "verdicts",
        serde_json::json!({
            "type": "object",
            "properties": {"verdicts": {"type": "array", "items": {"type": "string"}}},
            "required": ["verdicts"]
        }),
    );
    let mut usage = None;
    let text = crate::complete(
        &reqwest::Client::new(),
        &session,
        "",
        &[ChatMessage::new(Role::USER, "curate")],
        Some(&format),
        &CancelToken::default(),
        &mut usage,
    )
    .await
    .expect("the reply parses");
    assert_eq!(text, r#"{"verdicts":[]}"#);

    let requests = captured.lock().unwrap();
    let config = &requests[0].body["generationConfig"];
    assert_eq!(config["responseMimeType"], "application/json");
    assert_eq!(config["responseSchema"]["type"], "OBJECT");
    assert_eq!(
        config["responseSchema"]["properties"]["verdicts"]["type"],
        "ARRAY"
    );
    assert!(
        config["responseSchema"]
            .get("additionalProperties")
            .is_none(),
        "this vocabulary has no such field: {config}"
    );
}

/// An endpoint that does not know `response_format` is retried **once** without it
/// instead of failing the pass.
///
/// This is the case that makes the feature safe to adopt: an OpenAI-compatible
/// gateway, an older model, or a proxy may reject the field while everything else
/// works. `/dream` parses a fenced JSON answer already, so the degraded request
/// produces a usable answer; failing instead would make the feature depend on the
/// endpoint.
#[tokio::test]
async fn a_rejected_schema_is_retried_once_without_it() {
    let refusal = r#"{"error":{"message":"response_format: Extra inputs are not permitted","type":"invalid_request_error"}}"#;
    let ok = r#"{"output_text":"{\"verdicts\":[{\"note\":\"1\",\"action\":\"discard\",\"reason\":\"noise\"}]}"}"#;
    // A real refusal is a `400`, not a `200` with an error body — the status is what
    // says the request was rejected rather than answered.
    let (base_url, captured) = serve_statuses(
        vec![
            ("400 Bad Request", refusal.to_string()),
            ("200 OK", ok.to_string()),
        ],
        "application/json",
    );

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, session, _cleanup) =
        session_on(chat_protocol::Dialect::OpenAi, &base_url, &options);
    let _ = &mut store;

    let format = chat_protocol::ResponseFormat::lenient(
        "verdicts",
        serde_json::json!({"type": "object", "properties": {}}),
    );
    let mut usage = None;
    let text = crate::complete_responses_as(
        &reqwest::Client::new(),
        &session,
        "",
        "curate",
        Some(&format),
        &mut usage,
    )
    .await
    .expect("the second attempt is the answer");
    assert!(text.contains("discard"), "{text}");

    let requests = captured.lock().unwrap();
    // Two requests: the schema was sent, refused, and then dropped.
    assert_eq!(requests[0].path, "/responses");
    assert_eq!(requests[0].body["stream"], true, "{}", requests[0].body);
    assert!(
        requests[0].body.get("text").is_some(),
        "{}",
        requests[0].body
    );
    assert_eq!(requests[1].path, "/responses");
    assert!(
        requests[1].body.get("text").is_none(),
        "the retry must not send the field that was refused: {}",
        requests[1].body
    );
}

/// A `400` that has nothing to do with the schema must **not** be retried: the
/// second request would fail identically and the user would wait twice as long for
/// the same error.
#[tokio::test]
async fn a_bad_request_unrelated_to_the_schema_is_not_retried() {
    let refusal = r#"{"error":{"message":"model not found","type":"invalid_request_error"}}"#;
    let (base_url, captured) = serve_statuses(
        vec![("400 Bad Request", refusal.to_string())],
        "application/json",
    );

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, session, _cleanup) =
        session_on(chat_protocol::Dialect::OpenAi, &base_url, &options);
    let _ = &mut store;

    let format = chat_protocol::ResponseFormat::lenient(
        "verdicts",
        serde_json::json!({"type": "object", "properties": {}}),
    );
    let mut usage = None;
    let error = crate::complete_responses_as(
        &reqwest::Client::new(),
        &session,
        "",
        "curate",
        Some(&format),
        &mut usage,
    )
    .await
    .expect_err("a wrong model name is not recoverable by dropping the schema");
    assert!(error.to_string().contains("model not found"), "{error}");

    assert_eq!(
        captured.lock().unwrap().len(),
        1,
        "an unrelated 400 must cost exactly one request"
    );
}
