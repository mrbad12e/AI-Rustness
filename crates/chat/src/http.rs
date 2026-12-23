//! The one place a `reqwest::Client` for a provider request is built.
//!
//! `reqwest` sends no `User-Agent` unless one is configured, and some gateways in
//! front of an OpenAI endpoint answer `403 client_not_allowed` to a request that
//! does not carry an admitted one — they read the header and nothing else. So the
//! identity is configuration (`user_agent` in `.agents/config.toml`, or
//! `HARNESS_USER_AGENT` for one run), not something the harness can derive.
//!
//! Every provider-facing client comes from [`client`], so a turn, its `/models`
//! lookup, its compaction and `/doctor`'s probe cannot present different
//! identities to the same endpoint.

use std::sync::OnceLock;

/// Overrides the `User-Agent` for this process: `HARNESS_USER_AGENT=…`.
pub const USER_AGENT_ENV: &str = "HARNESS_USER_AGENT";

/// What the harness calls itself when nothing is configured.
pub const DEFAULT_USER_AGENT: &str = concat!("my-rust-harness/", env!("CARGO_PKG_VERSION"));

/// The identity installed from configuration at startup; the first call wins.
static INSTALLED: OnceLock<String> = OnceLock::new();

/// Installs the configured identity. Returns whether this call set it.
///
/// A blank value is ignored: it reads exactly like the absent header.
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

/// The resolution itself, kept pure so a test need not touch the process
/// environment (setting one would race every other test).
pub(crate) fn resolve(from_env: Option<&str>) -> String {
    match from_env.map(str::trim) {
        Some(value) if !value.is_empty() => value.to_string(),
        _ => DEFAULT_USER_AGENT.to_string(),
    }
}

/// A client for a provider request, carrying [`user_agent`].
///
/// A builder failure falls back to a plain client rather than refusing to start.
pub fn client() -> reqwest::Client {
    match reqwest::Client::builder().user_agent(user_agent()).build() {
        Ok(client) => client,
        Err(_) => reqwest::Client::new(),
    }
}
