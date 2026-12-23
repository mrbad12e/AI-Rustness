use super::*;

#[test]
fn a_disabled_chat_endpoint_is_recognised_and_nothing_else_is() {
    use crate::retry::Failure;
    let disabled = Failure::from_status(
        reqwest::StatusCode::BAD_REQUEST,
        r#"{"error":{"code":"chat_completions_disabled","message":"本站已停用 /v1/chat/completions 接口，请改用 /v1/responses"}}"#
            .to_string(),
        None,
    );
    assert!(crate::dialect::chat_completions_disabled(&disabled));

    // A removed route, which some gateways answer instead of a body.
    let not_found = Failure::from_status(
        reqwest::StatusCode::NOT_FOUND,
        "<html>404 Not Found: /v1/chat/completions</html>".to_string(),
        None,
    );
    assert!(crate::dialect::chat_completions_disabled(&not_found));

    // jarvis.ai: `404 unsupported_endpoint`, with the reason only in the prose.
    let unsupported_endpoint = Failure::from_status(
        reqwest::StatusCode::NOT_FOUND,
        r#"{"error":{"message":"本站只支持 Responses 接口（Codex CLI / Codex Desktop），不支持 Chat Completions。请在 ~/.codex/config.toml 的 provider 里设置 base_url = \"https://jarvisai.to/v1\"、wire_api = \"responses\"。This service only supports the Responses API (wire_api = \"responses\").","type":"invalid_request_error","code":"unsupported_endpoint"}}"#
            .to_string(),
        None,
    );
    assert!(crate::dialect::chat_completions_disabled(
        &unsupported_endpoint
    ));

    // An unrelated 404 that happens to say "unsupported" is not a retired route.
    let unrelated_404 = Failure::from_status(
        reqwest::StatusCode::NOT_FOUND,
        r#"{"error":{"code":"unsupported_endpoint","message":"model not found"}}"#.to_string(),
        None,
    );
    assert!(!crate::dialect::chat_completions_disabled(&unrelated_404));

    // A plain bad request stays a bad request.
    let other = Failure::from_status(
        reqwest::StatusCode::BAD_REQUEST,
        r#"{"error":{"message":"model not found"}}"#.to_string(),
        None,
    );
    assert!(!crate::dialect::chat_completions_disabled(&other));
    assert!(!crate::dialect::chat_completions_disabled(
        &Failure::RateLimited {
            body: String::new(),
            wait: None,
        }
    ));
}

/// The turn switches a session that met a retired `/chat/completions` to the
/// Responses dialect and persists it, so the very next request goes to
/// `/responses` and a resume keeps the endpoint that works.
#[tokio::test]
async fn a_retired_chat_endpoint_switches_the_turn_to_responses() {
    let refusal = r#"{"error":{"code":"chat_completions_disabled","message":"use /v1/responses"}}"#;
    let ok = r#"{"output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"switched"}]}]}"#;
    let (base_url, captured) = serve_statuses(
        vec![
            ("400 Bad Request", refusal.to_string()),
            ("200 OK", ok.to_string()),
        ],
        "application/json",
    );

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, mut session, _cleanup) =
        session_on(chat_protocol::Dialect::OpenAi, &base_url, &options);
    let (report, _messages) = turn(&mut session, &options, &mut store, &base_url).await;

    assert!(report.failure.is_none(), "{:?}", report.failure);
    // Persisted: a resumed session would otherwise re-send the same 400.
    let reloaded = store.load_session(&session.id).unwrap();
    assert_eq!(reloaded.session.dialect, "responses");

    let requests = captured.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].path, "/chat/completions");
    assert_eq!(requests[1].path, "/responses");
}

/// A `404 unsupported_endpoint` refusal whose prose names the Responses API also
/// switches the session to `/responses` and persists it, like the `400` spelling.
#[tokio::test]
async fn an_unsupported_endpoint_404_switches_the_turn_to_responses() {
    let refusal = r#"{"error":{"message":"This service only supports the Responses API (wire_api = \"responses\").","type":"invalid_request_error","code":"unsupported_endpoint"}}"#;
    let ok = r#"{"output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"switched"}]}]}"#;
    let (base_url, captured) = serve_statuses(
        vec![
            ("404 Not Found", refusal.to_string()),
            ("200 OK", ok.to_string()),
        ],
        "application/json",
    );

    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, mut session, _cleanup) =
        session_on(chat_protocol::Dialect::OpenAi, &base_url, &options);
    let (report, _messages) = turn(&mut session, &options, &mut store, &base_url).await;

    assert!(report.failure.is_none(), "{:?}", report.failure);
    let reloaded = store.load_session(&session.id).unwrap();
    assert_eq!(reloaded.session.dialect, "responses");

    let requests = captured.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].path, "/chat/completions");
    assert_eq!(requests[1].path, "/responses");
}

// -------------------------------------------------------------- dispatch

/// The dialect is a stored value, not a guess: a session created as OpenAI must keep
/// talking `/chat/completions` even when its base URL looks like something else, and
/// vice versa. This is the resume case, where re-inferring would silently change the
/// protocol of a conversation that was working.
#[tokio::test]
async fn the_stored_dialect_decides_the_endpoint_not_the_url() {
    let done =
        r#"{"choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]}"#;
    let (base_url, captured) = serve(vec![done.to_string()], "application/json");

    // The URL is a loopback address and says nothing; only the row does.
    let options = SessionOptions::from_json(r#"{"stream":false}"#);
    let (mut store, mut session, _cleanup) =
        session_on(chat_protocol::Dialect::OpenAi, &base_url, &options);
    turn(&mut session, &options, &mut store, &base_url).await;

    let requests = captured.lock().unwrap();
    assert_eq!(requests[0].path, "/chat/completions");
    // And the historical body shape is preserved byte for byte for a text-only
    // history: `content` is a string, not a parts array.
    assert_eq!(
        requests[0].body["messages"][1]["content"],
        serde_json::json!("go")
    );
}

// -------------------------------------------------------------- one-shot

// -------------------------------------------------------------- one-shot
