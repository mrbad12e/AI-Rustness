//! The one place a `reqwest::Client` for a provider request is built.
//!
//! ## Why the identity is a setting and not a constant
//!
//! `reqwest` sends **no** `User-Agent` at all unless one is configured, and some
//! gateways in front of an OpenAI endpoint refuse a request that does not carry a
//! recognised one:
//!
//! ```text
//! 403 {"error":{"code":"client_not_allowed",
//!              "message":"本站 OpenAI 模型仅支持最新交互式官方编程客户端使用（…）"}}
//! ```
//!
//! That gate reads the header and nothing else — the same key and body answer
//! `200` with any admitted string and `403` with none — so a bare
//! `Client::new()` is read as "an unrecognised client" no matter how the request
//! is otherwise correct. Nothing in the request can prove otherwise, which is why
//! the fix is a configured identity rather than a header the harness can derive.
//!
//! The default names this harness. A provider that only admits a named client
//! needs `user_agent` in `.agents/config.toml`, or `HARNESS_USER_AGENT` for a
//! single run.
//!
//! ## Why one constructor
//!
//! Every provider-facing client comes from [`client`], so a turn, its `/models`
//! lookup, its compaction and `/doctor`'s probe cannot present different
//! identities to the same endpoint — which is exactly the shape of bug that has
//! one of them working and the next failing with the same key.

use std::sync::OnceLock;

/// Overrides the `User-Agent` for this process: `HARNESS_USER_AGENT=…`.
///
/// Read through [`user_agent`], so a run can present the identity a gateway
/// admits without editing a config file.
pub const USER_AGENT_ENV: &str = "HARNESS_USER_AGENT";

/// What the harness calls itself when nothing is configured.
///
/// Deliberately its own name rather than a copy of an admitted client's: a
/// gateway that gates on identity should be able to see what it is talking to.
pub const DEFAULT_USER_AGENT: &str = concat!("my-rust-harness/", env!("CARGO_PKG_VERSION"));

/// The identity installed from configuration at startup.
///
/// A `OnceLock` for the same reason `tools::set_knowledge_db` is one: the value is
/// a property of the process, and the first call wins, so one caller cannot
/// silently change the identity another already used.
static INSTALLED: OnceLock<String> = OnceLock::new();

/// Installs the configured identity. Returns whether this call set it.
///
/// A blank value is ignored: an empty `User-Agent` is worse than the default,
/// because it is what the unconfigured header already reads as.
pub fn set_user_agent(value: impl Into<String>) -> bool {
    let value = value.into();
    let value = value.trim();
    if value.is_empty() {
        return false;
    }
    INSTALLED.set(value.to_string()).is_ok()
}

/// The `User-Agent` this process sends: installed from config, else the
/// environment, else [`DEFAULT_USER_AGENT`].
pub fn user_agent() -> String {
    if let Some(installed) = INSTALLED.get() {
        return installed.clone();
    }
    resolve(std::env::var(USER_AGENT_ENV).ok().as_deref())
}

/// The resolution itself, kept pure so it is testable without touching the
/// process environment (a test that sets one would race every other test).
pub(crate) fn resolve(from_env: Option<&str>) -> String {
    match from_env.map(str::trim) {
        Some(value) if !value.is_empty() => value.to_string(),
        _ => DEFAULT_USER_AGENT.to_string(),
    }
}

/// A client for a provider request, carrying [`user_agent`].
///
/// A builder failure (a header value that cannot be encoded) falls back to a
/// plain client rather than refusing to start: an identity is a nicety next to
/// the turn that is about to run, and the request will report the gateway's own
/// answer either way.
pub fn client() -> reqwest::Client {
    match reqwest::Client::builder().user_agent(user_agent()).build() {
        Ok(client) => client,
        Err(_) => reqwest::Client::new(),
    }
}
