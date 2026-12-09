//! Unit tests for the SSE decoder.
//!
//! Each test owns a `StreamReader`, so what is pinned is what a stream produces:
//! the text, the tool calls it reassembles, and the usage the provider reported.

use super::*;

/// A reader forwarding deltas to `observer`, with `thinking` as the session asked.
fn reader<'a>(thinking: bool, observer: &'a mut dyn ChatObserver) -> StreamReader<'a> {
    StreamReader {
        buffer: Vec::new(),
        assembled: Assembled::default(),
        thinking,
        observer,
    }
}

#[test]
fn stream_lines_accumulate_content_reasoning_and_tool_calls() {
    let mut observer = Recorded::default();
    let mut reader = reader(true, &mut observer);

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
        reader.apply_line(line.as_bytes()).unwrap();
    }

    assert_eq!(reader.assembled.content, "Hello");
    assert_eq!(reader.assembled.reasoning, "plan");
    assert!(reader.assembled.assistant);
    assert!(reader.assembled.saw_reasoning);
    // No `usage` object in these chunks, so nothing is reported. An absent count
    // must stay absent rather than becoming a zero.
    assert_eq!(reader.assembled.usage, None);

    let (_, streamed) = reader.finish();
    // The observer saw the same text as it streamed, which is what makes a
    // half-finished reply still worth showing rather than discarding.
    assert_eq!(observer.content, "Hello");
    assert_eq!(observer.reasoning, "plan");
    assert!(streamed.assistant && streamed.reasoning);
    assert_eq!(streamed.usage, None);
}

#[test]
fn a_streamed_tool_call_is_reassembled_from_its_fragments() {
    let mut observer = Recorded::default();
    let mut reader = reader(false, &mut observer);

    for line in [
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","type":"function","function":{"name":"read_file","arguments":"{\"pa"}}]}}]}"#,
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"th\":\"x\"}"}}]}}]}"#,
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":1,"id":"c2","function":{"name":"grep","arguments":"{}"}}]}}]}"#,
    ] {
        reader.apply_line(line.as_bytes()).unwrap();
    }

    assert_eq!(reader.assembled.tool_calls.len(), 2);
    assert_eq!(reader.assembled.tool_calls[0].id, "c1");
    assert_eq!(reader.assembled.tool_calls[0].function.name, "read_file");
    assert_eq!(
        reader.assembled.tool_calls[0].function.arguments,
        r#"{"path":"x"}"#
    );
    // The second call arrived without a `type`, so it keeps the type this harness
    // speaks rather than being rejected for a field the provider never sent.
    assert_eq!(reader.assembled.tool_calls[1].type_field, "function");
}

#[test]
fn stream_errors_are_reported() {
    let mut observer = Recorded::default();
    let mut reader = reader(false, &mut observer);

    let error = reader
        .apply_line(r#"data: {"error":{"message":"bad key"}}"#.as_bytes())
        .unwrap_err();

    assert!(error.contains("bad key"));
}

#[test]
fn stream_usage_arrives_in_its_own_choice_less_chunk() {
    // The shape providers actually send: deltas first, then a final chunk whose
    // `choices` array is empty and whose `usage` carries the counts.
    let mut observer = Recorded::default();
    let mut reader = reader(false, &mut observer);

    for line in [
        r#"data: {"choices":[{"delta":{"content":"hi"}}]}"#,
        r#"data: {"choices":[],"usage":{"prompt_tokens":11,"completion_tokens":4,"total_tokens":15}}"#,
        "data: [DONE]",
    ] {
        reader.apply_line(line.as_bytes()).unwrap();
    }

    let usage = reader.assembled.usage.expect("usage is reported");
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
    let mut reader = reader(false, &mut observer);

    reader
        .apply_line(
            r#"data: {"choices":[],"usage":{"prompt_tokens":0,"completion_tokens":0}}"#.as_bytes(),
        )
        .unwrap();

    assert_eq!(reader.assembled.usage, None);
}

#[test]
fn finishing_fills_in_what_the_provider_omitted_and_closes_the_blocks() {
    let mut observer = Recorded::default();
    let mut reader = reader(true, &mut observer);
    reader
        .apply_line(
            r#"data: {"choices":[{"delta":{"content":"done","tool_calls":[{"index":0,"id":"","function":{"name":"grep","arguments":"{}"}}]}}]}"#
                .as_bytes(),
        )
        .unwrap();

    let (message, streamed) = reader.finish();

    assert_eq!(streamed.assistant, true);
    assert_eq!(streamed.reasoning, false);
    // A call with no id still produced work, so it gets a positional one rather
    // than being dropped: an unanswered tool call is the half-written state the
    // store's repair exists for.
    assert_eq!(message.tool_calls[0].id, "call_0");
    assert_eq!(message.tool_calls[0].type_field, "function");
    assert_eq!(message.content.as_deref(), Some("done"));
    // Only the block that actually streamed is closed.
    assert_eq!(observer.ended, vec!["assistant"]);
}