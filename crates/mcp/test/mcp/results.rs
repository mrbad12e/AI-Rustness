use super::*;

#[test]
fn a_text_result_becomes_the_tool_text() {
    let result = convert::CallToolResult {
        content: vec![convert::ContentBlock::Text {
            text: "hello".into(),
        }],
        structured_content: None,
        is_error: false,
    };
    assert_eq!(convert::call_result_text(&result).unwrap(), "hello");
}

/// `isError: true` is a tool *execution* error, which the model should see so it
/// can self-correct — it becomes `Err`, which the turn renders as
/// `[tool error: …]`.
#[test]
fn an_execution_error_becomes_an_err_the_model_can_read() {
    let result = convert::CallToolResult {
        content: vec![convert::ContentBlock::Text {
            text: "invalid date".into(),
        }],
        structured_content: None,
        is_error: true,
    };
    assert_eq!(
        convert::call_result_text(&result).unwrap_err(),
        "invalid date"
    );
}

/// A chatty server must not be able to eat the context window in one call.
#[test]
fn oversized_results_are_clipped_to_the_shared_cap() {
    let result = convert::CallToolResult {
        content: vec![convert::ContentBlock::Text {
            text: "x".repeat(90_000),
        }],
        structured_content: None,
        is_error: false,
    };
    let out = convert::call_result_text(&result).unwrap();
    assert!(out.chars().count() <= 40_000 + 200);
    assert!(out.contains("truncated"));
}

// ------------------------------------------------------------ transport ----
