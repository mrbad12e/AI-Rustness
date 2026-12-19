//! Pure conversions: server+tool -> `mcp__` alias, MCP tool -> `tools::ToolSpec`,
//! and `CallToolResult` -> clipped `String`. No I/O here.

use serde_json::Value;
use tools::{ToolSpec, clip_tool_output};

/// One content block from an MCP `tools/call` result.
///
/// The wire format is internally tagged: `{"type":"text","text":"..."}`. The
/// unit tests construct these values directly, so a missing `tag` here only
/// fails against a real server — which is what the ignored e2e test is for.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    Image {
        data: String,
        #[serde(default, rename = "mimeType")]
        mime_type: Option<String>,
    },
    Audio {
        data: String,
        #[serde(default, rename = "mimeType")]
        mime_type: Option<String>,
    },
    Resource {
        resource: serde_json::Value,
    },
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct CallToolResult {
    #[serde(default)]
    pub content: Vec<ContentBlock>,
    #[serde(default)]
    #[serde(rename = "structuredContent")]
    pub structured_content: Option<Value>,
    #[serde(default)]
    #[serde(rename = "isError")]
    pub is_error: bool,
}

/// Derive the local-only alias `mcp__{server}__{tool}` with each part mapped
/// byte-wise to [a-z0-9_] (ascii lowercase, everything else incl. `.` and `-`
/// -> `_`). If the whole alias exceeds 64 chars, truncate the base prefix to
/// 57 chars then append `_` + 6 lowercase hex of fnv1a_32 over
/// `format!("{server}\0{tool}")`.
pub fn alias(server: &str, tool: &str) -> String {
    let s = sanitize(server);
    let t = sanitize(tool);
    let base = format!("mcp__{s}__{t}");
    if base.len() <= 64 {
        return base;
    }
    let hash = fnv1a_32(format!("{server}\0{tool}").as_bytes()) & 0x00ff_ffff;
    let prefix = &base[..57];
    format!("{prefix}_{hash:06x}")
}

/// Map every byte to [a-z0-9_]: ascii lowercase, anything else (including `.`
/// and `-`) -> `_`.
///
/// Public because dispatch has to compare the sanitized spelling a manifest's
/// name takes in an alias (`ki-cad` becomes `ki_cad`) with the prefix the model
/// calls, and duplicating the mapping is how the two would drift apart.
pub fn sanitized(s: &str) -> String {
    sanitize(s)
}

fn sanitize(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' => (b + 32) as char,
            b'a'..=b'z' | b'0'..=b'9' | b'_' => b as char,
            _ => '_',
        })
        .collect()
}

/// FNV-1a 32-bit hash.
fn fnv1a_32(mut data: &[u8]) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    while let Some((first, rest)) = data.split_first() {
        hash ^= *first as u32;
        hash = hash.wrapping_mul(0x0100_0193);
        data = rest;
    }
    hash
}

/// Not used for dispatch (the registry is the authority) — kept only if a test
/// needs it. Returns `None` unless the alias matches `mcp__{server}__{tool}`
/// exactly.
pub fn split_alias(alias: &str) -> Option<(&str, &str)> {
    let rest = alias.strip_prefix("mcp__")?;
    let parts: Vec<&str> = rest.split("__").collect();
    if parts.len() != 2 {
        return None;
    }
    Some((parts[0], parts[1]))
}

/// Build a `tools::ToolSpec` from an MCP `tools/list` entry.
pub fn tool_spec(server: &str, tool: &McpTool) -> ToolSpec {
    ToolSpec::owned(
        alias(server, &tool.name),
        tool.description.clone().unwrap_or_default(),
        tool.input_schema.clone().unwrap_or_else(
            || serde_json::json!({"type":"object","properties":{},"additionalProperties":false}),
        ),
    )
}

/// One MCP `tools/list` entry.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct McpTool {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(rename = "inputSchema")]
    #[serde(default)]
    pub input_schema: Option<Value>,
}

/// One MCP `tools/list` page: tools plus optional `nextCursor` for pagination.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct McpToolsList {
    pub tools: Vec<McpTool>,
    #[serde(rename = "nextCursor")]
    #[serde(default)]
    pub next_cursor: Option<String>,
}

/// Convert an MCP `tools/call` result into the text the model sees: text blocks
/// joined with "\n", image/audio/resource blocks as placeholders, optional
/// structuredContent pretty-printed, and `isError:true` mapped to an `Err`.
/// Clipped by `tools::clip_tool_output` on both Ok and Err paths (40k cap).
pub fn call_result_text(result: &CallToolResult) -> Result<String, String> {
    let mut parts: Vec<String> = Vec::new();
    for block in &result.content {
        match block {
            ContentBlock::Text { text } => parts.push(text.clone()),
            ContentBlock::Image { data, mime_type } => parts.push(format!(
                "[image {} {} kB]",
                mime_type.as_deref().unwrap_or("?"),
                data.len() / 1024
            )),
            ContentBlock::Audio { data, mime_type } => parts.push(format!(
                "[audio {} {} kB]",
                mime_type.as_deref().unwrap_or("?"),
                data.len() / 1024
            )),
            ContentBlock::Resource { resource } => parts.push(format!(
                "[resource {}]",
                serde_json::to_string(resource).unwrap_or_default()
            )),
        }
    }
    if let Some(sc) = &result.structured_content {
        parts.push(serde_json::to_string_pretty(sc).unwrap_or_default());
    }
    let text = parts.join("\n");
    if result.is_error {
        Err(clip_tool_output(text))
    } else {
        Ok(clip_tool_output(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alias_derives_mcp_double_underscore_form() {
        assert_eq!(
            alias("filesystem", "read_file"),
            "mcp__filesystem__read_file"
        );
    }

    #[test]
    fn alias_dot_becomes_underscore() {
        assert_eq!(alias("my.server", "read.file"), "mcp__my_server__read_file");
    }

    #[test]
    fn alias_case_changes_hash() {
        // Short names don't trigger the hash path, so they collapse identically.
        assert_eq!(alias("Server", "Tool"), alias("server", "tool"));
        // Long names trigger the hash suffix; different original case -> different hash.
        let a = alias(&"S".repeat(40), &"T".repeat(40));
        let b = alias(&"s".repeat(40), &"t".repeat(40));
        assert_ne!(a, b);
        assert_eq!(a.len(), 64);
        assert_eq!(b.len(), 64);
        assert_eq!(alias("Server", "Tool"), alias("Server", "Tool")); // stable across calls
    }

    #[test]
    fn alias_over_64_chars_is_capped_at_exactly_64() {
        let server = "a".repeat(40);
        let tool = "b".repeat(40);
        let a = alias(&server, &tool);
        assert_eq!(a.len(), 64);
        assert!(a.starts_with("mcp__"));
    }

    #[test]
    fn alias_collision_pairs_get_different_hashes() {
        let s1 = "a".repeat(40);
        let t1 = "b".repeat(40);
        let s2 = "c".repeat(40);
        let t2 = "d".repeat(40);
        let a1 = alias(&s1, &t1);
        let a2 = alias(&s2, &t2);
        assert_ne!(a1, a2);
        assert_eq!(a1.len(), 64);
        assert_eq!(a2.len(), 64);
    }

    #[test]
    fn call_result_text_text_only() {
        let result = CallToolResult {
            content: vec![ContentBlock::Text {
                text: "hello".to_string(),
            }],
            structured_content: None,
            is_error: false,
        };
        assert_eq!(call_result_text(&result).unwrap(), "hello");
    }

    #[test]
    fn call_result_text_is_error() {
        let result = CallToolResult {
            content: vec![ContentBlock::Text {
                text: "boom".to_string(),
            }],
            structured_content: None,
            is_error: true,
        };
        assert_eq!(call_result_text(&result).unwrap_err(), "boom");
    }

    #[test]
    fn call_result_parses_the_real_wire_shape() {
        // The MCP wire format is internally tagged (`type`) and uses camelCase
        // for `mimeType`/`isError`/`structuredContent`. The hand-built values
        // above cannot catch a serde attribute mistake; this does.
        let value = serde_json::json!({
            "content": [
                {"type": "text", "text": "hello"},
                {"type": "image", "data": "abcd", "mimeType": "image/png"},
                {"type": "resource", "resource": {"uri": "file:///x"}}
            ],
            "structuredContent": {"ok": true},
            "isError": true
        });
        let result: CallToolResult = serde_json::from_value(value).expect("wire shape");
        assert!(result.is_error);
        assert_eq!(result.structured_content.as_ref().unwrap()["ok"], true);
        assert!(matches!(&result.content[0], ContentBlock::Text { text } if text == "hello"));
        match &result.content[1] {
            ContentBlock::Image { mime_type, .. } => {
                assert_eq!(mime_type.as_deref(), Some("image/png"));
            }
            other => panic!("expected an image block, got {other:?}"),
        }
        assert!(matches!(&result.content[2], ContentBlock::Resource { .. }));
        // `isError: true` must reach the caller as an Err, or the model sees a
        // failed tool as a success.
        assert!(call_result_text(&result).is_err());
    }

    #[test]
    fn call_result_text_oversized_is_clipped() {
        let big = "x".repeat(50_000);
        let result = CallToolResult {
            content: vec![ContentBlock::Text { text: big.clone() }],
            structured_content: None,
            is_error: false,
        };
        let out = call_result_text(&result).unwrap();
        assert!(out.len() <= 40_000 + 200, "clipped to 40k cap, got {out:?}");
        assert!(out.contains("[tool output truncated"));
    }
}
