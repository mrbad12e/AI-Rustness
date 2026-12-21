//! Integration test for `web_fetch` against a local (fake) HTTP server, the
//! same way a model would reach it via `execute_tool`.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;

use serde_json::json;
use tools::execute_tool;

fn serve_one(body: &str) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    let owned = body.to_string();

    thread::spawn(move || {
        if let Some(Ok(mut stream)) = listener.incoming().next() {
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let mut response = String::new();
            response.push_str("HTTP/1.1 200 OK\r\n");
            response.push_str("Content-Type: text/html\r\n");
            response.push_str(&format!("Content-Length: {}\r\n", owned.len()));
            response.push_str("Connection: close\r\n");
            response.push_str("\r\n");
            response.push_str(&owned);
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });

    port
}

#[test]
fn web_fetch_returns_local_page() {
    let body = "<html><body><h1>Hello from fake server</h1></body></html>";
    let port = serve_one(body);

    let result = execute_tool(
        "web_fetch",
        &json!({"url": format!("http://127.0.0.1:{}/", port), "max_bytes": 4096}),
    )
    .expect("web_fetch should succeed");
    assert!(result.contains("Hello from fake server"), "{}", result);
    assert!(result.contains("200 OK"), "{}", result);
}

#[test]
fn web_fetch_truncates_to_max_bytes() {
    let body = "x".repeat(10_000);
    let port = serve_one(&body);

    let result = execute_tool(
        "web_fetch",
        &json!({"url": format!("http://127.0.0.1:{}/", port), "max_bytes": 50}),
    )
    .expect("web_fetch should succeed");
    assert!(result.contains("... truncated"), "{}", result);
    assert!(result.len() < 300, "{}", result);
}

#[test]
fn web_fetch_reports_errors() {
    let result = execute_tool(
        "web_fetch",
        &json!({"url": "http://127.0.0.1:1/", "max_bytes": 4096}),
    );
    assert!(
        result.is_err(),
        "expected error for refused connection: {:?}",
        result
    );
}
