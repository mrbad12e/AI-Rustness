use super::*;

#[test]
fn stream_lines_accumulate_content_reasoning_and_tool_calls() {
    let mut observer = Recorded::default();
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut calls: Vec<ToolCall> = Vec::new();
    let mut streamed = false;
    let mut saw_reasoning = false;
    let mut usage = None;

    let lines = [
        ": keep-alive comment",
        r#"data: {"choices":[{"delta":{"reasoning_content":"plan"}}]}"#,
        r#"data: {"choices":[{"delta":{"content":"Hel"}}]}"#,
        r#"data: {"choices":[{"delta":{"content":"lo"}}]}"#,
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","type":"function","function":{"name":"read_file","arguments":"{\"pa"}}]}}]}"#,
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"th\":\"x\"}"}}]}}]}"#,
        "data: [DONE]",
    ];
    for line in lines {
        apply_stream_line(
            line,
            true,
            &mut content,
            &mut reasoning,
            &mut calls,
            &mut streamed,
            &mut saw_reasoning,
            &mut usage,
            &mut observer,
        )
        .unwrap();
    }

    assert_eq!(content, "Hello");
    assert_eq!(observer.content, "Hello");
    assert_eq!(reasoning, "plan");
    assert_eq!(observer.reasoning, "plan");
    assert!(streamed);
    assert!(saw_reasoning);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].id, "c1");
    assert_eq!(calls[0].function.name, "read_file");
    assert_eq!(calls[0].function.arguments, r#"{"path":"x"}"#);
    // No `usage` object in these chunks, so nothing is reported. An absent count
    // must stay absent rather than becoming a zero.
    assert_eq!(usage, None);
}


#[test]
fn stream_errors_are_reported() {
    let mut observer = Recorded::default();
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut calls = Vec::new();
    let mut streamed = false;
    let mut saw_reasoning = false;
    let mut usage = None;

    let error = apply_stream_line(
        r#"data: {"error":{"message":"bad key"}}"#,
        false,
        &mut content,
        &mut reasoning,
        &mut calls,
        &mut streamed,
        &mut saw_reasoning,
        &mut usage,
        &mut observer,
    )
    .unwrap_err();

    assert!(error.contains("bad key"));
}


#[test]
fn stream_usage_arrives_in_its_own_choice_less_chunk() {
    // The shape providers actually send: deltas first, then a final chunk whose
    // `choices` array is empty and whose `usage` carries the counts.
    let mut observer = Recorded::default();
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut calls = Vec::new();
    let mut streamed = false;
    let mut saw_reasoning = false;
    let mut usage = None;

    for line in [
        r#"data: {"choices":[{"delta":{"content":"hi"}}]}"#,
        r#"data: {"choices":[],"usage":{"prompt_tokens":11,"completion_tokens":4,"total_tokens":15}}"#,
        "data: [DONE]",
    ] {
        apply_stream_line(
            line,
            false,
            &mut content,
            &mut reasoning,
            &mut calls,
            &mut streamed,
            &mut saw_reasoning,
            &mut usage,
            &mut observer,
        )
        .unwrap();
    }

    let usage = usage.expect("usage is reported");
    assert_eq!(usage.input, 11);
    assert_eq!(usage.output, 4);
    // Derived from the parts, not read from `total_tokens`: a provider whose total
    // disagrees with its own components must not make `/cost` self-contradictory.
    assert_eq!(usage.total(), 15);
}


#[test]
fn a_zero_usage_object_is_not_recorded() {
    // Gateways that do not meter (or omit the fields) send zeroes. Recording them
    // would count the request while contributing nothing to the total, which reads
    // as a bug in the accounting rather than as missing data.
    let mut observer = Recorded::default();
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut calls = Vec::new();
    let mut streamed = false;
    let mut saw_reasoning = false;
    let mut usage = None;

    apply_stream_line(
        r#"data: {"choices":[],"usage":{"prompt_tokens":0,"completion_tokens":0}}"#,
        false,
        &mut content,
        &mut reasoning,
        &mut calls,
        &mut streamed,
        &mut saw_reasoning,
        &mut usage,
        &mut observer,
    )
    .unwrap();

    assert_eq!(usage, None);
}