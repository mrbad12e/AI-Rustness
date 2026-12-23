use super::*;

#[tokio::test]
async fn a_responses_turn_speaks_the_responses_protocol() {
    let call = r#"{"id":"resp_1","output":[{"type":"function_call","id":"fc_item","call_id":"call_a","name":"list_dir","arguments":"{\"path\":\"/tmp\"}"}],"usage":{"input_tokens":12,"output_tokens":6}}"#;
    let done = r#"{"id":"resp_2","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"there are files"}]}],"usage":{"input_tokens":30,"output_tokens":4}}"#;
    let (base_url, captured) = serve(vec![call.to_string(), done.to_string()], "application/json");

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, mut session, _cleanup) =
        session_on(chat_protocol::Dialect::Responses, &base_url, &options);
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
    // The provider's `call_id` is what the result must be keyed by.
    assert_eq!(tool_row.tool_call_id.as_deref(), Some("call_a"));

    let requests = captured.lock().unwrap();
    assert_eq!(requests.len(), 2);
    for request in requests.iter() {
        assert_eq!(request.path, "/responses", "{}", request.path);
        // The system prompt is `instructions`, never a message in `input`.
        let instructions = request.body["instructions"].as_str().unwrap();
        assert!(instructions.starts_with("sys\n\nTool selection"));
        // Tools are flat, not wrapped in a `function` object.
        let tool = &request.body["tools"][0];
        assert_eq!(tool["type"], "function");
        assert!(tool["name"].is_string(), "{tool}");
        assert!(tool.get("function").is_none(), "{tool}");
    }

    // The tool result travels as a `function_call_output` item, keyed by call_id.
    let follow_up = requests[1].body["input"].as_array().unwrap();
    let output = follow_up
        .iter()
        .find(|item| item["type"] == "function_call_output")
        .expect("a function_call_output item");
    assert_eq!(output["call_id"], "call_a");
    assert!(
        output["output"]
            .as_str()
            .unwrap_or_default()
            .starts_with("[tool result: list_dir]"),
        "{output}"
    );
}

/// A streamed reply is a run of named events, and a tool call is announced,
/// streamed as argument fragments, then closed by an item that is authoritative.
#[tokio::test]
async fn a_streamed_responses_turn_reassembles_text_and_a_tool_call() {
    let events = concat!(
        r#"data: {"type":"response.created"}"#,
        "\n\n",
        r#"data: {"type":"response.output_text.delta","item_id":"m","delta":"one "}"#,
        "\n\n",
        r#"data: {"type":"response.output_text.delta","item_id":"m","delta":"moment"}"#,
        "\n\n",
        r#"data: {"type":"response.output_item.added","item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"list_dir","arguments":""}}"#,
        "\n\n",
        r#"data: {"type":"response.function_call_arguments.delta","item_id":"fc_1","delta":"{\"path\":"}"#,
        "\n\n",
        r#"data: {"type":"response.function_call_arguments.delta","item_id":"fc_1","delta":"\"/tmp\"}"}"#,
        "\n\n",
        r#"data: {"type":"response.output_item.done","item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"list_dir","arguments":"{\"path\":\"/tmp\"}"}}"#,
        "\n\n",
        r#"data: {"type":"response.completed","response":{"usage":{"input_tokens":9,"output_tokens":5}}}"#,
        "\n\n",
    );
    let done = r#"{"output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"done"}]}]}"#;
    let (base_url, _captured) = serve(
        vec![events.to_string(), done.to_string()],
        "text/event-stream",
    );

    let options = SessionOptions::from_json(r#"{"stream":true}"#);
    let (mut store, mut session, _cleanup) =
        session_on(chat_protocol::Dialect::Responses, &base_url, &options);
    let (report, messages) = turn(&mut session, &options, &mut store, &base_url).await;

    assert!(report.failure.is_none(), "{:?}", report.failure);
    let tool_row = messages
        .iter()
        .find(|message| message.role == "tool")
        .expect("the streamed call must have run");
    assert_eq!(tool_row.tool_call_id.as_deref(), Some("call_1"));
    assert!(
        messages.iter().any(|message| message.role == "assistant"
            && message.content.as_deref() == Some("one moment")),
        "the streamed text must be kept: {messages:?}"
    );
}

