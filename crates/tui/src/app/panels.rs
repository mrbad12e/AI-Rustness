use super::*;

impl App {
    pub fn set_busy(&mut self, busy: bool) {
        self.busy = busy;
        // A route or prompt left over from a finished turn must not outlive it.
        self.route_child = None;
        self.permission = None;
        if busy {
            self.answer_started = false;
            self.close_picker();
            self.scroll_to_bottom();
            self.focused_child = None;
        } else {
            // A child still running when the turn ended never reported a finish.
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

    /// Shows the selected effort and, when relevant, how this endpoint maps it.
    pub fn set_effort_status(&mut self, effort: Option<String>) {
        self.effort_status = effort;
    }

    pub fn set_stream(&mut self, stream: bool) {
        self.stream = stream;
    }

    /// Toggles collapse state at `index` in the transcript currently on screen.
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
            Role::Thinking => {
                entry.collapsed = !entry.collapsed;
                self.collapse_thinking = entry.collapsed;
            }
            Role::ToolCall | Role::Tool | Role::Error if entry.tool_preview_name().is_some() => {
                entry.expanded = !entry.expanded;
            }
            Role::Info if entry.compacted.is_some() => {
                entry.collapsed = !entry.collapsed;
            }
            _ => return,
        }
        entry.invalidate_layout();
    }

    /// Toggles the most recent collapsible entry in the transcript currently on screen.
    /// Used by the keyboard-only collapse shortcut when mouse reporting is disabled.
    pub fn toggle_last_collapse(&mut self) {
        let index = self
            .transcript_entries_mut()
            .iter()
            .rposition(Entry::collapse_toggleable);
        if let Some(index) = index {
            self.toggle_collapse(index);
        }
    }

    /// Clears the transcript for a session switch.
    pub fn reset(&mut self, title: impl Into<String>) {
        self.title = title.into();
        self.entries.clear();
        self.view.reset();
        self.picker = None;
        self.shells = Shells::new();
        self.managed_jobs.clear();
        self.todos = Todos::default();
        self.agent_form = None;
        self.permission = None;
        self.context_usage = None;
        self.command_selected = 0;
        self.command_dismissed = false;
        self.mention_selected = 0;
        self.mention_dismissed = false;
        self.current_owner = None;
        self.subagents.clear();
        self.child_entries.clear();
        self.route_child = None;
        self.focused_child = None;
        self.subagent_hits.clear();
        self.todos_section = PanelSectionState::default();
        self.subagents_section = PanelSectionState::default();
        self.panel_layout = PanelLayout::default();
        self.last_info_block = None;
    }

    /// A sub-agent run started, replacing any row with the same id.
    pub(super) fn subagents_started(&mut self, row: SubagentRow) {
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

    /// A structured event for one child, ignored for an unknown id.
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

    /// A child run finished, with its stop reason as the row's last line.
    pub(super) fn subagents_finished(&mut self, id: &str, steps: usize, stopped: Option<String>) {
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
    /// Toggles tool output. The cache is keyed by the flag, so no entry needs
    /// invalidating.
    pub(super) fn toggle_tool_output(&mut self) {
        self.show_tool_output = !self.show_tool_output;
    }

    /// `Ctrl-B`: runs the input line in the background, or toggles the shells
    /// panel when the input is empty.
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
                    selected: self.total_background_jobs().saturating_sub(1),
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
            selected: self.total_background_jobs().saturating_sub(1),
        });
    }

    pub(super) fn move_shell(&mut self, delta: isize) {
        let count = self.total_background_jobs();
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
                let selected = self
                    .shells_panel
                    .as_ref()
                    .map(|picker| picker.selected)
                    .unwrap_or(0);
                let user_count = self.shells.shells().len();
                if selected < user_count {
                    if let Some(shell) = self.shells.shells().get(selected) {
                        self.shells.kill(shell.id());
                    }
                } else if let Some(job) = self.managed_jobs.get(selected - user_count) {
                    return Some(Action::KillManagedJob(job.id.clone()));
                }
            }
            KeyCode::Up | KeyCode::Char('k') => self.move_shell(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_shell(1),
            KeyCode::PageUp => self.move_shell(-10),
            KeyCode::PageDown => self.move_shell(10),
            KeyCode::Home => self.select_shell(0),
            KeyCode::End => self.select_shell(self.total_background_jobs().saturating_sub(1)),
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
                    // Seed the buffer with the current prompt so the step edits
                    // it rather than blanking it.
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
                    form.permission_selected =
                        (form.permission_selected + 1).min(len.saturating_sub(1));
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
                        form.permissions.clear();
                    } else {
                        form.permissions = default_permissions();
                    }
                    None
                }
                KeyCode::Left | KeyCode::Char('h') => {
                    let form = self.agent_form.as_mut()?;
                    form.step = AgentFormStep::Review;
                    None
                }
                _ => None,
            },
            AgentFormStep::Done => match key.code {
                KeyCode::Enter | KeyCode::Esc | KeyCode::Char(_) => Some(Action::AgentFormDone),
                _ => None,
            },
        }
    }

    /// Text-entry keys for the form; `true` when it was cancelled (Esc).
    pub(super) fn handle_form_text_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Esc => return true,
            KeyCode::Enter => {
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
                        let form = self.agent_form.as_mut().unwrap();
                        form.description = text.clone();
                        form.step = AgentFormStep::Model;
                        form.error = None;
                        self.clear_input();
                    }
                    AgentFormStep::Model => {
                        let form = self.agent_form.as_mut().unwrap();
                        form.model = if text.is_empty() {
                            None
                        } else {
                            Some(text.clone())
                        };
                        form.step = AgentFormStep::Provider;
                        form.error = None;
                        self.clear_input();
                    }
                    AgentFormStep::Provider => {
                        let form = self.agent_form.as_mut().unwrap();
                        form.provider = if text.is_empty() {
                            None
                        } else {
                            Some(text.clone())
                        };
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
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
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

    /// Opens the rewind list with the newest turn selected.
    pub fn open_rewind(&mut self, items: Vec<SessionChoice>) {
        self.shells_panel = None;
        let selected = items.len().saturating_sub(1);
        self.picker = Some(Picker {
            kind: PickerKind::Rewind,
            items,
            selected,
        });
    }

    /// Opens the saved-provider picker used by `/provider`.
    pub fn open_providers(&mut self, items: Vec<SessionChoice>) {
        self.shells_panel = None;
        self.picker = Some(Picker {
            kind: PickerKind::Providers,
            items,
            selected: 0,
        });
    }

    /// Opens the project/global chooser for `/skill add`.
    pub fn open_skill_scopes(&mut self) {
        self.shells_panel = None;
        self.picker = Some(Picker {
            kind: PickerKind::SkillScope,
            items: vec![
                SessionChoice {
                    id: "project".to_string(),
                    title: "Project".to_string(),
                    detail: "<project>/.agents/skills".to_string(),
                },
                SessionChoice {
                    id: "global".to_string(),
                    title: "Global".to_string(),
                    detail: "~/.agents/skills".to_string(),
                },
            ],
            selected: 0,
        });
    }

    /// Opens the model picker used by the `/provider` flow.
    pub fn open_provider_models(&mut self, items: Vec<SessionChoice>) {
        self.shells_panel = None;
        self.picker = Some(Picker {
            kind: PickerKind::ProviderModels,
            items,
            selected: 0,
        });
    }

    /// Opens the `/models` picker.
    pub fn open_models(&mut self, items: Vec<SessionChoice>) {
        self.shells_panel = None;
        self.picker = Some(Picker {
            kind: PickerKind::Models,
            items,
            selected: 0,
        });
    }

    pub fn open_effort(&mut self, items: Vec<SessionChoice>, selected: usize) {
        self.shells_panel = None;
        self.picker = Some(Picker {
            kind: PickerKind::Effort,
            items,
            selected,
        });
    }

    pub fn close_picker(&mut self) {
        self.picker = None;
    }

    /// Reaps finished background shells and returns whether that changed the
    /// screen.
    ///
    /// The reap has to happen on a timer: a shell finishes without sending any
    /// chat update, so nothing else would notice. Returning the answer lets the
    /// caller repaint *only* when a job actually ended — the status line no longer
    /// animates, so polling every frame used to redraw an identical screen ~30
    /// times a second and flicker.
    pub fn tick(&mut self) -> bool {
        self.tick = self.tick.wrapping_add(1);
        let running_before: Vec<bool> = self
            .shells
            .shells()
            .iter()
            .map(|shell| shell.state() == State::Running)
            .collect();
        self.shells.poll();
        let changed = self
            .shells
            .shells()
            .iter()
            .zip(&running_before)
            .any(|(shell, was_running)| (shell.state() == State::Running) != *was_running);
        self.managed_jobs.retain(|job| {
            job.status == "running" || job.status.starts_with("exited") || job.status == "killed"
        });
        changed
    }
}
