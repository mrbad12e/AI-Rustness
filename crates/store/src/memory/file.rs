use super::*;

/// A parsed memory file: the JSON header plus the Markdown body.
#[derive(Debug, Clone, PartialEq)]
pub struct MemoryFile {
    pub(super) header: Map<String, Value>,
    pub(super) body: String,
}

impl MemoryFile {
    fn new(header: Map<String, Value>, body: impl Into<String>) -> Self {
        Self {
            header,
            body: body.into(),
        }
    }

    /// The parsed form of a [`Memory`], ready to write.
    pub fn from_memory(memory: &Memory) -> Self {
        let mut header = Map::new();
        header.insert("version".to_string(), Value::from(FORMAT_VERSION));
        header.insert("id".to_string(), Value::from(memory.id.clone()));
        header.insert("kind".to_string(), Value::from(memory.kind.clone()));
        header.insert("scope".to_string(), Value::from(memory.scope.clone()));
        if !memory.project.is_empty() {
            header.insert("project".to_string(), Value::from(memory.project.clone()));
        }
        if !memory.subject.is_empty() {
            header.insert("subject".to_string(), Value::from(memory.subject.clone()));
        }
        if !memory.summary.is_empty() {
            header.insert("summary".to_string(), Value::from(memory.summary.clone()));
        }
        if !memory.merged_from.is_empty() {
            header.insert(
                "merged_from".to_string(),
                Value::String(memory.merged_from.join(", ")),
            );
        }
        if !memory.created_at.is_empty() {
            header.insert(
                "created_at".to_string(),
                Value::from(memory.created_at.clone()),
            );
        }
        // `updated_at` deliberately stays equal to `created_at` until the entry is
        // actually corrected, so a `git log`/`git diff` reader can tell them apart.
        if !memory.updated_at.is_empty() && memory.updated_at != memory.created_at {
            header.insert(
                "updated_at".to_string(),
                Value::from(memory.updated_at.clone()),
            );
        }
        if let Some(note) = &memory.source_note {
            header.insert("source_note".to_string(), Value::from(note.clone()));
        }
        Self::new(header, memory.body.clone())
    }

    fn string(&self, key: &str) -> String {
        self.header
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    }

    fn optional_string(&self, key: &str) -> Option<String> {
        self.header
            .get(key)
            .and_then(Value::as_str)
            .map(|value| value.to_string())
    }

    /// Preserve the doc on the converting method:
    /// Turn the parsed file into a [`Memory`]. `scope`/`project` are supplied by
    /// the caller from *where the file was found*, not from the header: a file in
    /// the global directory is global no matter what its header claims, so moving a
    /// file between the two directories changes its scope and cannot lie.
    ///
    /// Own keys this version does not recognise stay in `header` and survive
    /// [`MemoryStore::update`], which is why editing re-reads the file instead of
    /// re-serializing this struct: a hand-added `"ticket": "ABC-1"` must not vanish.
    pub fn to_memory(&self, scope: &str, project: &str, path: &Path) -> Memory {
        let created_at = self.string("created_at");
        let updated_at = match self.string("updated_at") {
            updated if updated.is_empty() => created_at.clone(),
            updated => updated,
        };
        Memory {
            id: match self.string("id") {
                id if id.is_empty() => derive_id(&self.body),
                id => id,
            },
            scope: scope.to_string(),
            project: if scope == "project" {
                project.to_string()
            } else {
                String::new()
            },
            kind: match self.string("kind") {
                kind if kind.is_empty() => "fact".to_string(),
                kind => kind,
            },
            body: self.body.trim().to_string(),
            subject: self.string("subject"),
            summary: self.string("summary"),
            // `merged_from` is written as a comma-separated list rather than a JSON
            // array: the front matter is a flat `key: value` subset, and a bare
            // `[a, b]` would be read back as an array by `front_matter_scalar`,
            // which stores a `Value` the rest of this module does not expect here.
            merged_from: self
                .string("merged_from")
                .split(',')
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_string)
                .collect(),
            source_note: self.optional_string("source_note"),
            created_at,
            updated_at,
            path: path.to_string_lossy().to_string(),
        }
    }

    /// Serialize back to the on-disk form: YAML front matter, blank line, body.
    ///
    /// Front matter rather than a JSON header because the file is a Markdown
    /// document the user reads and edits: `---` fences render as a table in most
    /// editors, a diff shows the sentence that changed, and the fact is not
    /// wrapped in punctuation. It is still machine-readable, which the id, kind,
    /// and timestamps have to be — see [`MemoryFile::parse`].
    pub fn write(&self) -> String {
        let mut out = String::from("---\n");
        for (key, value) in &self.header {
            if let Some(text) = front_matter_value(value) {
                out.push_str(&format!("{key}: {text}\n"));
            }
        }
        out.push_str("---\n\n");
        out.push_str(self.body.trim_end());
        out.push('\n');
        out
    }

    /// Parse the on-disk form.
    ///
    /// Three shapes are accepted, because all three occur in a directory the user
    /// owns:
    ///
    /// * YAML front matter — what [`MemoryFile::write`] emits;
    /// * a JSON header — every file written before the front-matter change;
    /// * no header at all, just Markdown — a file the user wrote by hand. The
    ///   kind/timestamps default and the id is derived from the body.
    pub fn parse(text: &str) -> Result<Self> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let trimmed = text.trim_start();
        if let Some((header, body)) = parse_front_matter(trimmed) {
            return Ok(Self::new(header, body));
        }
        if !trimmed.starts_with('{') {
            return Ok(Self::new(Map::new(), text.to_string()));
        }
        // The header ends at the matching closing brace at the start of a line;
        // scanning for the first `}` would break on a JSON string containing one.
        let close = header_end(trimmed)
            .ok_or_else(|| anyhow::anyhow!("no closing '}}' for the JSON header"))?;
        let header: Map<String, Value> =
            serde_json::from_str(&trimmed[..=close]).context("parsing the JSON header")?;
        Ok(Self::new(header, trimmed[close + 1..].to_string()))
    }
}

/// One front-matter value, rendered the way YAML reads it back.
///
/// Everything this module writes is a string, a number, or a bool, so the only
/// interesting case is a string that would be misread as another type: an id or
/// timestamp is emitted bare because it is unambiguous, while a body-ish value
/// that could look like a number gets quoted. Multi-line values are folded onto
/// one line, because the header is metadata and a fact belongs in the body.
pub(super) fn front_matter_value(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::Bool(flag) => Some(flag.to_string()),
        Value::Number(number) => Some(number.to_string()),
        Value::String(text) => {
            // Collapse newlines: a header line is one line by definition, and an
            // embedded newline would be an injection point for a hand-crafted body.
            let text = text.replace(['\n', '\r'], " ");
            Some(front_matter_string(&text))
        }
        // Arrays/objects are the user's own additions; keep them as JSON on one
        // line rather than inventing a YAML flow style for every shape.
        other => serde_json::to_string(other).ok(),
    }
}

/// A YAML scalar for `text`, quoted only when leaving it bare would change its type.
pub(super) fn front_matter_string(text: &str) -> String {
    let needs_quotes = text.is_empty()
        || text
            .chars()
            .any(|c| matches!(c, ':' | '#' | '\'' | '"' | '{' | '}' | '[' | ']' | ',' | '&' | '*' | '!' | '|' | '>' | '%' | '@' | '`'))
        || text.trim() != text
        // A bare value YAML would read as a bool, null, or number.
        || matches!(
            text.to_ascii_lowercase().as_str(),
            "true" | "false" | "yes" | "no" | "on" | "off" | "null" | "~"
        )
        || text.parse::<f64>().is_ok();
    if !needs_quotes {
        return text.to_string();
    }
    // Single quotes: YAML only needs `''` escaped inside them, and timestamps and
    // paths (the common quoted cases) contain no single quotes at all.
    format!("'{}'", text.replace('\'', "''"))
}

/// Parse YAML front matter at the top of `text`.
///
/// Returns `None` when the document does not start with a `---` fence, and
/// `Some((header, body))` otherwise. Only the flat `key: value` subset this module
/// writes is understood; an unparseable line is skipped rather than failing the
/// whole file, matching [`MemoryStore::all`]'s "one bad entry must not cost the
/// user their other memories".
///
/// The same shape as the `SKILL.md` front matter parser in `crates/commands`, which
/// is the format the rest of the harness already uses for Markdown metadata — and
/// no YAML dependency is pulled in for it.
pub(super) fn parse_front_matter(text: &str) -> Option<(Map<String, Value>, String)> {
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some("---") {
        return None;
    }
    let mut header = Map::new();
    let mut consumed = text.lines().next().map(str::len).unwrap_or(0);
    let mut closed = false;
    for line in lines {
        let trimmed = line.trim();
        // Advance past this line, keeping the byte offset for the body slice.
        consumed += line.len() + 1;
        if trimmed == "---" {
            closed = true;
            break;
        }
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, value)) = trimmed.split_once(':') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        header.insert(key.to_string(), front_matter_scalar(value.trim()));
    }
    if !closed {
        // An unterminated fence is not front matter; treat it as body text so the
        // fact is still injected instead of disappearing into a broken header.
        return None;
    }
    Some((header, text[consumed.min(text.len())..].to_string()))
}

/// One front-matter value as a [`Value`], reversing [`front_matter_string`].
pub(super) fn front_matter_scalar(raw: &str) -> Value {
    let raw = raw.trim();
    if raw.is_empty() {
        return Value::String(String::new());
    }
    if let Some(inner) = raw
        .strip_prefix('\'')
        .and_then(|rest| rest.strip_suffix('\''))
    {
        return Value::String(inner.replace("''", "'"));
    }
    if let Some(inner) = raw
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
    {
        return Value::String(inner.replace("\\\"", "\""));
    }
    // A bare `[...]`/`{...}` is what `front_matter_value` emits for the shapes it
    // does not model natively.
    if (raw.starts_with('[') && raw.ends_with(']')) || (raw.starts_with('{') && raw.ends_with('}'))
    {
        if let Ok(value) = serde_json::from_str::<Value>(raw) {
            return value;
        }
    }
    match raw.to_ascii_lowercase().as_str() {
        "true" => return Value::Bool(true),
        "false" => return Value::Bool(false),
        "null" | "~" => return Value::Null,
        _ => {}
    }
    if let Ok(number) = raw.parse::<i64>() {
        return Value::from(number);
    }
    Value::String(raw.to_string())
}

/// Byte offset of the `}` that closes the header object.
pub(super) fn header_end(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (index, byte) in bytes.iter().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if *byte == b'\\' {
                escaped = true;
            } else if *byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' => depth += 1,
            b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}
