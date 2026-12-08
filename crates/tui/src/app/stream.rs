use super::*;

impl App {
    pub fn push(&mut self, role: Role, text: impl Into<String>) {
        self.push_entry(Entry::new(role, text));
    }

    pub(super) fn push_entry(&mut self, mut entry: Entry) {
        // A running child's output belongs to its own transcript, never to the
        // parent's; the parent already has the `subagent` tool call and result.
        let routed = self.route_child.is_some();
        entry.owner = if routed { None } else { self.current_owner.clone() };
        {
            let entries = self.target_entries();
            entries.push(entry);
            if entries.len() > MAX_ENTRIES {
                let overflow = entries.len() - MAX_ENTRIES;
                entries.drain(..overflow);
            }
        }
        self.revision = self.revision.wrapping_add(1);
        if self.follow {
            self.scroll = 0;
        }
    }

    /// Pushes a compacted-context boundary entry at the end of the current
    /// transcript (the focused child's, or the session's own).
    ///
    /// The entry is collapsed by default: the renderer draws a single
    /// placeholder marker built from `CompactedSpan::rows` instead of the
    /// entry's text, and clicking the row (through the existing
    /// `Action::ToggleCollapse`) expands it to show `text` — the preformatted
    /// summary plus the raw folded rows. `text` must already contain everything
    /// the expanded view needs; `push_compacted` only stores it verbatim.
    pub fn push_compacted(&mut self, rows: usize, text: impl Into<String>) {
        let mut entry = Entry::new(Role::Info, text);
        entry.collapsed = true;
        entry.compacted = Some(CompactedSpan { rows });
        // Preformatted so the expanded view renders the raw transcript as-is,
        // without Markdown re-wrapping that would mangle the row prefixes.
        entry.blocks = markdown::preformatted(&entry.text);
        self.push_entry(entry);
    }

    /// Rewrites the compacted boundary at `index` after a newer compaction
    /// superseded it: the folded-row count drives the collapsed marker, and the
    /// text carries the new summary plus its span.
    ///
    /// The layout cache is keyed by width and the tool toggle only, so changing
    /// either field has to invalidate it explicitly.
    pub fn set_compacted(&mut self, index: usize, rows: usize, text: impl Into<String>) {
        let text = text.into();
        let Some(entry) = self.transcript_entries_mut().get_mut(index) else {
            return;
        };
        if entry.compacted.is_none() {
            // Not a boundary any more (the transcript was cleared or a rewind
            // rewrote it): leave it alone rather than turn an ordinary row into
            // a collapsible one.
            return;
        }
        entry.compacted = Some(CompactedSpan { rows });
        entry.text = text;
        entry.blocks = markdown::preformatted(&entry.text);
        entry.invalidate_layout();
        self.revision = self.revision.wrapping_add(1);
    }

    /// The buffer new entries go to: the running child's transcript, or the
    /// session's own when no delegation is in flight.
    pub(super) fn target_entries(&mut self) -> &mut Vec<Entry> {
        match self.route_child.clone() {
            Some(id) => self.child_entries.entry(id).or_default(),
            None => &mut self.entries,
        }
    }

    /// Pushes an info block, replacing the previous one this method pushed.
    ///
    /// The replacement only happens while the old block is still the last
    /// transcript row: once anything else was written (a message, a tool
    /// result, another command's output) the old block is part of what the user
    /// was reading, so a repeat appends a fresh one below it.
    pub(super) fn push_info_block(&mut self, text: impl Into<String>) {
        let text = text.into();
        let supersedes_previous = self
            .entries
            .last()
            .is_some_and(|last| {
                last.role == Role::Info
                    && self.last_info_block.as_deref() == Some(last.text.as_str())
            });
        if supersedes_previous {
            self.entries.pop();
            self.revision = self.revision.wrapping_add(1);
        }
        self.last_info_block = Some(text.clone());
        self.push(Role::Info, text);
    }

    pub(super) fn append_stream(&mut self, role: Role, text: &str) {
        let appended = {
            let last = self.target_entries().last_mut();
            if let Some(last) = last
                && last.role == role
                && last.streaming
            {
                last.append(text);
                // The entry's text changed, so its wrapped lines are stale.
                last.invalidate_layout();
                true
            } else {
                false
            }
        };
        if appended {
            self.revision = self.revision.wrapping_add(1);
            if self.follow {
                self.scroll = 0;
            }
            return;
        }
        let mut entry = Entry::new(role, text);
        entry.streaming = true;
        self.push_entry(entry);
    }

    pub(super) fn end_stream(&mut self, role: Role) {
        if let Some(last) = self.target_entries().last_mut()
            && last.role == role
        {
            last.streaming = false;
        }
    }

    /// The agent name of the child currently producing output, if any.
    pub(super) fn routed_agent(&self) -> Option<&str> {
        let id = self.route_child.as_deref()?;
        self.subagents
            .iter()
            .find(|row| row.id == id)
            .map(|row| row.agent.as_str())
    }

    /// Removes the `subagent:<agent>:` prefix the delegation observer puts on a
    /// child's tool names, so its transcript reads like an ordinary session.
    pub(super) fn routed_tool_name(&self, name: &str) -> String {
        let Some(agent) = self.routed_agent() else {
            return name.to_string();
        };
        let prefix = if agent.trim().is_empty() {
            "subagent:".to_string()
        } else {
            format!("subagent:{agent}:")
        };
        name.strip_prefix(&prefix).unwrap_or(name).to_string()
    }

    /// Removes the `[subagent:<agent>] ` label from a non-streamed child
    /// message. Streaming deltas never carry it; this is the fallback path.
    pub(super) fn routed_text(&self, text: &str) -> String {
        let Some(agent) = self.routed_agent() else {
            return text.to_string();
        };
        let prefix = if agent.trim().is_empty() {
            "[subagent] ".to_string()
        } else {
            format!("[subagent:{agent}] ")
        };
        text.strip_prefix(&prefix).unwrap_or(text).to_string()
    }

    pub fn apply(&mut self, update: Update) {
        match update {
            Update::User(text) => self.push(Role::User, text),
            Update::Assistant(text) => {
                self.answer_started = true;
                let text = self.routed_text(&text);
                self.push(Role::Assistant, text);
            }
            Update::AssistantDelta(text) => {
                self.answer_started = true;
                self.append_stream(Role::Assistant, &text);
            }
            Update::AssistantEnd => self.end_stream(Role::Assistant),
            Update::Thinking(text) => {
                let text = self.routed_text(&text);
                self.push(Role::Thinking, text);
            }
            Update::ThinkingDelta(text) => self.append_stream(Role::Thinking, &text),
            Update::ThinkingEnd => self.end_stream(Role::Thinking),
            Update::ToolCall { name, arguments } => {
                // The display view is built here, once, so no frame ever parses
                // this tool's argument JSON again. The raw arguments are only
                // kept (inside the view) when a preview needs them.
                let name = self.routed_tool_name(&name);
                let view = tool_view(&name, &arguments);
                let text = match &view {
                    ToolView::Typed(_) if !arguments.trim().is_empty() => {
                        tool_call_summary(&name, &arguments)
                    }
                    _ if arguments.trim().is_empty() => format!("{}()", name),
                    _ => tool_call_summary(&name, &arguments),
                };
                let entry = Entry::new(Role::ToolCall, text).with_tool(name, view);
                self.push_entry(entry);
            }
            Update::Tool {
                name,
                text,
                is_error,
            } => {
                let name = self.routed_tool_name(&name);
                let text = if text.is_empty() {
                    name.clone()
                } else {
                    text
                };
                let role = if is_error { Role::Error } else { Role::Tool };
                let entry =
                    Entry::new(role, text).with_tool(name.clone(), ToolView::Result { name });
                self.push_entry(entry);
            }
            Update::Error(text) => {
                let text = self.routed_text(&text);
                self.push(Role::Error, text);
            }
            Update::Warning(text) => {
                let text = self.routed_text(&text);
                self.push(Role::Warning, text);
            }
            Update::Info(text) => {
                let text = self.routed_text(&text);
                self.push(Role::Info, text);
            }
            Update::InfoBlock(text) => self.push_info_block(text),
            Update::Attribution(text) => {
                self.current_owner = Some(text);
                self.revision = self.revision.wrapping_add(1);
            }
            Update::AttributionEnd => {
                self.current_owner = None;
                // End any open stream so the next delta starts a fresh entry
                // (unstamped, or stamped by a later attribution) instead of
                // extending the block that just closed.
                self.end_stream(Role::Assistant);
                self.end_stream(Role::Thinking);
            }
            Update::ContextUsage(usage) => self.context_usage = Some(usage),
            Update::Sessions(items) => self.open_sessions(items),
            Update::Rewind(items) => self.open_rewind(items),
            Update::CloseSessions => self.close_picker(),
            Update::Busy(busy) => self.set_busy(busy),
            Update::Todos(todos) => self.set_todos(todos),
            Update::Permission {
                tool,
                summary,
                grant,
                warning,
            } => self.show_permission_wide(tool, summary, grant, warning),
            Update::Decisions(decisions) => self.set_decisions(decisions),
            Update::DecisionPrompt(prompt) => self.show_decision_prompt(prompt),
            Update::Steered { text } => {
                self.push(Role::User, format!("(steering)\n{}", text));
            }
            Update::SubagentStarted(row) => {
                self.subagents_started(row);
            }
            Update::SubagentEvent { id, event } => {
                self.subagents_event(&id, event);
            }
            Update::SubagentFinished { id, steps, stopped } => {
                self.subagents_finished(&id, steps, stopped);
            }
        }
    }

}
