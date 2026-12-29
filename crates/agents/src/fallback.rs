//! Provider/model alternatives for an agent's own turns.

use serde::{Deserialize, Serialize};

/// A provider/model pair tried when the agent's primary target has a retryable failure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentFallback {
    pub provider: String,
    pub model: String,
}
