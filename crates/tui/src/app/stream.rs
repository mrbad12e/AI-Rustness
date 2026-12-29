use super::*;

impl App {
    pub fn push(&mut self, role: Role, text: impl Into<String>) {
        self.push_entry(Entry::new(role, text));
    }

    pub(super) fn push_entry(&mut self, mut entry: Entry) {
        let routed = self.route_child.is_some();
        if entry.role == Role::Thinking && self.collapse_thinking {
            entry.collapsed = true;
        }
        entry.owner = if routed {
            None
        } else {
            self.current_owner.clone()
        };
        {
            let entries = self.target_entries();
            entries.push(entry);
            if entries.len() > MAX_ENTRIES {
                let overflow = entries.len() - MAX_ENTRIES;
                entries.drain(..overflow);
            }
        }
        if self.view.follows() {
            self.view.to_bottom();
        }
    }

    /// Pushes a collapsed compacted-context boundary. `text` must already contain
    /// everything the expanded view needs; it is stored verbatim.
    pub fn push_compacted(&mut self, rows: usize, text: impl Into<String>) {
        let mut entry = Entry::new(Role::Info, text);
        entry.collapsed = true;
        entry.compacted = Some(CompactedSpan { rows });
        // Preformatted, so Markdown re-wrapping cannot mangle the row prefixes.
        entry.blocks = markdown::preformatted(&entry.text);
        self.push_entry(entry);
    }

    /// Rewrites the compacted boundary at `index` after a newer compaction
    /// superseded it.
    pub fn set_compacted(&mut self, index: usize, rows: usize, text: impl Into<String>) {
        let text = text.into();
        let Some(entry) = self.transcript_entries_mut().get_mut(index) else {
            return;
        };
        if entry.compacted.is_none() {
            // The transcript was cleared or a rewind rewrote it.
            return;
        }
        entry.compacted = Some(CompactedSpan { rows });
        entry.text = text;
        entry.blocks = markdown::preformatted(&entry.text);
        entry.invalidate_layout();
    }

    /// The buffer new entries go to: a running child's transcript, or the
    /// session's own.
    pub(super) fn target_entries(&mut self) -> &mut Vec<Entry> {
        match self.route_child.clone() {
            Some(id) => self.child_entries.entry(id).or_default(),
            None => &mut self.entries,
        }
    }

    /// Pushes an info block, replacing the previous one only while it is still
    /// the last transcript row.
    pub(super) fn push_info_block(&mut self, text: impl Into<String>) {
        let text = text.into();
        let supersedes_previous = self.entries.last().is_some_and(|last| {
            last.role == Role::Info && self.last_info_block.as_deref() == Some(last.text.as_str())
        });
        if supersedes_previous {
            self.entries.pop();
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
                last.invalidate_layout();
                true
            } else {
                false
            }
        };
        if appended {
            if self.view.follows() {
                self.view.to_bottom();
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

    /// Removes the `subagent:<agent>:` prefix a child's tool names carry.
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

    /// Removes the `[subagent:<agent>] ` label a non-streamed child message carries.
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
                // Built once, so no frame parses this tool's argument JSON again.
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
                let text = if text.is_empty() { name.clone() } else { text };
                // Bash reports nonzero exits in its body even when the tool call
                // itself completed successfully (also true for replayed results).
                let body = text.strip_prefix("[tool result: bash]\n").unwrap_or(&text);
                let is_error = is_error
                    || (name == "bash"
                        && (body.starts_with("command exited with status ")
                            || body.starts_with("command was killed by a signal")));
                let role = if is_error { Role::Error } else { Role::Tool };
                if name == "bash"
                    && let Some(request) = self.target_entries().iter_mut().rev().find(|entry| {
                        entry.role == Role::ToolCall && entry.tool_preview_name() == Some("bash")
                    })
                {
                    request.set_bash_status(if is_error {
                        BashStatus::Failed
                    } else {
                        BashStatus::Success
                    });
                }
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
            }
            Update::AttributionEnd => {
                self.current_owner = None;
                // Otherwise the next delta would extend the block that just closed.
                self.end_stream(Role::Assistant);
                self.end_stream(Role::Thinking);
            }
            Update::ContextUsage(usage) => self.context_usage = Some(usage),
            Update::Sessions(items) => self.open_sessions(items),
            Update::Rewind(items) => self.open_rewind(items),
            Update::Models(items) => self.open_models(items),
            Update::Effort { items, selected } => self.open_effort(items, selected),
            Update::CloseSessions => self.close_picker(),
            Update::Busy(busy) => self.set_busy(busy),
            Update::BackgroundJobs(jobs) => self.set_managed_jobs(jobs),
            Update::Todos(todos) => self.set_todos(todos),
            Update::Permission {
                tool,
                summary,
                grant,
                warning,
                cache,
            } => {
                self.show_permission_wide(tool, summary, grant, warning);
                if let Some(prompt) = &mut self.permission {
                    prompt.cache = cache;
                }
            }
            Update::AdminRequest {
                operation,
                target,
                reason,
                runs,
            } => self.show_admin_request(operation, target, reason, runs),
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
