/// Description of a tool that can be registered with a dispatcher.
#[derive(Debug, Clone, Copy)]
pub struct ToolSpec {
	pub name: &'static str,
	pub description: &'static str,
	/// JSON Schema describing the tool's arguments.
	pub parameters: &'static str,
}

/// Tool definitions for read/replace/write and process execution operations.
/// Implementations should enforce appropriate path and execution restrictions.
pub const TOOLS: &[ToolSpec] = &[
	ToolSpec {
		name: "read_file",
		description: "Read a UTF-8 text file.",
		parameters: r#"{"type":"object","properties":{"path":{"type":"string"}},"required":["path"],"additionalProperties":false}"#,
	},
	ToolSpec {
		name: "str_replace",
		description: "Replace one exact, unique string in a UTF-8 text file.",
		parameters: r#"{"type":"object","properties":{"path":{"type":"string"},"old_str":{"type":"string"},"new_str":{"type":"string"}},"required":["path","old_str","new_str"],"additionalProperties":false}"#,
	},
	ToolSpec {
		name: "bash",
		description: "Run a shell command in the configured working directory.",
		parameters: r#"{"type":"object","properties":{"command":{"type":"string"}},"required":["command"],"additionalProperties":false}"#,
	},
	ToolSpec {
		name: "write_file",
		description: "Write UTF-8 text to a file, creating or replacing it.",
		parameters: r#"{"type":"object","properties":{"path":{"type":"string"},"content":{"type":"string"}},"required":["path","content"],"additionalProperties":false}"#,
	},
	ToolSpec {
		name: "execute",
		description: "Run a program with arguments in the configured working directory.",
		parameters: r#"{"type":"object","properties":{"program":{"type":"string"},"args":{"type":"array","items":{"type":"string"}}},"required":["program","args"],"additionalProperties":false}"#,
	},
];
