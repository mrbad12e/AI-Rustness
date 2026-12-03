//! Unit tests for provider model metadata parsing.

use super::*;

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
    let json = r#"{"data":[{"id":"m","context_length":128000,"top_provider":{"context_length":8192}}]}"#;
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

#[test]
fn retry_delay_backs_off_with_a_cap() {
    use std::time::Duration;

    assert_eq!(retry_delay(0), Duration::from_millis(250));
    assert_eq!(retry_delay(1), Duration::from_millis(500));
    assert_eq!(retry_delay(2), Duration::from_millis(1_000));
    assert_eq!(retry_delay(3), Duration::from_millis(2_000));
    assert_eq!(retry_delay(99), Duration::from_millis(2_000));
}

#[test]
fn clips_long_error_bodies() {
    let body = "x".repeat(2_000);
    let clipped = clip_error_body(&body);
    assert_eq!(clipped.chars().count(), 501);
    assert!(clipped.ends_with('…'));
    assert_eq!(clip_error_body("  short  "), "short");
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
    let models = fetch_models(&client, &format!("http://{}/v1", address), "")
        .await
        .unwrap();
    assert_eq!(models.data[0].id, "retry-model");
    assert_eq!(requests.load(Ordering::SeqCst), 3);
    server.join().unwrap();
}
