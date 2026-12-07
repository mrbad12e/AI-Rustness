use super::*;

impl App {
    pub(super) fn handle_picker_key(&mut self, key: KeyEvent) -> Option<Action> {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.close_picker(),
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
                }
            }
            _ => {}
        }
        None
    }

    /// Whether `event` can change what is on screen.
    ///
    /// Needed because the event loops repaint on any event: pointer *motion*
    /// (`?1003h` tracking) and key releases produce events the UI ignores, so
    /// treating them as changes repaints the whole transcript for nothing.
    pub fn event_changes_screen(&self, event: &Event) -> bool {
        match event {
            Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::Moved => false,
                // Scrolling and clicks are only meaningful under capture.
                _ => self.mouse_capture,
            },
            Event::Key(key) => key.kind != KeyEventKind::Release,
            // Resize, paste, and focus changes all affect the layout or input.
            _ => true,
        }
    }

    pub fn handle_event(&mut self, event: Event) -> Option<Action> {
        match event {
            Event::Key(key) => self.handle_key(key),
            Event::Mouse(mouse) => self.handle_mouse(mouse),
            Event::Paste(text) => {
                // The input supports multiple lines, so keep line breaks and
                // only normalize Windows/Mac line endings.
                let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
                self.insert_str(&normalized);
                None
            }
            _ => None,
        }
    }

    pub(super) fn handle_mouse(&mut self, mouse: MouseEvent) -> Option<Action> {
        // With capture released, the terminal owns drag-select/copy and should
        // not receive TUI scroll or click actions from stale queued events.
        if !self.mouse_capture {
            return None;
        }
        let row = mouse.row as usize;
        let column = mouse.column as usize;
        let panel_section = self.panel_section_at(row, column);

        // The wheel belongs to the docked column when the pointer is over it,
        // so a long TODO list or delegation log can be read without losing the
        // transcript's position.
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
            MouseEventKind::Down(MouseButton::Left) => {}
            _ => return None,
        }

        // Don't toggle entries behind a picker, the shells panel, the agent
        // form, or either autocomplete palette.
        if self.has_overlay() || self.command_menu().is_some() || self.mention_menu().is_some() {
            return None;
        }

        // A click inside the docked column never reaches the transcript behind
        // it: the section title collapses/expands that list, and a sub-agent
        // row focuses that child's transcript (or returns to the session's when
        // the same row is clicked again).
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

        // Row 0 is the title; transcript rows start at 1. `row_to_entry` holds
        // only the rows currently visible, so this also works when scrolled and
        // indexes whichever transcript is on screen (a focused child's or the
        // session's own).
        if row > 0 && row - 1 < self.row_to_entry.len() {
            let entry_index = self.row_to_entry[row - 1];
            if self
                .transcript_entry(entry_index)
                .is_some_and(|entry| entry.collapse_toggleable())
            {
                return Some(Action::ToggleCollapse(entry_index));
            }
        }
        None
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Option<Action> {
        if key.kind == KeyEventKind::Release {
            return None;
        }

        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        if (key.code == KeyCode::Char('c') && control) || key.code == KeyCode::Char('\u{3}') {
            return Some(Action::Quit);
        }
        // Available even under a picker or form: releasing the mouse is a
        // terminal-level operation, not an edit to the current screen.
        if key.code == KeyCode::Char('g') && control {
            self.mouse_capture = !self.mouse_capture;
            return Some(Action::ToggleMouseCapture);
        }
        if self.decision_prompt.is_some() {
            // The turn is blocked on this prompt: it owns the keyboard until the
            // model gets an answer. Up/Down move the selection over
            // `0..=options.len()` — the last row is the extra "type my own
            // answer" row — Enter submits the highlighted row, and Esc is
            // deliberately ignored (dismissing strands the tool until its
            // 300 s decision_ask timeout).
            //
            // Ordinary typed text is NOT swallowed: the input line stays usable
            // so the user can type free text before moving to the extra row.
            // Typed text alone never submits — only Enter on the extra row does
            // (see below). Unhandled keys fall through to the normal input path
            // below instead of returning.
            //
            // Up/Down only, deliberately: the vim aliases `j`/`k` used to move
            // the selection, which made it impossible to type a free answer
            // containing those letters ("keyword" typed as "eyword"). The input
            // line wins every printable key while a prompt is open.
            let Some(prompt) = self.decision_prompt.as_ref() else { unreachable!() };
            let multiple = prompt.multiple;
            // Multiple-select has no extra row: Enter submits the ticks (or the
            // typed text), so the last selectable row is the final option.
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
                    // The checkbox key, live only while the input line is
                    // empty. Consumed so the space does not land in the input
                    // line, which would otherwise count as "typed something"
                    // and clear the tick it just set.
                    //
                    // Once anything is typed this arm must not fire: a space is
                    // part of the free-text answer then. Gating on `multiple`
                    // alone made a typed answer impossible to finish — every
                    // space toggled the row under the cursor and was swallowed
                    // ("no solution" became "nosolution" plus a tick), and the
                    // tick it just set made Enter take the ticks branch and
                    // throw the typed text away. `Ctrl-U` clears the line and
                    // brings ticking back.
                    self.toggle_decision_tick();
                    return None;
                }
                KeyCode::Enter if multiple => {
                    let ticks = self.decision_ticks();
                    if !ticks.is_empty() {
                        self.clear_input();
                        return Some(Action::DecideMulti(ticks));
                    }
                    // Nothing ticked: a typed answer is the other way to submit.
                    // Ticks and text are mutually exclusive, so this cannot
                    // submit both.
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
                        // The extra row submits only what the user typed. An
                        // empty input line means "I haven't typed anything yet":
                        // keep the prompt open and let the hint row nudge the
                        // user.
                        let text = self.input.trim().to_string();
                        if text.is_empty() {
                            return None;
                        }
                        self.clear_input();
                        return Some(Action::DecideFree(text));
                    }
                    // Typed text is never discarded: Enter with something on the
                    // input line submits it as the answer. Before this, Enter
                    // over an option row submitted that row and silently dropped
                    // what the user had typed (a typed option number vanished
                    // instead of answering), because the old `[1-9] pick`
                    // hotkey — which did use the number — no longer exists.
                    let text = self.input.trim().to_string();
                    if !text.is_empty() {
                        self.clear_input();
                        return Some(Action::DecideFree(text));
                    }
                    self.clear_input();
                    return Some(Action::Decide(self.decision_cursor));
                }
                KeyCode::Esc => {
                    // Blocked: ignoring keeps the modal on screen until answered.
                    return None;
                }
                _ => {
                    // A printable key in a multiple prompt is the start of a
                    // typed answer, which by the exclusive rule discards the
                    // ticks. Do it before the key reaches the input line so the
                    // two can never be submitted together.
                    if multiple && matches!(key.code, KeyCode::Char(_) | KeyCode::Backspace) {
                        self.decision_ticks.clear();
                    }
                } // fall through: ordinary text reaches the input line
            }
        }
        if self.permission.is_some() {
            let answer = match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => Approval::Once,
                KeyCode::Char('a') | KeyCode::Char('A') => Approval::Session,
                KeyCode::Char('p') | KeyCode::Char('P') => Approval::Project,
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => Approval::Deny,
                _ => return None,
            };
            self.permission = None;
            return Some(Action::Permission(answer));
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
                // Enter picks the highlighted mention instead of sending a
                // half-typed `@src/ma` to the model. A second Enter, with the
                // palette closed, submits the finished message.
                KeyCode::Enter => {
                    if key
                        .modifiers
                        .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT)
                    {
                        // Shift/Alt+Enter still inserts a newline.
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

        // Copy what the menu needs before mutating the app, since the menu
        // borrows the command list.
        //
        // A verb list takes precedence over the command names: when it is
        // showing, the highlighted row is a word such as `add`, not `/mcp`.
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
                    // Enter runs the highlighted command directly. A command
                    // whose hint requires an argument (such as /skill <name>)
                    // is only completed with a trailing space when the user has
                    // not started typing that argument (for example
                    // `/skill:find-...`), so a partial skill name is not
                    // silently replaced by the bare command.
                    if let Some((name, arguments)) = chosen {
                        // In the verb list, Enter finishes the word rather than
                        // running a half-typed one (`/mcp ad` must not become
                        // `/mcp`), but a verb the user has typed in full and
                        // that takes no argument is submitted: `/mcp list`
                        // re-completing itself forever made it look stuck.
                        if let Some(index) = subcommand {
                            let typed = self.input.trim().to_string();
                            let completed = self
                                .subcommand_completion(index, &name)
                                .unwrap_or_default();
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
                        // Anything past the command name (such as
                        // `/skill:find-…`) is an argument the user is typing;
                        // Enter submits it instead of replacing it.
                        let argument_started = typed.len() > name.len();
                        if requires_argument(&arguments) && !argument_started {
                            self.complete_command(&name, &arguments);
                            return None;
                        }
                        // A running turn blocks submission, just like the
                        // normal input path.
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
            // With a child's transcript on screen, Esc goes back to the session
            // first; a second Esc reaches the turn. The sub-agent panel is a
            // navigator, so this is the equivalent of closing it.
            KeyCode::Esc if self.focused_child.is_some() => self.focus_main(),
            // Esc must reach the turn: the docked pane is ambient, not a modal,
            // so it must never swallow the interrupt key.
            KeyCode::Esc if self.busy => return Some(Action::Interrupt),
            KeyCode::Char('b') if control => self.background(),
            KeyCode::Char('o') if control => self.toggle_tool_output(),
            KeyCode::Char('a') if control => self.move_home(),
            KeyCode::Char('e') if control => self.move_end(),
            KeyCode::Char('u') if control => self.clear_input(),
            KeyCode::Char('w') if control => self.delete_word(),
            KeyCode::Enter => {
                if key
                    .modifiers
                    .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT)
                {
                    // Shift+Enter inserts a newline for multi-line messages.
                    // Alt+Enter is the fallback for terminals that do not
                    // report modified Enter keys. This stays editable while a
                    // turn is busy, matching the other editing keys.
                    self.insert_char('\n');
                    return None;
                }
                if self.busy {
                    // A turn is already running: hand the text to it instead of
                    // ignoring Enter, so the user can redirect the model without
                    // waiting for it to finish.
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
