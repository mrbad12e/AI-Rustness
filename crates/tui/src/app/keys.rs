use super::*;

impl App {
    pub(super) fn handle_picker_key(&mut self, key: KeyEvent) -> Option<Action> {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                let cancel_provider = self.picker.as_ref().is_some_and(|picker| {
                    matches!(
                        picker.kind,
                        PickerKind::Providers | PickerKind::ProviderModels
                    )
                });
                self.close_picker();
                if cancel_provider {
                    return Some(Action::CancelProvider);
                }
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if let Some(picker) = self.picker.as_mut() {
                    picker.move_by(-1);
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if let Some(picker) = self.picker.as_mut() {
                    picker.move_by(1);
                }
            }
            KeyCode::PageUp => {
                if let Some(picker) = self.picker.as_mut() {
                    picker.move_by(-10);
                }
            }
            KeyCode::PageDown => {
                if let Some(picker) = self.picker.as_mut() {
                    picker.move_by(10);
                }
            }
            KeyCode::Home => {
                if let Some(picker) = self.picker.as_mut() {
                    picker.selected = 0;
                }
            }
            KeyCode::End => {
                if let Some(picker) = self.picker.as_mut() {
                    picker.selected = picker.items.len().saturating_sub(1);
                }
            }
            KeyCode::Enter => {
                let picker = self.picker.as_ref()?;
                let choice = picker.selected()?;
                match picker.kind {
                    PickerKind::Sessions => return Some(Action::PickSession(choice.id.clone())),
                    PickerKind::Rewind => {
                        if let Ok(seq) = choice.id.parse() {
                            return Some(Action::PickRewind(seq));
                        }
                    }
                    PickerKind::Models => return Some(Action::PickModel(choice.id.clone())),
                    PickerKind::ProviderModels => {
                        return Some(Action::PickProviderModel(choice.id.clone()));
                    }
                    PickerKind::SkillScope => {
                        return Some(Action::PickSkillScope(choice.id.clone()));
                    }
                    PickerKind::Providers => return Some(Action::PickProvider(choice.id.clone())),
                    PickerKind::Effort => return Some(Action::PickEffort(choice.id.clone())),
                }
            }
            _ => {}
        }
        None
    }

    /// Whether an event can change what is on screen. Pointer motion normally
    /// changes nothing, but while a transcript drag is active it moves the
    /// selection endpoint and needs a repaint. Key releases never change it.
    pub fn event_changes_screen(&self, event: &Event) -> bool {
        match event {
            Event::Mouse(mouse) => {
                if self.transcript_drag.is_some()
                    && matches!(
                        mouse.kind,
                        MouseEventKind::Moved | MouseEventKind::Drag(MouseButton::Left)
                    )
                {
                    return true;
                }
                match mouse.kind {
                    MouseEventKind::Moved => false,
                    _ => self.mouse_capture,
                }
            }
            Event::Key(key) => key.kind != KeyEventKind::Release,
            _ => true,
        }
    }

    pub fn handle_event(&mut self, event: Event) -> Option<Action> {
        match event {
            Event::Key(key) => self.handle_key(key),
            Event::Mouse(mouse) => self.handle_mouse(mouse),
            Event::Paste(text) => {
                let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
                if self.provider_model_input {
                    self.insert_str(&normalized.replace('\n', ""));
                } else {
                    self.insert_str(&normalized);
                }
                None
            }
            _ => None,
        }
    }

    pub(super) fn handle_mouse(&mut self, mouse: MouseEvent) -> Option<Action> {
        if !self.mouse_capture {
            return None;
        }
        // Shift-drag stays native in the terminal: the terminal emulator keeps
        // the gesture, so the TUI must not start its own selection on it. The
        // native selection is already copied by the terminal's own gesture.
        if mouse.modifiers.contains(KeyModifiers::SHIFT)
            && !matches!(
                mouse.kind,
                MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
            )
        {
            return None;
        }
        let row = mouse.row as usize;
        let column = mouse.column as usize;
        let panel_section = self.panel_section_at(row, column);

        match mouse.kind {
            MouseEventKind::ScrollUp => {
                if let Some(section) = panel_section {
                    self.scroll_panel_section(section, -3);
                } else {
                    self.scroll_up(3);
                }
                return None;
            }
            MouseEventKind::ScrollDown => {
                if let Some(section) = panel_section {
                    self.scroll_panel_section(section, 3);
                } else {
                    self.scroll_down(3);
                }
                return None;
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if self.has_overlay()
                    || self.command_menu().is_some()
                    || self.mention_menu().is_some()
                {
                    return None;
                }
                if panel_section.is_none() {
                    // A press on a collapsible row keeps the click-to-toggle
                    // behavior the mouse already had. Dragging a reply starts on
                    // ordinary assistant text, which is the common copy path.
                    if let Some(entry_index) = self.transcript_toggle_at(row) {
                        return Some(Action::ToggleCollapse(entry_index));
                    }
                    if self.begin_transcript_drag(row, column) {
                        return None;
                    }
                }
            }
            MouseEventKind::Drag(MouseButton::Left) | MouseEventKind::Moved => {
                if self.transcript_drag.is_some() {
                    self.update_transcript_drag(row, column);
                }
                return None;
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if self.transcript_drag.is_none() {
                    return None;
                }
                if let selection::SelectionResult::Copy(text) =
                    self.finish_transcript_drag(row, column)
                {
                    return Some(Action::Copy(text));
                }
                // A plain click resolves below, exactly as it did before drags:
                // a press plus release on one cell is a click, while a drag is a
                // copy and never reaches the collapse/focus click paths.
            }
            _ => return None,
        }

        if self.has_overlay() || self.command_menu().is_some() || self.mention_menu().is_some() {
            return None;
        }

        if let Some(section) = panel_section {
            if self.panel_section_header_at(row, column) {
                self.toggle_panel_section(section);
                return None;
            }
            if let Some(id) = self.subagent_hit_at(row, column) {
                let id = id.to_string();
                self.toggle_focus(&id);
            }
            return None;
        }

        // Row 0 is the title; transcript rows start at 1.
        if let Some(entry_index) = self.transcript_toggle_at(row) {
            return Some(Action::ToggleCollapse(entry_index));
        }
        None
    }

    fn transcript_toggle_at(&self, row: usize) -> Option<usize> {
        if row == 0 || row - 1 >= self.row_to_entry.len() {
            return None;
        }
        let entry_index = self.row_to_entry[row - 1];
        self.transcript_entry(entry_index)
            .is_some_and(|entry| entry.collapse_toggleable())
            .then_some(entry_index)
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Option<Action> {
        if key.kind == KeyEventKind::Release {
            return None;
        }

        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        if key.code == KeyCode::Char('c') && control {
            if key
                .modifiers
                .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT)
            {
                // Terminal emulators using Ctrl+Shift+C can also report the
                // Shift bit here. Never turn an attempted copy into a quit.
                return None;
            }
            return Some(Action::Quit);
        }
        if self.decision_prompt.is_some() {
            // The prompt owns the keyboard until the model gets an answer, so Esc
            // is ignored: dismissing it strands the tool until its timeout. Only
            // Up/Down move the selection — `j`/`k` used to, which made a free
            // answer containing those letters impossible to type.
            let Some(prompt) = self.decision_prompt.as_ref() else {
                unreachable!()
            };
            let multiple = prompt.multiple;
            let last = if multiple {
                prompt.options.len().saturating_sub(1)
            } else {
                prompt.options.len() // the extra row sits at index `options.len()`
            };
            match key.code {
                KeyCode::Up => {
                    if self.decision_cursor > 0 {
                        self.decision_cursor -= 1;
                    }
                    return None;
                }
                KeyCode::Down => {
                    if self.decision_cursor < last {
                        self.decision_cursor += 1;
                    }
                    return None;
                }
                KeyCode::Char(' ') if multiple && self.input.is_empty() => {
                    // Gated on an empty input line: a space in a typed answer is
                    // part of the answer, and swallowing it also set a tick that
                    // made Enter discard the text.
                    self.toggle_decision_tick();
                    return None;
                }
                KeyCode::Enter if multiple => {
                    let ticks = self.decision_ticks();
                    if !ticks.is_empty() {
                        self.clear_input();
                        return Some(Action::DecideMulti(ticks));
                    }
                    let text = self.input.trim().to_string();
                    if text.is_empty() {
                        return None;
                    }
                    self.clear_input();
                    return Some(Action::DecideFree(text));
                }
                KeyCode::Enter => {
                    let is_extra = self.decision_cursor == last;
                    if is_extra {
                        let text = self.input.trim().to_string();
                        if text.is_empty() {
                            return None;
                        }
                        self.clear_input();
                        return Some(Action::DecideFree(text));
                    }
                    // Typed text wins over the highlighted row, so a typed
                    // option number is never silently dropped.
                    let text = self.input.trim().to_string();
                    if !text.is_empty() {
                        self.clear_input();
                        return Some(Action::DecideFree(text));
                    }
                    self.clear_input();
                    return Some(Action::Decide(self.decision_cursor));
                }
                KeyCode::Esc => return None,
                _ => {
                    // A printable key starts a typed answer, which discards the
                    // ticks so the two can never be submitted together.
                    if multiple && matches!(key.code, KeyCode::Char(_) | KeyCode::Backspace) {
                        self.decision_ticks.clear();
                    }
                }
            }
        }
        if self.admin.is_some() {
            let (reply, runs) = {
                let prompt = self.admin.as_ref().expect("checked above");
                // Esc cancels in both phases, and it is the only key that does
                // without a decision: a band that cannot be dismissed would hold
                // the turn's only input route hostage.
                let reply = match key.code {
                    KeyCode::Esc => Some(if prompt.reviewing() {
                        permissions::AdminReply::Denied
                    } else {
                        permissions::AdminReply::Cancelled
                    }),
                    KeyCode::Char(c) => permissions::AdminReply::from_key(c, prompt.reviewing()),
                    _ => None,
                };
                (reply, prompt.runs())
            };
            let Some(reply) = reply else {
                // A key that means nothing in this phase is swallowed, not passed
                // to the composer: typing into the input while a request is open
                // would put the answer somewhere nobody reads it.
                return None;
            };
            match reply {
                // A privileged request has no second phase: `r` approves this one
                // command line and the turn runs it, so the band closes here.
                permissions::AdminReply::Review if !runs => self.admin_begin_waiting(),
                _ => self.clear_admin_prompt(),
            }
            return Some(Action::Admin(reply));
        }
        if let Some(prompt) = &self.permission {
            let answer = match key.code {
                KeyCode::Char('c') if prompt.cache_visible.get() && key.modifiers.is_empty() => {
                    Approval::OnceWithCache
                }
                KeyCode::Char('y') | KeyCode::Char('Y') => Approval::Once,
                KeyCode::Char('a') | KeyCode::Char('A') => Approval::Session,
                KeyCode::Char('p') | KeyCode::Char('P') => Approval::Project,
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => Approval::Deny,
                _ => return None,
            };
            self.permission = None;
            return Some(Action::Permission(answer));
        }
        if self.provider_model_input {
            if key.code == KeyCode::Esc {
                self.provider_model_input = false;
                self.clear_input();
                return Some(Action::CancelProvider);
            }
            if key.code == KeyCode::Enter {
                let text = self.input.trim().to_string();
                if text.is_empty() {
                    return None;
                }
                self.provider_model_input = false;
                self.clear_input();
                return Some(Action::Submit(text));
            }
            match key.code {
                KeyCode::Backspace => self.backspace(),
                KeyCode::Delete => self.delete(),
                KeyCode::Left => self.move_left(),
                KeyCode::Right => self.move_right(),
                KeyCode::Home => self.move_home(),
                KeyCode::End => self.move_end(),
                KeyCode::Char(ch)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    self.insert_char(ch);
                }
                _ => {}
            }
            return None;
        }
        if self.picker.is_some() {
            return self.handle_picker_key(key);
        }
        if self.shells_panel.is_some() {
            return self.handle_shells_key(key);
        }
        if self.agent_form.is_some() {
            return self.handle_agent_form_key(key);
        }

        // Copy what the mention menu needs before mutating the app, since the menu
        // borrows the entry list. The `@` palette is independent of the command
        // menu: the cursor's token decides whether it is open, so typing prose
        // around a mention does not disturb it. Up/Down/Tab/Enter/Esc are only
        // consumed while it is open.
        let mentions_menu = self.mention_menu().map(|menu| {
            (
                menu.items.len(),
                menu.selected,
                menu.start,
                menu.quoted,
                menu.items
                    .get(menu.selected)
                    .map(|entry| entry.target.clone()),
            )
        });
        if let Some((count, selected, start, quoted, chosen)) = mentions_menu {
            match key.code {
                KeyCode::Up => {
                    self.mention_selected = selected.saturating_sub(1);
                    return None;
                }
                KeyCode::Down => {
                    self.mention_selected = (selected + 1).min(count - 1);
                    return None;
                }
                KeyCode::Tab => {
                    if let Some(target) = chosen {
                        self.complete_mention(&target, start, quoted);
                    }
                    return None;
                }
                KeyCode::Esc => {
                    self.mention_dismissed = true;
                    return None;
                }
                KeyCode::Enter => {
                    if key
                        .modifiers
                        .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT)
                    {
                    } else {
                        if let Some(target) = chosen {
                            self.complete_mention(&target, start, quoted);
                        }
                        return None;
                    }
                }
                _ => {}
            }
        }

        // Handle the exact command even with the palette dismissed: it must
        // never become a steering message for the old conversation.
        if self.busy
            && key.code == KeyCode::Enter
            && self.input.trim() == "/new"
            && !key
                .modifiers
                .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT)
        {
            self.clear_input();
            self.pending_new = true;
            return Some(Action::Interrupt);
        }

        // Copied before mutating the app, since the menu borrows the command list.
        let subcommand = self.subcommand_query().map(|(index, _)| index);
        let menu = self.command_menu().map(|menu| {
            (
                menu.items.len(),
                menu.selected,
                menu.items
                    .get(menu.selected)
                    .map(|entry| (entry.name.clone(), entry.arguments.clone())),
            )
        });
        if let Some((count, selected, chosen)) = menu {
            match key.code {
                KeyCode::Up => {
                    self.command_selected = selected.saturating_sub(1);
                    return None;
                }
                KeyCode::Down => {
                    self.command_selected = (selected + 1).min(count - 1);
                    return None;
                }
                KeyCode::Tab => {
                    if let Some((name, arguments)) = chosen {
                        if let Some(index) = subcommand {
                            self.complete_subcommand(index, &name);
                        } else if self.skill_query().is_some() {
                            self.complete_skill(&name);
                        } else {
                            self.complete_command(&name, &arguments);
                        }
                    }
                    return None;
                }
                KeyCode::Esc => {
                    self.command_dismissed = true;
                    return None;
                }
                KeyCode::Enter => {
                    if let Some((name, arguments)) = chosen {
                        if let Some(index) = subcommand {
                            let typed = self.input.trim().to_string();
                            let completed =
                                self.subcommand_completion(index, &name).unwrap_or_default();
                            if !requires_argument(&arguments) && completed == typed {
                                if self.busy {
                                    return None;
                                }
                                self.clear_input();
                                return Some(Action::Submit(typed));
                            }
                            self.complete_subcommand(index, &name);
                            return None;
                        }
                        if self.skill_query().is_some() {
                            self.complete_skill(&name);
                            return None;
                        }
                        let typed = self.input.trim().to_string();
                        let argument_started = typed.len() > name.len();
                        if requires_argument(&arguments) && !argument_started {
                            self.complete_command(&name, &arguments);
                            return None;
                        }
                        if self.busy {
                            return None;
                        }
                        self.clear_input();
                        let submit = if argument_started { typed } else { name };
                        return Some(Action::Submit(submit));
                    }
                    return None;
                }
                _ => {}
            }
        }

        match key.code {
            // Esc leaves a focused child's transcript before it reaches the turn.
            KeyCode::Esc if self.focused_child.is_some() => self.focus_main(),
            // The docked pane is ambient, so it must never swallow the interrupt.
            KeyCode::Esc if self.busy => return Some(Action::Interrupt),
            // Ctrl-B means "background the shell command", and while a turn is
            // running the command worth backgrounding is the model's `bash` call,
            // not something typed on the input line — which a busy input line
            // cannot send anyway. So the same key means the same thing in both
            // modes: escape a long command without killing it.
            KeyCode::Char('b') if control && self.busy && self.input.trim().is_empty() => {
                return Some(Action::Background);
            }
            KeyCode::Char('b') if control => self.background(),
            KeyCode::Char('o') if control => self.toggle_tool_output(),
            KeyCode::Char(']') if control => self.toggle_last_collapse(),
            KeyCode::Char('a') if control => self.move_home(),
            KeyCode::Char('e') if control => self.move_end(),
            KeyCode::Char('u') if control => self.clear_input(),
            KeyCode::Char('w') if control => self.delete_word(),
            KeyCode::Enter => {
                if key
                    .modifiers
                    .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT)
                {
                    // Alt+Enter is the fallback where modified Enter is not reported.
                    self.insert_char('\n');
                    return None;
                }
                if self.busy {
                    // Hand the text to the running turn so the model can be
                    // redirected without waiting for it to finish.
                    let text = self.input.trim().to_string();
                    if text.is_empty() {
                        return None;
                    }
                    self.clear_input();
                    return Some(Action::Steer(text));
                }
                let text = self.input.trim().to_string();
                if text.is_empty() {
                    return None;
                }
                self.clear_input();
                return Some(Action::Submit(text));
            }
            KeyCode::Backspace => self.backspace(),
            KeyCode::Delete => self.delete(),
            KeyCode::Left => self.move_left(),
            KeyCode::Right => self.move_right(),
            KeyCode::Home if control => self.scroll_to_top(),
            KeyCode::End if control => self.scroll_to_bottom(),
            KeyCode::Home => self.move_home(),
            KeyCode::End => self.move_end(),
            KeyCode::Up if key.modifiers.contains(KeyModifiers::SHIFT) => self.scroll_up(5),
            KeyCode::Down if key.modifiers.contains(KeyModifiers::SHIFT) => self.scroll_down(5),
            KeyCode::Up => self.scroll_up(1),
            KeyCode::Down => self.scroll_down(1),
            KeyCode::PageUp => self.scroll_up(10),
            KeyCode::PageDown => self.scroll_down(10),
            KeyCode::Tab => self.insert_str("    "),
            KeyCode::Char(ch)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.insert_char(ch);
            }
            _ => {}
        }
        None
    }

    pub(super) fn byte_index(&self, char_index: usize) -> usize {
        self.input
            .char_indices()
            .nth(char_index)
            .map(|(index, _)| index)
            .unwrap_or(self.input.len())
    }
}
