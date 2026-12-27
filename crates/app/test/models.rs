//! Unit tests for provider model metadata parsing.

use super::*;
use chat::retry::{ERROR_BODY_LIMIT, clip_body, is_retryable_status, retry_delay};
use std::time::Duration;

fn parse(json: &str) -> ModelsResponse {
    serde_json::from_str(json).unwrap()
}

fn first_window(json: &str) -> Option<usize> {
    parse(json).data[0].context_window()
}

#[test]
fn reads_common_context_window_fields() {
    for (field, tokens) in [
        ("context_length", 128_000),
        ("context_window", 32_768),
        ("max_context_length", 131_072),
        ("max_model_len", 8_192),
        ("max_input_tokens", 200_000),
    ] {
        let json = format!(r#"{{"data":[{{"id":"m","{}":{}}}]}}"#, field, tokens);
        assert_eq!(first_window(&json), Some(tokens), "field {}", field);
    }
}

#[test]
fn reads_nested_top_provider_context_length() {
    let json = r#"{"data":[{"id":"m","top_provider":{"context_length":65536}}]}"#;
    assert_eq!(first_window(json), Some(65_536));
}

#[test]
fn conflicting_fields_take_the_smallest_window() {
    let json =
        r#"{"data":[{"id":"m","context_length":128000,"top_provider":{"context_length":8192}}]}"#;
    assert_eq!(first_window(json), Some(8_192));
}

#[test]
fn missing_zero_or_nonsense_metadata_is_none() {
    assert_eq!(first_window(r#"{"data":[{"id":"m"}]}"#), None);
    assert_eq!(
        first_window(r#"{"data":[{"id":"m","context_length":0,"max_model_len":0}]}"#),
        None
    );
    assert_eq!(
        first_window(r#"{"data":[{"id":"m","context_length":"huge"}]}"#),
        None
    );
}

#[test]
fn ignores_unknown_fields() {
    let json = r#"{"data":[{"id":"m","name":"Model","pricing":{"prompt":"0"}}]}"#;
    assert_eq!(first_window(json), None);
}

#[test]
fn management_root_strips_the_compatible_mode_suffix() {
    assert_eq!(
        management_root("https://ws.example.com/compatible-mode/v1").as_deref(),
        Some("https://ws.example.com")
    );
    assert_eq!(
        management_root("https://ws.example.com/compatible-mode/v1/").as_deref(),
        Some("https://ws.example.com")
    );
    assert_eq!(management_root("https://api.example.com/v1"), None);
}

#[test]
fn management_limits_fill_missing_context_windows() {
    let mut models = parse(
        r#"{"data":[{"id":"m1"},{"id":"m2"},{"id":"m3"},{"id":"m4","context_window":8192}]}"#,
    );
    let response: ManagementResponse = serde_json::from_str(
        r#"{"output":{"total":4,"page_no":1,"page_size":100,"models":[
            {"model":"m1","model_info":{"context_window":1000000,"max_input_tokens":991808}},
            {"model":"m2","model_info":{"max_input_tokens":262144}},
            {"model":"m3","model_info":null},
            {"model":"m4","model_info":{"context_window":1048576}}
        ]}}"#,
    )
    .unwrap();

    apply_management_limits(&mut models, &response);

    assert_eq!(models.data[0].context_window(), Some(1_000_000));
    assert_eq!(models.data[1].context_window(), Some(262_144));
    assert_eq!(models.data[2].context_window(), None);
    // The compatible endpoint's smaller value still wins.
    assert_eq!(models.data[3].context_window(), Some(8_192));
}

#[tokio::test]
async fn fetches_management_limits_when_compatible_list_omits_them() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut accepted = 0;
        while accepted < 2 && Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let mut buffer = [0u8; 4096];
                    let read = stream.read(&mut buffer).unwrap();
                    let request = String::from_utf8_lossy(&buffer[..read]);
                    let body = if request.starts_with("GET /compatible-mode/v1/models ") {
                        r#"{"data":[{"id":"m1"},{"id":"m2"}]}"#
                    } else if request.starts_with("GET /api/v1/models?page_no=1") {
                        r#"{"output":{"total":2,"page_no":1,"page_size":100,"models":[{"model":"m1","model_info":{"context_window":1000000}},{"model":"m2","model_info":{"max_input_tokens":262144}}]}}"#
                    } else {
                        r#"{"data":[]}"#
                    };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    accepted += 1;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    let client = reqwest::Client::new();
    let models = fetch_models(
        &client,
        &format!("http://{}/compatible-mode/v1", address),
        "",
        Dialect::OpenAi,
    )
    .await
    .unwrap();
    assert_eq!(models.data[0].context_window(), Some(1_000_000));
    assert_eq!(models.data[1].context_window(), Some(262_144));
    server.join().unwrap();
}

#[test]
fn retries_only_transient_or_rate_limited_statuses() {
    use reqwest::StatusCode;

    for status in [
        StatusCode::TOO_MANY_REQUESTS,
        StatusCode::INTERNAL_SERVER_ERROR,
        StatusCode::BAD_GATEWAY,
        StatusCode::SERVICE_UNAVAILABLE,
        StatusCode::GATEWAY_TIMEOUT,
    ] {
        assert!(is_retryable_status(status), "{status} should be retried");
    }
    for status in [
        StatusCode::BAD_REQUEST,
        StatusCode::UNAUTHORIZED,
        StatusCode::FORBIDDEN,
        StatusCode::NOT_FOUND,
    ] {
        assert!(
            !is_retryable_status(status),
            "{status} should not be retried"
        );
    }
}

/// The schedule comes from `chat::retry`, so `/models` and the chat turn cannot
/// disagree about how long to wait again (they did: 250ms here, 1s there).
#[test]
fn retry_delay_backs_off_with_a_cap() {
    assert_eq!(retry_delay(0), Duration::from_millis(1_000));
    assert_eq!(retry_delay(1), Duration::from_millis(2_000));
    assert_eq!(retry_delay(2), Duration::from_millis(4_000));
    assert_eq!(retry_delay(3), Duration::from_millis(8_000));
    assert_eq!(retry_delay(99), Duration::from_millis(8_000));
}

#[test]
fn clips_long_error_bodies() {
    // The cap moved into `chat::retry`, where every path gets it: `/models` used
    // to be the only call site that clipped, and a chat failure could dump a whole
    // provider error page into the transcript.
    let body = "x".repeat(2_000);
    let clipped = clip_body(&body);
    assert_eq!(
        clipped.chars().count(),
        ERROR_BODY_LIMIT + "… (body truncated)".chars().count()
    );
    assert!(clipped.ends_with("… (body truncated)"));
    assert_eq!(clip_body("  short  "), "short");
}

#[test]
fn models_page_splits_into_twenty_per_page() {
    let items: Vec<usize> = (0..41).collect();

    let (slice, pages) = models_page(&items, 0);
    assert_eq!(pages, 3);
    assert_eq!(slice.len(), MODELS_PER_PAGE);
    assert_eq!(slice[0], 0);

    let (slice, pages) = models_page(&items, 1);
    assert_eq!(pages, 3);
    assert_eq!(slice.len(), MODELS_PER_PAGE);
    assert_eq!(slice[0], MODELS_PER_PAGE);

    // The last page carries the remainder.
    let (slice, pages) = models_page(&items, 2);
    assert_eq!(pages, 3);
    assert_eq!(slice, &[40]);
}

#[test]
fn models_page_counts_exact_multiples_without_a_blank_page() {
    let items: Vec<usize> = (0..40).collect();
    assert_eq!(models_page(&items, 0).1, 2);
    assert_eq!(models_page(&items, 1).0.len(), MODELS_PER_PAGE);

    let items: Vec<usize> = (0..MODELS_PER_PAGE).collect();
    assert_eq!(models_page(&items, 0).1, 1);
}

#[test]
fn models_page_clamps_out_of_range_pages_and_handles_empty() {
    let items: Vec<usize> = (0..41).collect();
    assert_eq!(models_page(&items, 99).0, &[40]);
    assert_eq!(models_page::<usize>(&[], 0), (&[][..], 0));
    assert_eq!(models_page::<usize>(&[], 5), (&[][..], 0));
}

#[tokio::test]
async fn retries_transient_statuses_then_succeeds() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let requests = Arc::new(AtomicUsize::new(0));
    let server_requests = Arc::clone(&requests);

    let server = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut accepted = 0;
        while accepted < 3 && Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let mut buffer = [0u8; 4096];
                    let _ = stream.read(&mut buffer);
                    let attempt = server_requests.fetch_add(1, Ordering::SeqCst);
                    if attempt < 2 {
                        let _ = write!(
                            stream,
                            "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        );
                    } else {
                        let body = r#"{"data":[{"id":"retry-model"}]}"#;
                        let _ = write!(
                            stream,
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                    }
                    accepted += 1;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    let client = reqwest::Client::new();
    let models = fetch_models(
        &client,
        &format!("http://{}/v1", address),
        "",
        Dialect::OpenAi,
    )
    .await
    .unwrap();
    assert_eq!(models.data[0].id, "retry-model");
    assert_eq!(requests.load(Ordering::SeqCst), 3);
    server.join().unwrap();
}

/// The Models API is `GET {base}/models` for every dialect, but Anthropic
/// authenticates with `x-api-key` + `anthropic-version`, not a bearer token, so a
/// bearer-only request is a 401 there. Pins the headers the server receives and
/// that the nested `max_input_tokens` becomes a context window.
#[tokio::test]
async fn anthropic_models_send_api_key_and_version_and_read_the_window() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let captured = Arc::new(Mutex::new(String::new()));
    let sink = captured.clone();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buffer = [0u8; 4096];
        let read = stream.read(&mut buffer).unwrap();
        *sink.lock().unwrap() = String::from_utf8_lossy(&buffer[..read]).to_string();
        let body = r#"{"data":[{"id":"claude-x","max_input_tokens":200000}],"has_more":false}"#;
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
    });

    let client = reqwest::Client::new();
    let models = fetch_models(
        &client,
        &format!("http://{}/v1", address),
        "sk-ant-test",
        Dialect::Anthropic,
    )
    .await
    .unwrap();
    server.join().unwrap();

    let request = captured.lock().unwrap().clone();
    assert!(request.starts_with("GET /v1/models "), "request: {request}");
    assert!(
        request.contains("x-api-key: sk-ant-test"),
        "request: {request}"
    );
    assert!(
        request.contains("anthropic-version: 2023-06-01"),
        "request: {request}"
    );
    assert!(
        !request.contains("authorization:"),
        "Anthropic must not get a bearer token: {request}"
    );
    assert_eq!(models.data[0].id, "claude-x");
    assert_eq!(models.data[0].context_window(), Some(200_000));
}
