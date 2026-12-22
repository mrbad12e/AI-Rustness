//! Tests for the one-shot paths: the Responses API body, and the three ways one
//! schema is spelled across dialects.

use chat_protocol::{ChatMessage, Role, SessionOptions};

/// The one-shot path decodes through the Responses wire now (its streamed and
/// whole-body replies are assembled by the same code), so these pin the gateway
/// shapes that wire accepts.
fn decoded_text(body: &str) -> Result<String, String> {
    crate::dialect::responses::decode(body)
        .map(|(message, _)| message.content.unwrap_or_default())
        .map_err(|failure| failure.message("responses request"))
}

#[test]
fn responses_body_text_is_extracted_from_output_items() {
    // Shape documented for `POST /compatible-mode/v1/responses`.
    let body = r#"{
        "id": "resp_1",
        "object": "response",
        "model": "qwen4-max",
        "output": [
            {"type": "reasoning", "summary": []},
            {"type": "message", "role": "assistant", "content": [
                {"type": "output_text", "text": "Summary: the user asked "},
                {"type": "output_text", "text": "four questions."}
            ]}
        ]
    }"#;
    assert_eq!(
        decoded_text(body).unwrap(),
        "Summary: the user asked four questions."
    );
}

#[test]
fn responses_body_text_falls_back_to_output_text_and_chat_shape() {
    // Some gateways aggregate the text at the top level.
    let aggregated = r#"{"output_text": "one line"}"#;
    assert_eq!(decoded_text(aggregated).unwrap(), "one line");

    // Others answer with the chat-completions shape.
    let chat = r#"{"choices": [{"message": {"role": "assistant", "content": "chat shape"}}]}"#;
    assert_eq!(decoded_text(chat).unwrap(), "chat shape");
}

#[test]
fn responses_body_errors_and_empty_output_are_reported() {
    let error = decoded_text(r#"{"error": {"message": "bad key"}}"#).unwrap_err();
    assert!(error.contains("bad key"), "{error}");

    let error = decoded_text(r#"{"error": "overloaded"}"#).unwrap_err();
    assert!(error.contains("overloaded"), "{error}");

    // An empty or unparsable body must not silently summarize to nothing.
    let error = decoded_text(r#"{"output": []}"#).unwrap_err();
    assert!(error.contains("no output"), "{error}");
    assert!(decoded_text("not json").is_err());
}

#[test]
fn responses_request_matches_the_documented_body() {
    let request = crate::responses::ResponsesRequest::text_only(
        "qwen4-max",
        "Please briefly introduce artificial intelligence.",
    );
    let json = serde_json::to_value(&request).unwrap();
    assert_eq!(json["model"], "qwen4-max");
    assert_eq!(
        json["input"],
        "Please briefly introduce artificial intelligence."
    );
    // Streamed: a relay may refuse a non-streamed body outright, and this path
    // has no user to retry it.
    assert_eq!(json["stream"], true, "{}", json);
    // No output cap: providers disagree about `max_output_tokens`, and omitting it
    // lets each model stop at its own ceiling. Nothing else is sent either: the
    // endpoint rejects unknown control fields.
    assert!(json.get("max_output_tokens").is_none(), "{}", json);
    assert_eq!(json.as_object().unwrap().len(), 3);
}

/// A schema-carrying Responses request puts it in `text.format` — the Responses
/// API's nesting, *not* chat-completions' top-level `response_format`, and not the
/// SDK helper name `output_format`. Getting this wrong is a `400` whose message
/// names a field the caller never wrote.
#[test]
fn a_structured_responses_request_carries_the_schema_under_text_format() {
    let format = chat_protocol::ResponseFormat::lenient(
        "dream-verdicts",
        serde_json::json!({"type": "object", "properties": {}}),
    );
    let request = crate::responses::ResponsesRequest::with_format("qwen4-max", "go", &format);
    let json = serde_json::to_value(&request).unwrap();
    assert_eq!(json["text"]["format"]["type"], "json_schema");
    assert_eq!(json["text"]["format"]["name"], "dream-verdicts");
    assert_eq!(json["text"]["format"]["strict"], false);
    assert_eq!(
        json["text"]["format"]["schema"]["type"],
        serde_json::json!("object")
    );
    assert_eq!(json["stream"], true, "{json}");
    // The chat-completions spelling must not appear here.
    assert!(json.get("response_format").is_none(), "{json}");
}

/// The three spellings of one schema. Each dialect is asked for the same format and
/// the request bodies are compared, because a field in the wrong place is a `400`
/// on that provider only — and that failure surfaces as "the provider is down".
#[test]
fn each_dialect_spells_one_schema_its_own_way() {
    use crate::dialect::{anthropic, gemini, openai};

    let format = chat_protocol::ResponseFormat::new(
        "verdicts",
        serde_json::json!({
            "type": "object",
            "properties": {"note": {"type": "string"}},
            "required": ["note"],
            "additionalProperties": false
        }),
    );
    let messages = vec![ChatMessage::new(Role::USER, "go")];
    let plan = |wire: &dyn crate::dialect::Wire| {
        crate::dialect::dialect_plan(
            wire,
            "m",
            "http://localhost/v1",
            &messages,
            &SessionOptions::from_json(r#"{"stream":false}"#),
            &[],
            Some(&format),
            "",
        )
        .unwrap()
        .body()
        .clone()
    };

    // OpenAI: top-level `response_format`, schema nested under `json_schema`.
    let body = plan(openai::wire());
    assert_eq!(body["response_format"]["type"], "json_schema");
    assert_eq!(body["response_format"]["json_schema"]["name"], "verdicts");
    assert_eq!(body["response_format"]["json_schema"]["strict"], true);
    assert_eq!(
        body["response_format"]["json_schema"]["schema"]["required"],
        serde_json::json!(["note"])
    );

    // Anthropic: `output_config.format`, and no `name` field (that one is OpenAI's).
    let body = plan(anthropic::wire());
    assert_eq!(body["output_config"]["format"]["type"], "json_schema");
    assert_eq!(body["output_config"]["format"]["schema"]["type"], "object");
    assert!(body.get("response_format").is_none(), "{body}");

    // Gemini: `generationConfig`, with the capitalised schema vocabulary and
    // `responseMimeType` beside it.
    let body = plan(gemini::wire());
    assert_eq!(
        body["generationConfig"]["responseMimeType"],
        "application/json"
    );
    assert_eq!(body["generationConfig"]["responseSchema"]["type"], "OBJECT");
    assert_eq!(
        body["generationConfig"]["responseSchema"]["properties"]["note"]["type"],
        "STRING"
    );
    // `additionalProperties` does not exist in this API's vocabulary.
    assert!(
        body["generationConfig"]["responseSchema"]
            .get("additionalProperties")
            .is_none()
    );
}

#[test]
fn effort_is_opt_in_and_translated_per_dialect() {
    use crate::dialect::{Wire, anthropic, dialect_plan, gemini, openai};
    let plan = |wire: &dyn Wire, options: &SessionOptions| {
        dialect_plan(
            wire,
            "gemini-2.5-pro",
            "http://localhost/v1",
            &[],
            options,
            &[],
            None,
            "",
        )
        .unwrap()
        .body()
        .clone()
    };
    let mut options = SessionOptions::default();
    assert!(
        plan(openai::wire(), &options)
            .get("reasoning_effort")
            .is_none()
    );
    for (level, anthropic_budget, gemini_budget) in [
        ("low", 1024, 1024),
        ("medium", 8192, 8192),
        ("high", 16384, 16384),
    ] {
        options.set_effort(level).unwrap();
        let saved = SessionOptions::from_json(&options.to_json());
        assert_eq!(plan(openai::wire(), &saved)["reasoning_effort"], level);
        assert_eq!(
            plan(anthropic::wire(), &saved)["thinking"]["budget_tokens"],
            anthropic_budget
        );
        assert_eq!(
            plan(gemini::wire(), &saved)["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            gemini_budget
        );
    }
    options.thinking = false;
    assert!(
        plan(openai::wire(), &options)
            .get("reasoning_effort")
            .is_none()
    );
    assert!(plan(anthropic::wire(), &options).get("thinking").is_none());
}

/// Gemini's thinking budget and its response schema share one `generationConfig`
/// object. Inserting them separately clobbered one of the two, which silently lost
/// either the thinking budget or the schema.
#[test]
fn gemini_keeps_thinking_and_the_response_schema_in_one_config() {
    use crate::dialect::gemini;

    let format = chat_protocol::ResponseFormat::new(
        "verdicts",
        serde_json::json!({"type": "object", "properties": {}}),
    );
    let messages = vec![ChatMessage::new(Role::USER, "go")];
    let mut options = SessionOptions::from_json(r#"{"stream":false}"#);
    options.thinking = true;
    let body = crate::dialect::dialect_plan(
        gemini::wire(),
        "m",
        "http://localhost/v1",
        &messages,
        &options,
        &[],
        Some(&format),
        "",
    )
    .unwrap()
    .body()
    .clone();
    assert_eq!(
        body["generationConfig"]["responseMimeType"],
        "application/json"
    );
    assert_eq!(
        body["generationConfig"]["thinkingConfig"]["thinkingBudget"],
        8192
    );
}

/// Anthropic's schema compiler rejects two shapes that plain JSON Schema allows,
/// both with a `400`: an object with `properties` but no `required`, and an open
/// object. Both are repaired rather than forwarded, so a caller writes plain JSON
/// Schema and the dialect adapts it — the bargain `to_schema` already makes for
/// Gemini.
#[test]
fn anthropic_schemas_are_made_valid_for_its_compiler() {
    use crate::dialect::anthropic;

    let repaired = anthropic::json_schema_for(&serde_json::json!({
        "type": "object",
        "properties": {
            "inner": {"type": "object", "properties": {"a": {"type": "string"}}}
        }
    }));
    assert_eq!(repaired["required"], serde_json::json!([]));
    assert_eq!(repaired["additionalProperties"], false);
    // Recursively, not just at the top level.
    assert_eq!(
        repaired["properties"]["inner"]["required"],
        serde_json::json!([])
    );
    assert_eq!(
        repaired["properties"]["inner"]["additionalProperties"],
        false
    );

    // A schema that is already complete is left alone.
    let complete = serde_json::json!({
        "type": "object",
        "properties": {"a": {"type": "string"}},
        "required": ["a"],
        "additionalProperties": false
    });
    assert_eq!(anthropic::json_schema_for(&complete), complete);

    // A non-object schema would make the whole request invalid.
    assert_eq!(
        anthropic::json_schema_for(&serde_json::json!("nonsense"))["type"],
        "object"
    );
}
