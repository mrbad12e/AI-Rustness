//! The per-task budget a proposal may ask for.

use serde::Deserialize;

/// What one worker attempt may spend.
///
/// Every field has a per-field default, so a proposal that names only the one bound
/// it cares about does not silently zero the others — a zeroed `wall_seconds` would
/// read as "no time allowed" rather than "the default". A proposal that explicitly
/// sends `requests: 0` is refused by [`crate::validate`] instead of being quietly
/// replaced by the default, because a zero-request task is a task that cannot do
/// anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Budget {
    /// Model requests this attempt may make.
    #[serde(default = "Budget::default_requests")]
    pub requests: u32,
    /// Tool calls this attempt may make.
    #[serde(default = "Budget::default_tool_calls")]
    pub tool_calls: u32,
    /// Wall-clock seconds this attempt may take.
    #[serde(default = "Budget::default_wall_seconds")]
    pub wall_seconds: u32,
}

impl Budget {
    const fn default_requests() -> u32 {
        12
    }

    const fn default_tool_calls() -> u32 {
        40
    }

    const fn default_wall_seconds() -> u32 {
        900
    }
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            requests: Self::default_requests(),
            tool_calls: Self::default_tool_calls(),
            wall_seconds: Self::default_wall_seconds(),
        }
    }
}

impl std::fmt::Display for Budget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} request(s), {} tool call(s), {}s",
            self.requests, self.tool_calls, self.wall_seconds
        )
    }
}
