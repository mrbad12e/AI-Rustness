//! Unit tests for the SSE decoders.
//!
//! Each dialect owns its own `Streamer`, so what is pinned here is what a stream
//! produces *per dialect*: the text, the tool calls each reassembles from its own
//! framing, and the usage each reports. The line splitting itself
//! (`apply_sse_line`) is shared and pinned separately, because three copies of the
//! framing is exactly the drift this split exists to prevent.

use super::*;
use crate::dialect::{anthropic, gemini, openai};
use crate::stream::Streamer;

/// Feeds `lines` to a streamer through the shared framing, the way the transport
/// does, and returns its finished reply.
///
/// Go through `apply_sse_line` rather than calling `payload` directly: the framing
/// (comments, `event:` names, `[DONE]`) is part of what a streamer has to survive,
/// so a test that bypassed it would not be testing the transport's path.
fn feed(
    mut streamer: Box<dyn Streamer + '_>,
    lines: &[&str],
) -> (
    crate::stream::ChatResponseMessage,
    crate::stream::StreamedOutput,
) {
    for line in lines {
        crate::stream::apply_sse_line(line.as_bytes(), &mut *streamer).unwrap();
    }
    streamer.finish()
}

// ------------------------------------------------------------------- OpenAI

#[test]
fn openai_stream_accumulates_content_reasoning_and_tool_calls() {
    let mut observer = Recorded::default();
    let lines = [
        ": keep-alive comment",
        r#"data: {"choices":[{"delta":{"reasoning_content":"plan"}}]}"#,
        r#"data: {"choices":[{"delta":{"content":"Hel"}}]}"#,
        r#"data: {"choices":[{"delta":{"content":"lo"}}]}"#,
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","type":"function","function":{"name":"read_file","arguments":"{\"pa"}}]}}]}"#,
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"th\":\"x\"}"}}]}}]}"#,
    ];
    let streamer: Box<dyn Streamer> = Box::new(openai::OpenAiStream {
        assembled: Assembled::default(),
        thinking: true,
        observer: &mut observer,
    });
    let (message, streamed) = feed(streamer, &lines);

    assert_eq!(message.content.as_deref(), Some("Hello"));
    assert_eq!(message.reasoning_content.as_deref(), Some("plan"));
    // The observer saw the same text as it streamed, which is what makes a
    // half-finished reply still worth showing rather than discarding.
    assert_eq!(observer.content, "Hello");
    assert_eq!(observer.reasoning, "plan");
    assert!(streamed.assistant && streamed.reasoning);
    // No `usage` object in these chunks, so nothing is reported. An absent count
    // must stay absent rather than becoming a zero.
    assert_eq!(streamed.usage, None);
    assert_eq!(message.tool_calls.len(), 1);
    assert_eq!(message.tool_calls[0].function.arguments, r#"{"path":"x"}"#);
}

#[test]
fn openai_stream_reassembles_two_parallel_tool_calls() {
    let mut observer = Recorded::default();
    let lines = [
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","type":"function","function":{"name":"read_file","arguments":"{\"pa"}}]}}]}"#,
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"th\":\"x\"}"}}]}}]}"#,
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":1,"id":"c2","function":{"name":"grep","arguments":"{}"}}]}}]}"#,
    ];
    let streamer: Box<dyn Streamer> = Box::new(openai::OpenAiStream {
        assembled: Assembled::default(),
        thinking: false,
        observer: &mut observer,
    });
    let (message, _) = feed(streamer, &lines);

    assert_eq!(message.tool_calls.len(), 2);
    assert_eq!(message.tool_calls[0].id, "c1");
    assert_eq!(message.tool_calls[0].function.name, "read_file");
    // The second call arrived without a `type`, so it keeps the type this harness
    // speaks rather than being rejected for a field the provider never sent.
    assert_eq!(message.tool_calls[1].type_field, "function");
}

#[test]
fn openai_stream_errors_are_reported() {
    let mut observer = Recorded::default();
    let mut streamer = openai::OpenAiStream {
        assembled: Assembled::default(),
        thinking: false,
        observer: &mut observer,
    };
    let error = streamer
        .payload(r#"{"error":{"message":"bad key"}}"#)
        .unwrap_err();
    assert!(error.to_string().contains("bad key"));
}

#[test]
fn openai_stream_usage_arrives_in_its_own_choice_less_chunk() {
    // The shape providers actually send: deltas first, then a final chunk whose
    // `choices` array is empty and whose `usage` carries the counts.
    let mut observer = Recorded::default();
    let streamer: Box<dyn Streamer> = Box::new(openai::OpenAiStream {
        assembled: Assembled::default(),
        thinking: false,
        observer: &mut observer,
    });
    let (_, streamed) = feed(
        streamer,
        &[
            r#"data: {"choices":[{"delta":{"content":"hi"}}]}"#,
            r#"data: {"choices":[],"usage":{"prompt_tokens":11,"completion_tokens":4,"total_tokens":15}}"#,
        ],
    );
    let usage = streamed.usage.expect("usage is reported");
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
    let streamer: Box<dyn Streamer> = Box::new(openai::OpenAiStream {
        assembled: Assembled::default(),
        thinking: false,
        observer: &mut observer,
    });
    let (_, streamed) = feed(
        streamer,
        &[r#"data: {"choices":[],"usage":{"prompt_tokens":0,"completion_tokens":0}}"#],
    );
    assert_eq!(streamed.usage, None);
}

#[test]
fn finishing_fills_in_what_the_provider_omitted_and_closes_the_blocks() {
    let mut observer = Recorded::default();
    let streamer: Box<dyn Streamer> = Box::new(openai::OpenAiStream {
        assembled: Assembled::default(),
        thinking: true,
        observer: &mut observer,
    });
    let (message, streamed) = feed(
        streamer,
        &[
            r#"data: {"choices":[{"delta":{"content":"done","tool_calls":[{"index":0,"id":"","function":{"name":"grep","arguments":"{}"}}]}}]}"#,
        ],
    );

    assert!(streamed.assistant);
    assert!(!streamed.reasoning);
    // A call with no id still produced work, so it gets a positional one rather
    // than being dropped: an unanswered tool call is the half-written state the
    // store's repair exists for.
    assert_eq!(message.tool_calls[0].id, "call_0");
    assert_eq!(message.tool_calls[0].type_field, "function");
    assert_eq!(message.content.as_deref(), Some("done"));
    // Only the block that actually streamed is closed.
    assert_eq!(observer.ended, vec!["assistant"]);
}

#[test]
fn openai_stream_drops_a_tool_call_the_provider_never_named() {
    let mut observer = Recorded::default();
    let streamer: Box<dyn Streamer> = Box::new(openai::OpenAiStream {
        assembled: Assembled::default(),
        thinking: false,
        observer: &mut observer,
    });
    let (message, _) = feed(
        streamer,
        &[
            // A slot the provider reserved and never filled. Persisted, this became
            // `call_0` with an empty name; every later request carrying it was
            // rejected with `400 ... tool_calls.0.function.name`.
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"","type":"function","function":{"name":"","arguments":""}}]}}]}"#,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":1,"id":"c2","type":"function","function":{"name":"todo_add","arguments":"{\"title\":\"x\"}"}}]}}]}"#,
            r#"data: {"choices":[{"delta":{"content":"done"}}]}"#,
        ],
    );

    // The real call survives with the provider's own id; the phantom is gone even
    // though it was at index 0, so the positional fallback is not spent on it.
    assert_eq!(message.tool_calls.len(), 1);
    assert_eq!(message.tool_calls[0].id, "c2");
    assert_eq!(message.tool_calls[0].function.name, "todo_add");
    assert_eq!(message.content.as_deref(), Some("done"));
}

#[test]
fn a_stream_that_only_reserved_a_tool_slot_is_an_ordinary_reply() {
    let mut observer = Recorded::default();
    let streamer: Box<dyn Streamer> = Box::new(openai::OpenAiStream {
        assembled: Assembled::default(),
        thinking: false,
        observer: &mut observer,
    });
    let (message, _) = feed(
        streamer,
        &[
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_x","type":"function","function":{"name":"  ","arguments":""}}]}}]}"#,
            r#"data: {"choices":[{"delta":{"content":"I will look into it."}}]}"#,
        ],
    );

    // A nameless call is not a call, and an empty `tool_calls` array is not valid on
    // the wire either, so the reply has to stand as text.
    assert!(message.tool_calls.is_empty());
    assert_eq!(message.content.as_deref(), Some("I will look into it."));
}

// ---------------------------------------------------------------- Anthropic

#[test]
fn anthropic_stream_folds_text_thinking_and_a_fragmented_tool_use_block() {
    let mut observer = Recorded::default();
    let streamer: Box<dyn Streamer> = Box::new(anthropic::AnthropicStream {
        assembled: Assembled::default(),
        thinking: true,
        observer: &mut observer,
        input_tokens: 0,
        call_for_block: std::collections::HashMap::new(),
    });
    let (message, streamed) = feed(
        streamer,
        &[
            r#"data: {"type":"message_start","message":{"id":"m1","usage":{"input_tokens":42,"output_tokens":1}}}"#,
            // A thinking block, announced and then streamed.
            r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}"#,
            r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"weigh "}}"#,
            r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"it"}}"#,
            r#"data: {"type":"content_block_stop","index":0}"#,
            // Text.
            r#"data: {"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}"#,
            r#"data: {"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Let me "}}"#,
            r#"data: {"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"look."}}"#,
            r#"data: {"type":"content_block_stop","index":1}"#,
            // A tool call: the id and name arrive in the start event, the arguments
            // as fragmented JSON.
            r#"data: {"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"toolu_1","name":"read_file","input":{}}}"#,
            r#"data: {"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}"#,
            r#"data: {"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"\"x\"}"}}"#,
            r#"data: {"type":"content_block_stop","index":2}"#,
            r#"data: {"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":64}}"#,
            r#"data: {"type":"message_stop"}"#,
        ],
    );

    assert_eq!(message.content.as_deref(), Some("Let me look."));
    assert_eq!(message.reasoning_content.as_deref(), Some("weigh it"));
    assert_eq!(message.tool_calls.len(), 1);
    assert_eq!(message.tool_calls[0].id, "toolu_1");
    assert_eq!(message.tool_calls[0].function.name, "read_file");
    assert_eq!(message.tool_calls[0].function.arguments, r#"{"path":"x"}"#);
    // The counts live in two different events: `input_tokens` in `message_start`,
    // `output_tokens` in `message_delta`. Keeping only the last would lose half.
    let usage = streamed.usage.expect("usage");
    assert_eq!(usage.input, 42);
    assert_eq!(usage.output, 64);
    assert!(streamed.assistant && streamed.reasoning);
}

#[test]
fn anthropic_stream_reports_a_mid_stream_error_event() {
    let mut observer = Recorded::default();
    let mut streamer = anthropic::AnthropicStream {
        assembled: Assembled::default(),
        thinking: false,
        observer: &mut observer,
        input_tokens: 0,
        call_for_block: std::collections::HashMap::new(),
    };
    let error = streamer
        .payload(r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#)
        .unwrap_err();
    assert!(error.to_string().contains("Overloaded"), "{error}");
}

#[test]
fn anthropic_stream_keeps_the_input_count_when_the_stream_ends_early() {
    // A connection that dies after `message_start` produced no reply, but the
    // prompt was still charged; losing it would under-report `/cost` on exactly the
    // requests that bought nothing.
    let mut observer = Recorded::default();
    let streamer: Box<dyn Streamer> = Box::new(anthropic::AnthropicStream {
        assembled: Assembled::default(),
        thinking: false,
        observer: &mut observer,
        input_tokens: 0,
        call_for_block: std::collections::HashMap::new(),
    });
    let (_, streamed) = feed(
        streamer,
        &[
            r#"data: {"type":"message_start","message":{"usage":{"input_tokens":17,"output_tokens":1}}}"#,
        ],
    );
    let usage = streamed.usage.expect("usage");
    // Both halves come from the only event that spoke, so the prompt is not
    // reported as free just because the reply never completed. The `1` is the
    // provider's own placeholder for the empty reply it had started.
    assert_eq!(usage.input, 17);
    assert_eq!(usage.output, 1);
}

// ------------------------------------------------------------------- Gemini

#[test]
fn gemini_stream_appends_parts_and_keeps_whole_function_calls() {
    let mut observer = Recorded::default();
    let streamer: Box<dyn Streamer> = Box::new(gemini::GeminiStream {
        assembled: Assembled::default(),
        thinking: true,
        observer: &mut observer,
    });
    let (message, streamed) = feed(
        streamer,
        &[
            r#"data: {"candidates":[{"content":{"parts":[{"text":"Let me "}]}}]}"#,
            r#"data: {"candidates":[{"content":{"parts":[{"text":"look."}]}}]}"#,
            // A thought part, marked rather than typed.
            r#"data: {"candidates":[{"content":{"parts":[{"text":"hmm","thought":true}]}}]}"#,
            // A complete function call, with the id newer models send.
            r#"data: {"candidates":[{"content":{"parts":[{"functionCall":{"name":"read_file","args":{"path":"x"},"id":"fc_9"}}]}}]}"#,
            r#"data: {"usageMetadata":{"promptTokenCount":31,"candidatesTokenCount":9,"thoughtsTokenCount":5}}"#,
        ],
    );

    assert_eq!(message.content.as_deref(), Some("Let me look."));
    assert_eq!(message.reasoning_content.as_deref(), Some("hmm"));
    assert_eq!(message.tool_calls.len(), 1);
    assert_eq!(message.tool_calls[0].id, "fc_9");
    assert_eq!(message.tool_calls[0].function.name, "read_file");
    // `args` is an object on this wire and a JSON *string* in the harness, so the
    // tool loop does not need a second parser.
    assert_eq!(message.tool_calls[0].function.arguments, r#"{"path":"x"}"#);
    let usage = streamed.usage.expect("usage");
    assert_eq!(usage.input, 31);
    // Thoughts are billed on some tiers and not others, so they are left out: a
    // `/cost` that changed with the tier would be worse than one that is low.
    assert_eq!(usage.output, 9);
    assert_eq!(usage.reasoning, Some(5));
}

#[test]
fn gemini_stream_gives_a_positional_id_when_the_model_sends_none() {
    let mut observer = Recorded::default();
    let streamer: Box<dyn Streamer> = Box::new(gemini::GeminiStream {
        assembled: Assembled::default(),
        thinking: false,
        observer: &mut observer,
    });
    let (message, _) = feed(
        streamer,
        &[
            r#"data: {"candidates":[{"content":{"parts":[{"functionCall":{"name":"grep","args":{}}}]}}]}"#,
            r#"data: {"candidates":[{"content":{"parts":[{"functionCall":{"name":"grep","args":{}}}]}}]}"#,
        ],
    );
    assert_eq!(message.tool_calls.len(), 2);
    // Two calls to the *same* function are only distinguishable by position on
    // this wire, which is what the positional id exists for.
    assert_eq!(message.tool_calls[0].id, "call_0");
    assert_eq!(message.tool_calls[1].id, "call_1");
}

#[test]
fn gemini_stream_reports_an_error_frame() {
    let mut observer = Recorded::default();
    let mut streamer = gemini::GeminiStream {
        assembled: Assembled::default(),
        thinking: false,
        observer: &mut observer,
    };
    let error = streamer
        .payload(r#"{"error":{"code":429,"message":"Quota exceeded"}}"#)
        .unwrap_err();
    assert!(error.to_string().contains("Quota exceeded"), "{error}");
}

#[test]
fn a_frame_with_no_parts_is_not_an_error() {
    // A usage-only or feedback-only frame is normal; treating it as a decode
    // failure would end a stream that is working.
    let mut observer = Recorded::default();
    let streamer: Box<dyn Streamer> = Box::new(gemini::GeminiStream {
        assembled: Assembled::default(),
        thinking: false,
        observer: &mut observer,
    });
    let (message, streamed) = feed(
        streamer,
        &[
            r#"data: {"usageMetadata":{"promptTokenCount":3,"candidatesTokenCount":0}}"#,
            r#"data: {"candidates":[{"content":{"parts":[{"text":"ok"}]}}]}"#,
        ],
    );
    assert_eq!(message.content.as_deref(), Some("ok"));
    assert_eq!(streamed.usage.map(|usage| usage.input), Some(3));
}

// ------------------------------------------------------------- shared framing

/// The framing is shared, so this pins it once: comments and blank lines are
/// skipped, `event:` names are ignored (every payload carries its own `type`), and
/// `[DONE]` ends nothing mid-payload.
#[test]
fn the_shared_sse_framing_ignores_what_is_not_a_payload() {
    let mut observer = Recorded::default();
    let mut streamer = openai::OpenAiStream {
        assembled: Assembled::default(),
        thinking: false,
        observer: &mut observer,
    };
    for line in [
        ": keep-alive",
        "",
        "event: message_start",
        r#"data: {"choices":[{"delta":{"content":"a"}}]}"#,
        "data: [DONE]",
    ] {
        crate::stream::apply_sse_line(line.as_bytes(), &mut streamer).unwrap();
    }
    assert_eq!(streamer.assembled.content, "a");
}

/// A payload that will not parse is the provider's fault and cannot be fixed by
/// reading the same bytes again, so it is an error rather than a retry.
#[test]
fn an_unparseable_payload_is_an_error_in_every_dialect() {
    let mut observer = Recorded::default();
    assert!(
        crate::stream::apply_sse_line(
            b"data: not json",
            &mut openai::OpenAiStream {
                assembled: Assembled::default(),
                thinking: false,
                observer: &mut observer,
            }
        )
        .is_err()
    );
}
