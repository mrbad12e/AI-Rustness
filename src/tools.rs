use crate::sandbox::run_command;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::sync::OnceLock;

/// Description of a tool that can be registered with a dispatcher.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSpec {
	pub name: &'static str,
	pub description: &'static str,
	/// JSON Schema describing the tool's arguments.
	pub parameters: Value,
}

/// Tool definitions for read/replace/write and process execution operations.
/// Implementations should enforce appropriate path and execution restrictions.
pub fn tools() -> &'static [ToolSpec] {
	static TOOLS: OnceLock<Vec<ToolSpec>> = OnceLock::new();
	TOOLS.get_or_init(|| {
		vec![
			ToolSpec {
				name: "read_file",
				description: "Read a UTF-8 text file.",
				parameters: json!({"type":"object","properties":{"path":{"type":"string"}},"required":["path"],"additionalProperties":false}),
			},
			ToolSpec {
				name: "str_replace",
				description: "Replace one exact, unique string in a UTF-8 text file.",
				parameters: json!({"type":"object","properties":{"path":{"type":"string"},"old_str":{"type":"string"},"new_str":{"type":"string"}},"required":["path","old_str","new_str"],"additionalProperties":false}),
			},
			ToolSpec {
				name: "bash",
				description: "Run a shell command in the configured working directory.",
				parameters: json!({"type":"object","properties":{"command":{"type":"string"}},"required":["command"],"additionalProperties":false}),
			},
			ToolSpec {
				name: "write_file",
				description: "Write UTF-8 text to a file, creating or replacing it.",
				parameters: json!({"type":"object","properties":{"path":{"type":"string"},"content":{"type":"string"}},"required":["path","content"],"additionalProperties":false}),
			},
			ToolSpec {
				name: "execute",
				description: "Run a program with arguments in the configured working directory.",
				parameters: json!({"type":"object","properties":{"program":{"type":"string"},"args":{"type":"array","items":{"type":"string"}}},"required":["program","args"],"additionalProperties":false}),
			},
		]
	})
}

/// Backwards-compatible alias for callers that referenced `TOOLS` directly.
pub const TOOLS: &[ToolSpec] = &[];

/// Execute a registered tool by name with JSON arguments, returning a string result.
pub fn execute_tool(name: &str, args: &Value) -> Result<String, String> {
	match name {
		"read_file" => {
			let path = args
				.get("path")
				.and_then(Value::as_str)
				.ok_or("read_file: missing 'path' argument")?;
			read_file(path)
		}
		"str_replace" => {
			let path = args
				.get("path")
				.and_then(Value::as_str)
				.ok_or("str_replace: missing 'path' argument")?;
			let old_str = args
				.get("old_str")
				.and_then(Value::as_str)
				.ok_or("str_replace: missing 'old_str' argument")?;
			let new_str = args
				.get("new_str")
				.and_then(Value::as_str)
				.ok_or("str_replace: missing 'new_str' argument")?;
			str_replace(path, old_str, new_str)
		}
		"write_file" => {
			let path = args
				.get("path")
				.and_then(Value::as_str)
				.ok_or("write_file: missing 'path' argument")?;
			let content = args
				.get("content")
				.and_then(Value::as_str)
				.ok_or("write_file: missing 'content' argument")?;
			write_file(path, content)
		}
		"bash" => {
			let command = args
				.get("command")
				.and_then(Value::as_str)
				.ok_or("bash: missing 'command' argument")?;
			run_command("bash", &["-c", command]).map_err(|e| e.to_string())
		}
		"execute" => {
			let program = args
				.get("program")
				.and_then(Value::as_str)
				.ok_or("execute: missing 'program' argument")?;
			let tool_args = args
				.get("args")
				.and_then(Value::as_array)
				.ok_or("execute: missing 'args' array argument")?;
			let args: Vec<&str> = tool_args.iter().filter_map(|v| v.as_str()).collect();
			run_command(program, &args).map_err(|e| e.to_string())
		}
		_ => Err(format!("unknown tool: {}", name)),
	}
}

fn read_file(path: &str) -> Result<String, String> {
	fs::read_to_string(path).map_err(|e| format!("read_file({}): {}", path, e))
}

fn str_replace(path: &str, old_str: &str, new_str: &str) -> Result<String, String> {
	let content = fs::read_to_string(path).map_err(|e| format!("str_replace read({}): {}", path, e))?;
	let count = content.match_indices(old_str).count();
	if count != 1 {
		return Err(format!(
			"str_replace({}): expected exactly one occurrence of old_str, found {}",
			path, count
		));
	}
	let replaced = content.replace(old_str, new_str);
	fs::write(path, &replaced).map_err(|e| format!("str_replace write({}): {}", path, e))?;
	Ok(format!("Replaced {} occurrence(s) in {}", count, path))
}

fn write_file(path: &str, content: &str) -> Result<String, String> {
	fs::write(path, content).map_err(|e| format!("write_file({}): {}", path, e))?;
	Ok(format!("Wrote {} bytes to {}", content.len(), path))
}
