use super::*;

impl App {
    pub fn set_busy(&mut self, busy: bool) {
        self.busy = busy;
        // A turn starts and ends outside any child, so a route left over from a
        // child that never reported a finish must not swallow the next turn.
        self.route_child = None;
        // A prompt belongs to the turn; a stale one must not outlive it.
        self.permission = None;
        if busy {
            self.answer_started = false;
            self.close_picker();
            self.scroll_to_bottom();
            // A new turn is the user's own work; showing a finished child's
            // transcript would hide the answer they just asked for.
            self.focused_child = None;
        } else {
            // The turn ended: any sub-agent still running never reported a
            // finish, so mark it interrupted.
            for row in &mut self.subagents {
                if matches!(row.status, SubagentStatus::Running) {
                    row.status = SubagentStatus::Interrupted;
                }
            }
        }
    }

    pub fn set_thinking(&mut self, thinking: bool) {
        self.thinking = thinking;
    }

    pub fn set_stream(&mut self, stream: bool) {
        self.stream = stream;
    }

    /// Toggle collapse state of a thinking entry, or the preview/full state of
    /// a `bash`/`execute` request or result row, at `index` in the transcript
    /// currently on screen (the focused child's, or the session's).
    pub fn toggle_collapse(&mut self, index: usize) {
        let entry = match self.focused_child.clone() {
            Some(id) if self.child_entries.contains_key(&id) => self
                .child_entries
                .get_mut(&id)
                .and_then(|entries| entries.get_mut(index)),
            _ => self.entries.get_mut(index),
        };
        let Some(entry) = entry else {
            return;
        };
        match entry.role {
            Role::Thinking => entry.collapsed = !entry.collapsed,
            Role::ToolCall | Role::Tool if entry.tool_preview_name().is_some() => {
                entry.expanded = !entry.expanded;
            }
            Role::Info if entry.compacted.is_some() => {
                entry.collapsed = !entry.collapsed;
            }
            _ => return,
        }
        // The cached lines describe the previous collapse/expand state.
        entry.invalidate_layout();
        self.revision = self.revision.wrapping_add(1);
    }

    /// Clears the transcript for a session switch.
    pub fn reset(&mut self, title: impl Into<String>) {
        self.title = title.into();
        self.entries.clear();
        self.scroll = 0;
        self.follow = true;
        self.picker = None;
        self.shells_panel = None;
        // A new session is ambient again.
        self.todos = Todos::default();
        self.agent_form = None;
        self.permission = None;
        self.context_usage = None;
        self.command_selected = 0;
        self.command_dismissed = false;
        self.mention_selected = 0;
        self.mention_dismissed = false;
        // A session switch must not leave a stale sub-agent owner stamping
        // entries from the new session.
        self.current_owner = None;
        // The sub-agent pane is per-session, like the TODOs, and its routed
        // transcripts must not leak into the next session's view.
        self.subagents.clear();
        self.child_entries.clear();
        self.route_child = None;
        self.focused_child = None;
        self.subagent_hits.clear();
        // A new session's panel starts expanded at the top; a collapsed or
        // scrolled list belongs to the session the user was already reading.
        self.todos_section = PanelSectionState::default();
        self.subagents_section = PanelSectionState::default();
        self.panel_layout = PanelLayout::default();
        // The transcript was wiped, so there is no block left to replace.
        self.last_info_block = None;
    }

    /// A sub-agent run started. Replaces any row with the same id, otherwise
    /// appends a `Running` row, dropping the oldest when over the cap.
    pub(super) fn subagents_started(&mut self, row: SubagentRow) {
        // Everything the child writes from here on belongs to its own transcript
        // until `subagents_finished` clears the route.
        self.route_child = Some(row.id.clone());
        if let Some(existing) = self.subagents.iter_mut().find(|r| r.id == row.id) {
            *existing = row;
            existing.status = SubagentStatus::Running;
            return;
        }
        if self.subagents.len() >= MAX_SUBAGENT_ROWS {
            let dropped = self.subagents.remove(0);
            self.child_entries.remove(&dropped.id);
            if self.focused_child.as_deref() == Some(dropped.id.as_str()) {
                self.focused_child = None;
            }
        }
        self.subagents.push(row);
    }

    /// A structured event for one child. Ignored for an unknown id; updates
    /// `steps`/`last` on the matching row.
    pub(super) fn subagents_event(&mut self, id: &str, event: SubagentEventView) {
        let Some(row) = self.subagents.iter_mut().find(|r| r.id == id) else {
            return;
        };
        match event {
            SubagentEventView::ToolCall { tool, detail } => {
                row.steps = row.steps.saturating_add(1);
                row.last = format!("{tool}: {detail}");
            }
            SubagentEventView::Message { text } => {
                row.last = text;
            }
            SubagentEventView::Warning { text } => {
                row.last = text;
            }
        }
    }

    /// A child run finished. Sets the row's status and steps, and records the
    /// stop reason so it can be drawn as the row's last line.
    pub(super) fn subagents_finished(&mut self, id: &str, steps: usize, stopped: Option<String>) {
        // The parent's own output resumes from here.
        if self.route_child.as_deref() == Some(id) {
            self.route_child = None;
        }
        if let Some(row) = self.subagents.iter_mut().find(|r| r.id == id) {
            let reason = stopped.clone();
            row.status = SubagentStatus::Finished { stopped };
            row.steps = steps;
            if let Some(reason) = reason {
                row.last = reason;
            }
        }
    }
    /// Toggles tool output. Bumps `revision` so a scrolled reader keeps the
    /// same lines on screen when the transcript grows under them.
    pub(super) fn toggle_tool_output(&mut self) {
        self.show_tool_output = !self.show_tool_output;
        // No invalidation needed: cached layouts are keyed by this flag, so each
        // entry simply misses once and re-wraps on the next frame.
        self.revision = self.revision.wrapping_add(1);
    }

    /// `Ctrl-B`: runs the input line in the background, so a long build does
    /// not block the chat, or toggles the shells panel when the input is
    /// empty. The panel opens on the shell just started.
    pub(super) fn background(&mut self) {
        let command = self.input.trim().to_string();
        if command.is_empty() {
            self.toggle_shells_panel();
            return;
        }

        match self.shells.start(&command) {
            Ok(_) => {
                self.clear_input();
                self.picker = None;
                self.shells_panel = Some(ShellPicker {
                    selected: self.shells.shells().len().saturating_sub(1),
                });
            }
            Err(error) => self.push(Role::Warning, error),
        }
    }

    pub(super) fn toggle_shells_panel(&mut self) {
        if self.shells_panel.is_some() {
            self.shells_panel = None;
            return;
        }
        self.shells.poll();
        self.picker = None;
        self.shells_panel = Some(ShellPicker {
            selected: self.shells.shells().len().saturating_sub(1),
        });
    }

    pub(super) fn move_shell(&mut self, delta: isize) {
        let count = self.shells.shells().len();
        if count == 0 {
            return;
        }
        if let Some(picker) = self.shells_panel.as_mut() {
            let selected = picker.selected as isize + delta;
            picker.selected = selected.clamp(0, count as isize - 1) as usize;
        }
    }

    pub(super) fn select_shell(&mut self, index: usize) {
        if let Some(picker) = self.shells_panel.as_mut() {
            picker.selected = index;
        }
    }

    pub(super) fn handle_shells_key(&mut self, key: KeyEvent) -> Option<Action> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.shells_panel = None,
            KeyCode::Char('b') if control => self.shells_panel = None,
            KeyCode::Char('d') if control => {
                let id = self.shells_panel.as_ref().and_then(|picker| {
                    self.shells
                        .shells()
                        .get(picker.selected)
                        .map(|shell| shell.id())
                });
                if let Some(id) = id {
                    self.shells.kill(id);
                }
            }
            KeyCode::Up | KeyCode::Char('k') => self.move_shell(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_shell(1),
            KeyCode::PageUp => self.move_shell(-10),
            KeyCode::PageDown => self.move_shell(10),
            KeyCode::Home => self.select_shell(0),
            KeyCode::End => self.select_shell(self.shells.shells().len().saturating_sub(1)),
            _ => {}
        }
        None
    }

    /// Handles key events while the agent creation form is open.
    pub(super) fn handle_agent_form_key(&mut self, key: KeyEvent) -> Option<Action> {
        let step = self.agent_form.as_ref()?.step;
        match step {
            AgentFormStep::Name
            | AgentFormStep::Description
            | AgentFormStep::Model
            | AgentFormStep::Provider
            | AgentFormStep::Generate => {
                let cancelled = self.handle_form_text_key(key);
                if cancelled {
                    self.cancel_agent_form();
                }
                None
            }
            AgentFormStep::Review => match key.code {
                KeyCode::Esc => {
                    self.cancel_agent_form();
                    None
                }
                KeyCode::Enter => {
                    let form = self.agent_form.as_mut()?;
                    form.step = AgentFormStep::Permissions;
                    form.permission_selected = 0;
                    None
                }
                KeyCode::Left | KeyCode::Char('h') => {
                    // Back-navigation: return to Generate step so the prompt
                    // can be re-edited. Seed the buffer with the current prompt
                    // so it is edited rather than silently blanked.
                    let prompt = self.agent_form.as_ref()?.system_prompt.clone();
                    let form = self.agent_form.as_mut()?;
                    form.step = AgentFormStep::Generate;
                    self.set_input(prompt);
                    None
                }
                _ => None,
            },
            AgentFormStep::Permissions => match key.code {
                KeyCode::Esc => {
                    self.cancel_agent_form();
                    None
                }
                KeyCode::Enter => {
                    let form = self.agent_form.as_mut()?;
                    form.step = AgentFormStep::Done;
                    None
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    let form = self.agent_form.as_mut()?;
                    form.permission_selected = form.permission_selected.saturating_sub(1);
                    None
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    let form = self.agent_form.as_mut()?;
                    let len = form.permissions.len();
                    form.permission_selected = (form.permission_selected + 1).min(len.saturating_sub(1));
                    None
                }
                KeyCode::Char(' ') => {
                    let form = self.agent_form.as_mut()?;
                    if let Some(rule) = form.permissions.get_mut(form.permission_selected) {
                        rule.decision = if rule.is_allow() {
                            Decision::Deny
                        } else {
                            Decision::Allow
                        };
                    }
                    None
                }
                KeyCode::Char('a') | KeyCode::Char('A') => {
                    let form = self.agent_form.as_mut()?;
                    form.allow_all = !form.allow_all;
                    if form.allow_all {
                        // When "allow all" is selected, clear individual rules.
                        form.permissions.clear();
                    } else {
                        // Restore defaults when leaving allow-all.
                        form.permissions = default_permissions();
                    }
                    None
                }
                KeyCode::Left | KeyCode::Char('h') => {
                    // Back-navigation: return to Review.
                    let form = self.agent_form.as_mut()?;
                    form.step = AgentFormStep::Review;
                    None
                }
                _ => None,
            },
            AgentFormStep::Done => match key.code {
                KeyCode::Enter | KeyCode::Esc | KeyCode::Char(_) => {
                    // Signal the caller to save the agent. The caller saves
                    // the agent and clears the form; the Done screen stays
                    // visible until the user presses a key.
                    Some(Action::AgentFormDone)
                }
                _ => None,
            },
        }
    }

    /// Handles text-entry keys (name, description, model, provider, system prompt).
    /// Returns `true` when the form was cancelled (Esc).
    pub(super) fn handle_form_text_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Esc => return true,
            KeyCode::Enter => {
                // Shift+Enter (or Alt+Enter, which works in terminals without
                // the kitty keyboard protocol) inserts a newline instead of
                // advancing the step, for the multi-line form fields.
                if key
                    .modifiers
                    .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT)
                {
                    let multiline = matches!(
                        self.agent_form.as_ref().map(|form| form.step),
                        Some(AgentFormStep::Description | AgentFormStep::Generate)
                    );
                    if multiline {
                        self.insert_char('\n');
                    }
                    return false;
                }
                let text = self.input.trim().to_string();
                let step = match self.agent_form.as_ref() {
                    Some(form) => form.step,
                    None => return false,
                };
                match step {
                    AgentFormStep::Name => {
                        if text.is_empty() {
                            let form = self.agent_form.as_mut().unwrap();
                            form.error = Some("This field must not be empty.".to_string());
                            return false;
                        }
                        if agents::validate_name(&text).is_err() {
                            let form = self.agent_form.as_mut().unwrap();
                            form.error = Some(
                                "Invalid name. Use ASCII letters, digits, '-', '_' (max 64)."
                                    .to_string(),
                            );
                            return false;
                        }
                        let form = self.agent_form.as_mut().unwrap();
                        form.name = text.clone();
                        form.step = AgentFormStep::Description;
                        form.error = None;
                        self.clear_input();
                    }
                    AgentFormStep::Description => {
                        // Description may be empty (unlike name/system prompt).
                        let form = self.agent_form.as_mut().unwrap();
                        form.description = text.clone();
                        form.step = AgentFormStep::Model;
                        form.error = None;
                        self.clear_input();
                    }
                    AgentFormStep::Model => {
                        let form = self.agent_form.as_mut().unwrap();
                        form.model = if text.is_empty() { None } else { Some(text.clone()) };
                        form.step = AgentFormStep::Provider;
                        form.error = None;
                        self.clear_input();
                    }
                    AgentFormStep::Provider => {
                        let form = self.agent_form.as_mut().unwrap();
                        form.provider = if text.is_empty() { None } else { Some(text.clone()) };
                        form.step = AgentFormStep::Generate;
                        form.generating = true;
                        form.error = None;
                        self.clear_input();
                    }
                    AgentFormStep::Generate => {
                        if text.is_empty() {
                            let form = self.agent_form.as_mut().unwrap();
                            form.error = Some("This field must not be empty.".to_string());
                            return false;
                        }
                        let form = self.agent_form.as_mut().unwrap();
                        form.system_prompt = text.clone();
                        form.step = AgentFormStep::Review;
                        form.error = None;
                        self.clear_input();
                    }
                    _ => {}
                }
                false
            }
            KeyCode::Backspace => {
                self.backspace();
                false
            }
            KeyCode::Delete => {
                self.delete();
                false
            }
            KeyCode::Left => {
                self.move_left();
                false
            }
            KeyCode::Right => {
                self.move_right();
                false
            }
            KeyCode::Home => {
                self.move_home();
                false
            }
            KeyCode::End => {
                self.move_end();
                false
            }
            KeyCode::Char(ch)
                if !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.insert_char(ch);
                false
            }
            _ => false,
        }
    }

    pub fn open_sessions(&mut self, items: Vec<SessionChoice>) {
        self.shells_panel = None;
        self.picker = Some(Picker {
            kind: PickerKind::Sessions,
            items,
            selected: 0,
        });
    }

    /// Opens the rewind list with the newest turn selected, since that is the
    /// usual target.
    pub fn open_rewind(&mut self, items: Vec<SessionChoice>) {
        self.shells_panel = None;
        let selected = items.len().saturating_sub(1);
        self.picker = Some(Picker {
            kind: PickerKind::Rewind,
            items,
            selected,
        });
    }

    pub fn close_picker(&mut self) {
        self.picker = None;
    }

    pub fn tick(&mut self) {
        self.tick = self.tick.wrapping_add(1);
        // Reaps finished background shells without needing a chat update.
        self.shells.poll();
    }

}
