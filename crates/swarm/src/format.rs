//! The machine-readable shape of a plan reply, and the lenient reader for it.
//!
//! The schema and [`crate::plan::ProposedPlan`] must agree, and a test pins that they
//! do: a schema is a *request* to the provider, and serde is the thing that decides
//! what the coordinator actually accepts, so the two drifting apart would mean a
//! provider satisfying the schema while the parser refuses the reply.
//!
//! The format is [`ResponseFormat::lenient`] rather than strict: strict mode requires
//! every property to be in `required`, which a task with optional fields cannot
//! satisfy, and a lenient reply is still parsed strictly afterwards — the schema
//! guides, the parser decides.

use chat_protocol::ResponseFormat;
use serde_json::json;

/// The name a provider sees; `[a-zA-Z0-9_-]` only, which this is.
const FORMAT_NAME: &str = "swarm_plan";

/// The schema a plan reply is asked to follow.
pub fn plan_format() -> ResponseFormat {
    let task = json!({
        "type": "object",
        "properties": {
            "title": {"type": "string"},
            "brief": {"type": "string"},
            "role": {"type": "string"},
            "agent": {"type": "string"},
            "provider": {"type": "string"},
            "model": {"type": "string"},
            "depends_on": {"type": "array", "items": {"type": "integer"}},
            "workspace_mode": {"type": "string", "enum": ["shared_readonly"]},
            "capability_profile": {
                "type": "string",
                "enum": ["repo_readonly", "repo_write", "web_readonly", "none"]
            },
            "write_scopes": {"type": "array", "items": {"type": "string"}},
            "exclusive": {"type": "boolean"},
            "workspace": {"type": "string"},
            "acceptance": {"type": "array", "items": {"type": "string"}},
            "budget": {
                "type": "object",
                "properties": {
                    "requests": {"type": "integer"},
                    "tool_calls": {"type": "integer"},
                    "wall_seconds": {"type": "integer"}
                }
            }
        },
        "required": ["title", "brief", "acceptance"]
    });
    ResponseFormat::lenient(
        FORMAT_NAME,
        json!({
            "type": "object",
            "properties": {"tasks": {"type": "array", "items": task}},
            "required": ["tasks"]
        }),
    )
}

/// The plan-shaped JSON object inside a reply, or `None` if there is not one.
///
/// A provider that ignores the response format answers in prose, and even one that
/// honours it may fence the object. Looking for the outermost braces is what makes a
/// fenced or prefaced reply still usable — the alternative is spending one of the
/// run's few plan rounds on a formatting complaint. The bytes between are then handed
/// to serde, which is still free to refuse them: this finds a candidate, it does not
/// accept one.
pub fn extract_json(reply: &str) -> Option<&str> {
    let trimmed = reply.trim();
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    if end <= start {
        return None;
    }
    Some(&trimmed[start..=end])
}
