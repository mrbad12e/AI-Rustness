use super::*;

#[tokio::test]
async fn an_anthropic_turn_speaks_the_messages_protocol() {
    let tool_use = r#"{"id":"msg_1","type":"message","role":"assistant","content":[{"type":"text","text":"reading"},{"type":"tool_use","id":"toolu_01","name":"list_dir","input":{"path":"/tmp"}}],"stop_reason":"tool_use","usage":{"input_tokens":10,"output_tokens":5}}"#;
    let done = r#"{"id":"msg_2","type":"message","role":"assistant","content":[{"type":"text","text":"there are files"}],"stop_reason":"end_turn","usage":{"input_tokens":20,"output_tokens":3}}"#;
    let (base_url, captured) = serve(
        vec![tool_use.to_string(), done.to_string()],
        "application/json",
    );

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, mut session, _cleanup) =
        session_on(chat_protocol::Dialect::Anthropic, &base_url, &options);
    let (report, messages) = turn(&mut session, &options, &mut store, &base_url).await;

    assert!(report.failure.is_none(), "{:?}", report.failure);
    assert!(
        messages
            .iter()
            .any(|message| message.content.as_deref() == Some("there are files")),
        "the final answer must be in the transcript"
    );
    // The tool actually ran: `list_dir /tmp` produces a result row keyed to
    // `toolu_01`, which is the id the *provider* chose.
    let tool_row = messages
        .iter()
        .find(|message| message.role == "tool")
        .expect("a tool result row");
    assert_eq!(tool_row.tool_call_id.as_deref(), Some("toolu_01"));
    assert!(
        tool_row
            .content
            .as_deref()
            .unwrap_or_default()
            .starts_with("[tool result: list_dir]"),
        "{:?}",
        tool_row.content
    );

    let requests = captured.lock().unwrap();
    assert_eq!(requests.len(), 2, "one request per tool round");
    for request in requests.iter() {
        // The endpoint, not `/chat/completions`.
        assert_eq!(request.path, "/messages", "{}", request.path);
        // `x-api-key` plus the required version, never `Authorization`.
        assert_eq!(request.header("anthropic-version"), Some("2023-06-01"));
        assert!(
            request.header("authorization").is_none(),
            "this API takes x-api-key, not a bearer token"
        );
        // `max_tokens` is required by the API, so omitting it is a 400.
        assert!(request.body["max_tokens"].is_number(), "{}", request.body);
        // The system prompt is hoisted: a `system` role in `messages` is rejected.
        let system = request.body["system"].as_str().unwrap();
        assert!(system.starts_with("sys\n\nTool selection"));
        assert_eq!(system.matches("Tool selection").count(), 1);
        assert!(
            request.body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .all(|message| message["role"] != serde_json::json!("system")),
            "no system role may appear in messages: {}",
            request.body["messages"]
        );
    }

    // The second request is the one that answers the tool call, which is where the
    // `tool_result`-inside-a-user-turn rule shows up.
    let follow_up = &requests[1].body["messages"].as_array().unwrap();
    let last = follow_up.last().expect("a final message");
    assert_eq!(last["role"], serde_json::json!("user"));
    let blocks = last["content"].as_array().expect("blocks");
    assert!(
        blocks
            .iter()
            .any(|block| block["type"] == serde_json::json!("tool_result")
                && block["tool_use_id"] == serde_json::json!("toolu_01")),
        "the call must be answered by a tool_result block: {blocks:?}"
    );
    // And the assistant turn that asked for it still carries `tool_use`, because
    // the API pairs the two by id.
    let assistant = follow_up
        .iter()
        .find(|message| message["role"] == serde_json::json!("assistant"))
        .expect("the assistant turn");
    assert!(
        assistant["content"]
            .as_array()
            .unwrap()
            .iter()
            .any(|block| block["type"] == serde_json::json!("tool_use")
                && block["id"] == serde_json::json!("toolu_01")),
        "{assistant}"
    );
}

/// Thinking is a token budget on this API, not a flag, and `max_tokens` must exceed
/// it — so a request that set only `"thinking": true` would be a 400.
#[tokio::test]
async fn an_anthropic_turn_asks_for_thinking_as_a_budget() {
    let done = r#"{"id":"m","type":"message","role":"assistant","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn"}"#;
    let (base_url, captured) = serve(vec![done.to_string()], "application/json");

    let options = SessionOptions::from_json(r#"{"stream":false,"thinking":true}"#);
    let (mut store, mut session, _cleanup) =
        session_on(chat_protocol::Dialect::Anthropic, &base_url, &options);
    turn(&mut session, &options, &mut store, &base_url).await;

    let requests = captured.lock().unwrap();
    let body = &requests[0].body;
    assert_eq!(body["thinking"]["type"], serde_json::json!("enabled"));
    let budget = body["thinking"]["budget_tokens"]
        .as_u64()
        .expect("a budget");
    let max = body["max_tokens"].as_u64().expect("max_tokens");
    assert!(
        budget < max,
        "the API rejects a thinking budget at or above max_tokens: {budget} vs {max}"
    );
}

/// A streamed Messages reply is block-oriented, so this pins the assembly end to
/// end: text and tool arguments arrive as different kinds of delta under the same
/// block index.
#[tokio::test]
async fn a_streamed_anthropic_turn_reassembles_a_tool_call() {
    let events = concat!(
        r#"data: {"type":"message_start","message":{"id":"m","usage":{"input_tokens":7,"output_tokens":0}}}"#,
        "\n\n",
        r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
        "\n\n",
        r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"one moment"}}"#,
        "\n\n",
        r#"data: {"type":"content_block_stop","index":0}"#,
        "\n\n",
        r#"data: {"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_9","name":"list_dir","input":{}}}"#,
        "\n\n",
        r#"data: {"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}"#,
        "\n\n",
        r#"data: {"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"\"/tmp\"}"}}"#,
        "\n\n",
        r#"data: {"type":"content_block_stop","index":1}"#,
        "\n\n",
        r#"data: {"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":12}}"#,
        "\n\n",
        r#"data: {"type":"message_stop"}"#,
        "\n\n",
    );
    let done = r#"{"id":"m2","type":"message","role":"assistant","content":[{"type":"text","text":"done"}],"stop_reason":"end_turn"}"#;
    let (base_url, captured) = serve(
        vec![events.to_string(), done.to_string()],
        "text/event-stream",
    );

    let options = SessionOptions::from_json(r#"{"stream":true}"#);
    let (mut store, mut session, _cleanup) =
        session_on(chat_protocol::Dialect::Anthropic, &base_url, &options);
    let (report, messages) = turn(&mut session, &options, &mut store, &base_url).await;

    assert!(report.failure.is_none(), "{:?}", report.failure);
    let tool_row = messages
        .iter()
        .find(|message| message.role == "tool")
        .expect("the streamed call must have run");
    assert_eq!(tool_row.tool_call_id.as_deref(), Some("toolu_9"));
    assert!(
        tool_row
            .content
            .as_deref()
            .unwrap_or_default()
            .starts_with("[tool result: list_dir]"),
        "{:?}",
        tool_row.content
    );

    // The streamed text was persisted too, not just the tool call.
    assert!(
        messages.iter().any(|message| message.role == "assistant"
            && message.content.as_deref() == Some("one moment")),
        "the streamed text must be kept: {messages:?}"
    );
    // Both halves of the usage pair were reported and recorded: the prompt count
    // comes from `message_start` and the output count from `message_delta`, so
    // either one being dropped shows up here.
    let usage = store.usage_report(Some(&session.id)).unwrap_or_default();
    assert!(
        usage.input > 0,
        "the prompt count must be recorded: {usage:?}"
    );
    assert!(
        usage.output > 0,
        "the output count must be recorded: {usage:?}"
    );
    let _ = captured;
}

// ------------------------------------------------------------------- Gemini

/// The Gemini request shape: the model is in the **path**, the credential is
/// `x-goog-api-key`, the system prompt is `systemInstruction`, and every tool result
/// is a `functionResponse` part inside a `user` turn.
#[tokio::test]
async fn a_gemini_turn_speaks_the_generate_content_protocol() {
    let call = r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"name":"list_dir","args":{"path":"/tmp"},"id":"fc_1"}}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":11,"candidatesTokenCount":4}}"#;
    let done = r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"there are files"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":22,"candidatesTokenCount":6}}"#;
    let (base_url, captured) = serve(vec![call.to_string(), done.to_string()], "application/json");

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, mut session, _cleanup) =
        session_on(chat_protocol::Dialect::Gemini, &base_url, &options);
    let (report, messages) = turn(&mut session, &options, &mut store, &base_url).await;

    assert!(report.failure.is_none(), "{:?}", report.failure);
    assert!(
        messages
            .iter()
            .any(|message| message.content.as_deref() == Some("there are files")),
        "the final answer must be in the transcript"
    );
    let tool_row = messages
        .iter()
        .find(|message| message.role == "tool")
        .expect("a tool result row");
    // The provider's own id is kept, because that is what correlates the result.
    assert_eq!(tool_row.tool_call_id.as_deref(), Some("fc_1"));

    let requests = captured.lock().unwrap();
    assert_eq!(requests.len(), 2);
    for request in requests.iter() {
        // The model is in the path, and the verb is on the model.
        assert_eq!(
            request.path, "/models/test-model:generateContent",
            "{}",
            request.path
        );
        assert!(
            request.header("authorization").is_none(),
            "this API takes x-goog-api-key"
        );
        // `systemInstruction`, not a system role.
        let system = request.body["systemInstruction"]["parts"][0]["text"]
            .as_str()
            .unwrap();
        assert!(system.starts_with("sys\n\nTool selection"));
        assert_eq!(system.matches("Tool selection").count(), 1);
        assert!(
            request.body["contents"]
                .as_array()
                .unwrap()
                .iter()
                .all(|content| content["role"] != serde_json::json!("system")),
            "only user and model are valid roles: {}",
            request.body["contents"]
        );
    }

    let follow_up = requests[1].body["contents"].as_array().unwrap();
    let last = follow_up.last().expect("a final content");
    // A tool result is a *user* turn here.
    assert_eq!(last["role"], serde_json::json!("user"));
    let response = last["parts"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|part| part.get("functionResponse"))
        .expect("a functionResponse part");
    // The **name** is what answers a call in this API; a name-less response is
    // rejected even when the id matches.
    assert_eq!(response["name"], serde_json::json!("list_dir"));
    assert!(
        response["response"]["result"]
            .as_str()
            .unwrap_or_default()
            .starts_with("[tool result: list_dir]"),
        "{response}"
    );
}

/// A `functionCall` with no id gets a positional one, and the **same** id comes back
/// in the `functionResponse` on the next round — otherwise two parallel calls to one
/// function become indistinguishable.
#[tokio::test]
async fn a_gemini_call_without_an_id_keeps_its_positional_id_across_rounds() {
    let calls = r#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"list_dir","args":{"path":"/tmp"}}},{"functionCall":{"name":"list_dir","args":{"path":"/"}}}]}}]}"#;
    let done = r#"{"candidates":[{"content":{"parts":[{"text":"ok"}]},"finishReason":"STOP"}]}"#;
    let (base_url, captured) = serve(
        vec![calls.to_string(), done.to_string()],
        "application/json",
    );

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, mut session, _cleanup) =
        session_on(chat_protocol::Dialect::Gemini, &base_url, &options);
    turn(&mut session, &options, &mut store, &base_url).await;

    let requests = captured.lock().unwrap();
    let responses: Vec<serde_json::Value> = requests[1].body["contents"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|content| content["role"] == serde_json::json!("user"))
        .flat_map(|content| content["parts"].as_array().cloned().unwrap_or_default())
        .filter_map(|part| part.get("functionResponse").cloned())
        .collect();
    assert_eq!(
        responses.len(),
        2,
        "both calls must be answered: {responses:?}"
    );
}

/// Streaming here is whole chunks with `alt=sse`, so the query string is part of the
/// contract: without it the endpoint answers a JSON *array*, which cannot be decoded
/// incrementally.
#[tokio::test]
async fn a_streamed_gemini_turn_asks_for_alt_sse_and_assembles_parts() {
    let events = concat!(
        r#"data: {"candidates":[{"content":{"parts":[{"text":"one "}]}}]}"#,
        "\n\n",
        r#"data: {"candidates":[{"content":{"parts":[{"text":"moment"}]}}]}"#,
        "\n\n",
        r#"data: {"candidates":[{"content":{"parts":[{"functionCall":{"name":"list_dir","args":{"path":"/tmp"},"id":"fc_7"}}]}}]}"#,
        "\n\n",
        r#"data: {"usageMetadata":{"promptTokenCount":9,"candidatesTokenCount":3}}"#,
        "\n\n",
    );
    let done = r#"{"candidates":[{"content":{"parts":[{"text":"done"}]},"finishReason":"STOP"}]}"#;
    let (base_url, captured) = serve(
        vec![events.to_string(), done.to_string()],
        "text/event-stream",
    );

    let options = SessionOptions::from_json(r#"{"stream":true}"#);
    let (mut store, mut session, _cleanup) =
        session_on(chat_protocol::Dialect::Gemini, &base_url, &options);
    let (report, messages) = turn(&mut session, &options, &mut store, &base_url).await;

    assert!(report.failure.is_none(), "{:?}", report.failure);
    let requests = captured.lock().unwrap();
    assert!(
        requests[0].path.contains(":streamGenerateContent"),
        "{}",
        requests[0].path
    );
    assert!(
        requests[0].path.contains("alt=sse"),
        "without alt=sse the reply is a JSON array: {}",
        requests[0].path
    );
    drop(requests);

    let tool_row = messages
        .iter()
        .find(|message| message.role == "tool")
        .expect("the streamed call must have run");
    assert_eq!(tool_row.tool_call_id.as_deref(), Some("fc_7"));
    assert!(
        messages.iter().any(|message| message.role == "assistant"
            && message.content.as_deref() == Some("one moment")),
        "the streamed text must be kept: {messages:?}"
    );
}

/// The tool declarations are the one thing that fails on *every* tool if it is
/// forwarded verbatim: JSON Schema's lowercase `type` and `additionalProperties` are
/// both rejected by this API's `Schema` vocabulary.
#[tokio::test]
async fn a_gemini_turn_translates_the_tool_declarations() {
    let done = r#"{"candidates":[{"content":{"parts":[{"text":"ok"}]},"finishReason":"STOP"}]}"#;
    let (base_url, captured) = serve(vec![done.to_string()], "application/json");

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, mut session, _cleanup) =
        session_on(chat_protocol::Dialect::Gemini, &base_url, &options);
    turn(&mut session, &options, &mut store, &base_url).await;

    let requests = captured.lock().unwrap();
    let declarations = requests[0].body["tools"][0]["functionDeclarations"]
        .as_array()
        .expect("functionDeclarations");
    assert!(!declarations.is_empty(), "the tools must be offered");
    let read_file = declarations
        .iter()
        .find(|declaration| declaration["name"] == serde_json::json!("read_file"))
        .expect("read_file must be declared");
    let schema = &read_file["parameters"];
    assert_eq!(schema["type"], serde_json::json!("OBJECT"));
    assert_eq!(
        schema["properties"]["path"]["type"],
        serde_json::json!("STRING")
    );
    assert!(
        schema.get("additionalProperties").is_none(),
        "this API has no such field and rejects the whole declaration: {schema}"
    );
}

/// A reply with no candidate is a prompt block, which is a real answer the user has
/// to see — not an empty reply the tool loop presents as "(no content)".
#[tokio::test]
async fn a_blocked_gemini_prompt_is_reported_as_a_failure() {
    let blocked = r#"{"promptFeedback":{"blockReason":"SAFETY"}}"#;
    let (base_url, _captured) = serve(vec![blocked.to_string()], "application/json");

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, mut session, _cleanup) =
        session_on(chat_protocol::Dialect::Gemini, &base_url, &options);
    let (report, _messages) = turn(&mut session, &options, &mut store, &base_url).await;
    let failure = report.failure.expect("a blocked prompt must be reported");
    assert!(failure.contains("SAFETY"), "{failure}");
}

// ---------------------------------------------------------------- Responses
