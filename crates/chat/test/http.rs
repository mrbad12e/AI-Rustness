//! The `User-Agent` resolution behind `chat::http`.
//!
//! Pinned because the failure it prevents is invisible: a configured identity that
//! silently lost is a `403 client_not_allowed` from the very gateway the user just
//! configured for it.

use super::http::{DEFAULT_USER_AGENT, resolve};

/// The three sources in precedence order.
#[test]
fn user_agent_resolution_prefers_env_then_falls_back_to_the_harness_name() {
    assert_eq!(resolve(Some("opencode/2.0.0")), "opencode/2.0.0");
    assert_eq!(resolve(Some("  pi/0.1.0  ")), "pi/0.1.0");
    // An empty or whitespace variable is "unset", not "send nothing": the header
    // a gateway reads must never be the empty string, which is what it already
    // refuses.
    assert_eq!(resolve(Some("")), DEFAULT_USER_AGENT);
    assert_eq!(resolve(Some("   ")), DEFAULT_USER_AGENT);
    assert_eq!(resolve(None), DEFAULT_USER_AGENT);
    assert!(DEFAULT_USER_AGENT.starts_with("my-rust-harness/"));
}
