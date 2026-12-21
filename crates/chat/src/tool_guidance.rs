//! Request-only steering, built from the final offered list, not the persona.
use chat_protocol::{ChatMessage, Role};
use serde_json::Value;
use std::collections::HashSet;
use store::{EmbeddingKind, Store};

pub(crate) struct Guidance<'a> {
    names: HashSet<&'a str>,
    ready: Vec<&'static str>,
    suggested: HashSet<&'static str>,
    repeats: Repeats,
}

// Keep neither model arguments nor file contents. Exact matches deliberately
// prefer missing a paraphrase to grouping unrelated queries or adjacent pages.
#[derive(Default)]
struct Repeats {
    last: Option<u64>,
    count: u8,
}

impl Repeats {
    fn observe(&mut self, name: &str, args: &Value, body: Option<&str>) -> u8 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hash = DefaultHasher::new();
        (name, args, body).hash(&mut hash);
        let key = hash.finish();
        self.count = if self.last.replace(key) == Some(key) {
            self.count.saturating_add(1)
        } else {
            1
        };
        self.count
    }
}

impl<'a> Guidance<'a> {
    pub fn new(offered: &'a [tools::ToolSpec], store: &Store) -> Self {
        let names: HashSet<_> = offered.iter().map(|s| s.name.as_ref()).collect();
        let mut ready = Vec::new();
        if names.contains("semantic_search")
            && let Some(config) = tools::semantic_config()
        {
            let source = config.source();
            for kind in [
                EmbeddingKind::Note,
                EmbeddingKind::Memory,
                EmbeddingKind::Message,
            ] {
                if store.has_current_vector(kind, &source).unwrap_or(false) {
                    ready.push(kind.as_str());
                }
            }
        }
        Self {
            names,
            ready,
            suggested: HashSet::new(),
            repeats: Repeats::default(),
        }
    }

    pub fn prompt(&self, child: bool) -> String {
        let mut lines = Vec::new();
        let files: Vec<_> = [
            "read_file",
            "read_lines",
            "list_dir",
            "find_files",
            "grep",
            "str_replace",
            "write_file",
        ]
        .into_iter()
        .filter(|name| self.names.contains(name))
        .collect();
        if !files.is_empty() {
            lines.push(format!(
                "Prefer dedicated file tools over shell commands: {}.",
                files.join(", ")
            ));
        }
        for (name, trigger) in [
            ("recall", "when the user refers to earlier work"),
            (
                "note_search",
                if child {
                    "with scope:\"run\" before repeating a delegated investigation"
                } else {
                    "before re-investigating a non-obvious issue"
                },
            ),
            (
                "memory_search",
                "for full details of established decisions and constraints",
            ),
            (
                "note_add",
                "to share verified, reusable discoveries, not routine progress",
            ),
            ("todo_add", "to track multi-step work"),
        ] {
            if self.names.contains(name) {
                lines.push(format!("Use {name} {trigger}."));
            }
        }
        if !self.ready.is_empty() {
            lines.push(format!("If wording differs, try semantic_search for indexed knowledge (kind: {}), not source code or run-scoped searches.", self.ready.join(", ")));
        }
        if self.names.contains("bash") && self.names.contains("background_poll") {
            lines.push("For long jobs that can overlap other work, call bash with background:true. It returns a job id; check background_poll before reporting completion.".into());
        }
        if !child && self.names.contains("subagent") {
            lines.push("Use subagent for independent investigations; verify reports against current sources.".into());
        }
        if lines.is_empty() {
            return String::new();
        }
        format!(
            "\n\nTool selection (subject to permissions):\n{}",
            lines.join("\n")
        )
    }

    pub fn reset_streak(&mut self) {
        self.repeats = Repeats::default();
    }

    pub fn hint(
        &mut self,
        name: &str,
        args: &Value,
        result: Result<&str, &String>,
    ) -> Option<String> {
        let body = result.ok();
        let miss = body.is_some_and(|text| tools::empty_search(name, text));
        if miss && matches!(name, "grep" | "recall" | "memory_search" | "note_search") {
            if self.repeats.observe(name, args, None) == 3 && self.suggested.insert("repeat-search")
            {
                return Some(if name == "grep" {
                    "Three identical misses. Check the search root and glob, or simplify the pattern.".into()
                } else {
                    "Three identical misses. Try one distinctive term instead of the full phrase, keeping the same scope.".into()
                });
            }
        } else if matches!(name, "read_file" | "read_lines")
            && args["path"].is_string()
            && body.is_some_and(|text| text.len() >= 16 * 1024)
            && self.names.contains("read_lines")
        {
            if self.repeats.observe(name, args, body) == 2 && self.suggested.insert("repeat-read") {
                return Some("This large read repeated unchanged. Reuse the previous result or narrow read_lines with start and end.".into());
            }
        } else {
            self.repeats = Repeats::default();
        }
        if name == "semantic_search" {
            if let Some(&kind) = self
                .ready
                .iter()
                .find(|k| **k == args["kind"].as_str().unwrap_or("message"))
            {
                self.suggested.insert(kind);
            }
            return None;
        }
        if name == "bash"
            && result.is_err_and(|e| e.starts_with("command timed out after"))
            && self.names.contains("background_exec")
            && self.names.contains("background_poll")
            && self.suggested.insert("background")
        {
            return Some("Check for partial effects before retrying. For a safe long retry with other work pending, consider background_exec and background_poll.".into());
        }
        if !miss {
            return None;
        }
        let kind = match name {
            "recall" => "message",
            "memory_search" => "memory",
            "note_search" if args["scope"].as_str().unwrap_or("all") == "all" => "note",
            "grep" if self.names.contains("find_files") && self.suggested.insert("files") => {
                return Some(
                    "Try another identifier, or find_files if searching for a path.".into(),
                );
            }
            _ => return None,
        };
        (self.ready.contains(&kind) && self.suggested.insert(kind)).then(||
            format!("If wording may differ, try semantic_search with kind:\"{kind}\" and describe the concept."))
    }
}

// Dialect planning is synchronous and returns owned data. Swap only the system
// text, never clone image history or persist guidance into the next turn.
pub(crate) fn with_prompt<T>(
    history: &mut [ChatMessage],
    extra: &str,
    plan: impl FnOnce(&[ChatMessage]) -> T,
) -> T {
    let Some(system) = history
        .first_mut()
        .filter(|m| m.role == Role::SYSTEM && !extra.is_empty())
    else {
        return plan(history);
    };
    let original = system.content.take();
    system.content = Some(format!(
        "{}{extra}",
        original.as_deref().unwrap_or_default()
    ));
    let result = plan(history);
    history[0].content = original;
    result
}

#[cfg(test)]
#[path = "../test/tool_guidance.rs"]
mod tests;
