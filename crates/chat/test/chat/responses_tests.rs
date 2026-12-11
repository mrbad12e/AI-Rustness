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
        crate::responses::extract_text(body).unwrap(),
        "Summary: the user asked four questions."
    );
}


#[test]
fn responses_body_text_falls_back_to_output_text_and_chat_shape() {
    // Some gateways aggregate the text at the top level.
    let aggregated = r#"{"output_text": "one line"}"#;
    assert_eq!(crate::responses::extract_text(aggregated).unwrap(), "one line");

    // Others answer with the chat-completions shape.
    let chat = r#"{"choices": [{"message": {"role": "assistant", "content": "chat shape"}}]}"#;
    assert_eq!(crate::responses::extract_text(chat).unwrap(), "chat shape");
}


#[test]
fn responses_body_errors_and_empty_output_are_reported() {
    let error = crate::responses::extract_text(r#"{"error": {"message": "bad key"}}"#).unwrap_err();
    assert!(error.to_string().contains("bad key"));

    let error = crate::responses::extract_text(r#"{"error": "overloaded"}"#).unwrap_err();
    assert!(error.to_string().contains("overloaded"));

    // An empty or unparsable body must not silently summarize to nothing.
    let error = crate::responses::extract_text(r#"{"output": []}"#).unwrap_err();
    assert!(error.to_string().contains("empty response"));
    assert!(crate::responses::extract_text("not json").is_err());
}


#[test]
fn responses_request_matches_the_documented_body() {
    let request = crate::responses::ResponsesRequest {
        model: "qwen4-max",
        input: "Please briefly introduce artificial intelligence.",
    };
    let json = serde_json::to_value(&request).unwrap();
    assert_eq!(json["model"], "qwen4-max");
    assert_eq!(
        json["input"],
        "Please briefly introduce artificial intelligence."
    );
    // No output cap: providers disagree about `max_output_tokens`, and omitting it
    // lets each model stop at its own ceiling. Nothing else is sent either: the
    // endpoint rejects unknown control fields.
    assert!(json.get("max_output_tokens").is_none(), "{}", json);
    assert_eq!(json.as_object().unwrap().len(), 2);
}


