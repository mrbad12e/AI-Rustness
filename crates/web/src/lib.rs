//! Local web dashboard for editing the files the harness keeps on disk:
//! agent definitions, workflow recipes, and MCP manifests.
//!
//! The crate owns all HTTP and HTML. Other harness crates never depend on it,
//! and it reuses their storage types instead of re-implementing parsing or path
//! rules. Version 1 has no endpoint that runs a command or returns a secret.

mod api;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;

use agents::AgentStore;
use axum::Router;
use axum::extract::{Request, State};
use axum::http::{StatusCode, header::AUTHORIZATION};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use commands::WorkflowStore;

#[cfg(test)]
#[path = "../test/unit.rs"]
mod tests;

#[cfg(test)]
#[path = "../test/web.rs"]
mod integration_tests;

const INDEX_HTML: &str = include_str!("static/index.html");
const APP_JS: &str = include_str!("static/app.js");
const API_JS: &str = include_str!("static/api.js");
const AGENTS_JS: &str = include_str!("static/agents.js");
const WORKFLOWS_JS: &str = include_str!("static/workflows.js");
const MCP_JS: &str = include_str!("static/mcp.js");
const PERMISSIONS_JS: &str = include_str!("static/permissions.js");
const METADATA_JS: &str = include_str!("static/metadata.js");
const METADATA_FORMAT_JS: &str = include_str!("static/metadata_format.js");
const STYLE_CSS: &str = include_str!("static/style.css");
const BASE_CSS: &str = include_str!("static/styles/base.css");
const LAYOUT_CSS: &str = include_str!("static/styles/layout.css");
const FORMS_CSS: &str = include_str!("static/styles/forms.css");
const METADATA_CSS: &str = include_str!("static/styles/metadata.css");
const RESPONSIVE_CSS: &str = include_str!("static/styles/responsive.css");

pub const DEFAULT_PORT: u16 = 8787;

/// Everything the server reads and writes. Paths come from the caller (the CLI
/// builds them from the same functions it uses everywhere else), never from a
/// request.
#[derive(Clone)]
pub struct Config {
    pub agents: AgentStore,
    pub workflows: WorkflowStore,
    pub project_dir: PathBuf,
    pub home: Option<PathBuf>,
    pub port: u16,
    pub allow_remote: bool,
    pub token: Option<String>,
    /// Open the system browser after the server starts.
    pub open_browser: bool,
}

#[derive(Clone)]
pub(crate) struct AppState {
    pub(crate) config: Config,
}

/// The address the server binds to. Loopback unless remote access was
/// explicitly requested.
pub fn bind_addr(port: u16, allow_remote: bool) -> SocketAddr {
    let ip = if allow_remote {
        IpAddr::V4(Ipv4Addr::UNSPECIFIED)
    } else {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    };
    SocketAddr::new(ip, port)
}

/// Builds the complete router: static page plus `/api` with the token check.
pub fn router(config: Config) -> Router {
    let state = AppState {
        config: config.clone(),
    };
    let api = api::router().layer(middleware::from_fn_with_state(state.clone(), require_token));
    Router::new()
        .route("/", get(index))
        .route("/app.js", get(app_js))
        .route("/api.js", get(api_js))
        .route("/agents.js", get(agents_js))
        .route("/workflows.js", get(workflows_js))
        .route("/mcp.js", get(mcp_js))
        .route("/permissions.js", get(permissions_js))
        .route("/metadata.js", get(metadata_js))
        .route("/metadata_format.js", get(metadata_format_js))
        .route("/style.css", get(style_css))
        .route("/styles/base.css", get(base_css))
        .route("/styles/layout.css", get(layout_css))
        .route("/styles/forms.css", get(forms_css))
        .route("/styles/metadata.css", get(metadata_css))
        .route("/styles/responsive.css", get(responsive_css))
        .nest("/api", api)
        .with_state(state)
}

async fn index() -> impl IntoResponse {
    Html(INDEX_HTML)
}

async fn app_js() -> impl IntoResponse {
    javascript(APP_JS)
}

async fn api_js() -> impl IntoResponse {
    javascript(API_JS)
}

async fn agents_js() -> impl IntoResponse {
    javascript(AGENTS_JS)
}

async fn workflows_js() -> impl IntoResponse {
    javascript(WORKFLOWS_JS)
}

async fn mcp_js() -> impl IntoResponse {
    javascript(MCP_JS)
}

async fn permissions_js() -> impl IntoResponse {
    javascript(PERMISSIONS_JS)
}

async fn metadata_js() -> impl IntoResponse {
    javascript(METADATA_JS)
}

async fn metadata_format_js() -> impl IntoResponse {
    javascript(METADATA_FORMAT_JS)
}

fn javascript(contents: &'static str) -> impl IntoResponse {
    (
        [(axum::http::header::CONTENT_TYPE, "application/javascript")],
        contents,
    )
}

async fn style_css() -> impl IntoResponse {
    css(STYLE_CSS)
}

async fn base_css() -> impl IntoResponse {
    css(BASE_CSS)
}

async fn layout_css() -> impl IntoResponse {
    css(LAYOUT_CSS)
}

async fn forms_css() -> impl IntoResponse {
    css(FORMS_CSS)
}

async fn metadata_css() -> impl IntoResponse {
    css(METADATA_CSS)
}

async fn responsive_css() -> impl IntoResponse {
    css(RESPONSIVE_CSS)
}

fn css(contents: &'static str) -> impl IntoResponse {
    ([(axum::http::header::CONTENT_TYPE, "text/css")], contents)
}

/// Checks `HARNESS_WEB_TOKEN` on every `/api` request. Both the bare token and
/// `Bearer <token>` are accepted.
async fn require_token(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let Some(token) = state.config.token.as_deref().filter(|t| !t.is_empty()) else {
        return next.run(request).await;
    };
    let supplied = request
        .headers()
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    let allowed = supplied.is_some_and(|value| {
        value == token
            || value
                .strip_prefix("Bearer ")
                .is_some_and(|rest| rest == token)
    });
    if allowed {
        next.run(request).await
    } else {
        (StatusCode::UNAUTHORIZED, axum::Json(serde_json::json!({
            "error": "unauthorized",
            "detail": "missing or wrong token; set the Authorization header to the value of HARNESS_WEB_TOKEN"
        })))
        .into_response()
    }
}

/// Starts the server and runs until Ctrl-C. Prints the URL and, when configured,
/// opens the system browser. Nothing is written to the database on stop.
pub async fn run(config: Config) -> Result<(), std::io::Error> {
    let addr = bind_addr(config.port, config.allow_remote);
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let local = listener.local_addr()?;
    let display_host = if config.allow_remote {
        "0.0.0.0"
    } else {
        "127.0.0.1"
    };
    let url = format!("http://{}:{}", display_host, local.port());
    println!("web dashboard: {url}");
    if config.open_browser {
        open_browser(&url);
    }
    axum::serve(listener, router(config))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
}

/// Best-effort browser launch. No shell is involved, and a missing launcher is
/// not an error: the printed URL is enough.
fn open_browser(url: &str) {
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = std::process::Command::new("open");
        command.arg(url);
        command
    };
    #[cfg(not(target_os = "macos"))]
    let mut command = {
        let mut command = std::process::Command::new("xdg-open");
        command.arg(url);
        command
    };
    let _ = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

/// Errors returned by every API handler as `{ "error": "...", "detail": "..." }`.
#[derive(Debug)]
pub(crate) struct ApiError {
    pub(crate) status: StatusCode,
    pub(crate) error: &'static str,
    pub(crate) detail: String,
}

impl ApiError {
    pub(crate) fn bad_request(detail: impl ToString) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            error: "bad request",
            detail: detail.to_string(),
        }
    }

    pub(crate) fn not_found(detail: impl ToString) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            error: "not found",
            detail: detail.to_string(),
        }
    }

    pub(crate) fn internal(detail: impl ToString) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            error: "internal error",
            detail: detail.to_string(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            axum::Json(serde_json::json!({
                "error": self.error,
                "detail": self.detail,
            })),
        )
            .into_response()
    }
}
