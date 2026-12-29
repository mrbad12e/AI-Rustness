use super::*;

impl App {
    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn set_title(&mut self, title: impl Into<String>) {
        self.title = title.into();
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Mutable access for the draw path, which only writes the layout cache.
    pub fn entries_mut(&mut self) -> &mut [Entry] {
        &mut self.entries
    }

    pub fn input(&self) -> &str {
        &self.input
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn scroll(&self) -> usize {
        self.view.scroll()
    }

    pub fn follow(&self) -> bool {
        self.view.follows()
    }

    pub fn busy(&self) -> bool {
        self.busy
    }

    /// A busy /new interrupts first; dispatch it once the turn releases the session.
    pub fn take_pending_new(&mut self) -> bool {
        !self.busy && std::mem::take(&mut self.pending_new)
    }

    pub fn pending_new(&self) -> bool {
        self.pending_new
    }

    /// Whether the current turn has started writing its answer.
    pub fn streaming_answer(&self) -> bool {
        self.answer_started
    }

    pub fn thinking(&self) -> bool {
        self.thinking
    }

    pub fn effort_status(&self) -> Option<&str> {
        self.effort_status.as_deref()
    }

    pub fn stream(&self) -> bool {
        self.stream
    }

    /// Whether the terminal is currently reporting mouse events to the TUI.
    pub fn mouse_capture(&self) -> bool {
        self.mouse_capture
    }

    /// Records the terminal's mouse-capture state after the caller changes it.
    pub fn set_mouse_capture(&mut self, enabled: bool) {
        self.mouse_capture = enabled;
    }

    /// Text selected by the most recent completed drag, if any.
    #[cfg(test)]
    pub(crate) fn selection(&self) -> Option<&str> {
        self.transcript_snapshot.selection.as_deref()
    }

    pub fn context_usage(&self) -> Option<&ContextUsage> {
        self.context_usage.as_ref()
    }

    /// Whether `Ctrl-O` has expanded tool output.
    pub fn shows_tool_output(&self) -> bool {
        self.show_tool_output
    }

    /// Synchronized model-job view; local user shells remain owned by `Shells`.
    pub fn set_managed_jobs(&mut self, jobs: Vec<ManagedJobRow>) {
        self.managed_jobs = jobs;
        let total = self.shells.shells().len() + self.managed_jobs.len();
        if let Some(panel) = self.shells_panel.as_mut() {
            panel.selected = panel.selected.min(total.saturating_sub(1));
        }
    }

    pub fn total_background_jobs(&self) -> usize {
        self.shells.shells().len() + self.managed_jobs.len()
    }

    pub fn managed_jobs(&self) -> &[ManagedJobRow] {
        &self.managed_jobs
    }

    pub fn shells(&self) -> &Shells {
        &self.shells
    }

    pub fn running_shells(&self) -> usize {
        self.shells.running()
            + self
                .managed_jobs
                .iter()
                .filter(|job| job.status == "running")
                .count()
    }

    /// The model's TODO list as last pushed by the binary.
    pub fn todos(&self) -> &Todos {
        &self.todos
    }

    /// The model's decision list as last pushed by the binary.
    pub fn decisions(&self) -> &Decisions {
        &self.decisions
    }

    /// Replaces the decision list. An empty list returns the pane to ambient.
    pub fn set_decisions(&mut self, decisions: Decisions) {
        self.decisions = decisions;
    }

    /// The open decision modal, if a turn is blocked on `decision_ask`.
    pub fn decision_prompt(&self) -> Option<&DecisionPrompt> {
        self.decision_prompt.as_ref()
    }

    /// Opens a decision modal, taking the screen from other overlays.
    pub fn show_decision_prompt(&mut self, prompt: DecisionPrompt) {
        self.picker = None;
        self.shells_panel = None;
        self.agent_form = None;
        self.permission = None;
        self.command_dismissed = true;
        self.mention_dismissed = true;
        self.decision_prompt = Some(prompt);
        self.decision_cursor = 0;
        self.decision_ticks.clear();
    }

    /// Clears the decision modal once the turn's answer has landed.
    pub fn clear_decision_prompt(&mut self) {
        self.decision_prompt = None;
        self.decision_cursor = 0;
        self.decision_ticks.clear();
    }

    /// The cursor index into the decision modal's numbered options.
    pub fn decision_cursor(&self) -> usize {
        self.decision_cursor
    }

    /// The option indices ticked in a `multiple_ask` prompt, in option order.
    pub fn decision_ticks(&self) -> Vec<usize> {
        self.decision_ticks.iter().copied().collect()
    }

    /// Ticks or unticks the option under the cursor; a no-op on a single-select
    /// prompt, so Space stays free there.
    pub(super) fn toggle_decision_tick(&mut self) {
        let Some(prompt) = self.decision_prompt.as_ref() else {
            return;
        };
        if !prompt.multiple || self.decision_cursor >= prompt.options.len() {
            return;
        }
        if !self.decision_ticks.insert(self.decision_cursor) {
            self.decision_ticks.remove(&self.decision_cursor);
        }
    }

    /// The sub-agent rows, newest last.
    pub fn subagents(&self) -> &[SubagentRow] {
        &self.subagents
    }

    /// The child whose transcript the main panel is showing, if any.
    pub fn focused_child(&self) -> Option<&str> {
        self.focused_child.as_deref()
    }

    /// The row for the focused child, so the title can name its agent.
    pub fn focused_subagent(&self) -> Option<&SubagentRow> {
        let id = self.focused_child.as_deref()?;
        self.subagents.iter().find(|row| row.id == id)
    }

    /// The entries the main panel currently draws.
    pub fn transcript_entries_mut(&mut self) -> &mut Vec<Entry> {
        match self.focused_child.clone() {
            Some(id) if self.child_entries.contains_key(&id) => {
                self.child_entries.get_mut(&id).expect("checked above")
            }
            _ => &mut self.entries,
        }
    }

    /// The entries recorded for one child, if it produced any.
    pub fn child_entries(&self, id: &str) -> Option<&[Entry]> {
        self.child_entries.get(id).map(|entries| entries.as_slice())
    }

    /// Focuses a child's transcript, or returns to the session's when the same
    /// child is focused again.
    pub fn toggle_focus(&mut self, id: &str) {
        if self.focused_child.as_deref() == Some(id) {
            self.focused_child = None;
        } else if self.subagents.iter().any(|row| row.id == id) {
            self.focused_child = Some(id.to_string());
        } else {
            return;
        }
        self.view.reset();
    }

    /// Returns the main panel to the session transcript.
    pub fn focus_main(&mut self) {
        if self.focused_child.take().is_some() {
            self.view.reset();
        }
    }

    /// Replaces the clickable pane regions recorded by the renderer.
    pub(crate) fn set_subagent_hits(&mut self, hits: Vec<SubagentHit>) {
        self.subagent_hits = hits;
    }

    /// The child whose pane row contains `(row, column)`, if any.
    pub(crate) fn subagent_hit_at(&self, row: usize, column: usize) -> Option<&str> {
        self.subagent_hits
            .iter()
            .find(|hit| hit.row == row && column >= hit.x)
            .map(|hit| hit.id.as_str())
    }

    /// One entry of the transcript currently on screen.
    pub(crate) fn transcript_entry(&self, index: usize) -> Option<&Entry> {
        match self.focused_child.as_deref() {
            Some(id) if self.child_entries.contains_key(id) => {
                self.child_entries.get(id)?.get(index)
            }
            _ => self.entries.get(index),
        }
    }

    /// The docked-column geometry recorded by the last frame.
    #[cfg(test)]
    pub(crate) fn panel_layout(&self) -> &PanelLayout {
        &self.panel_layout
    }

    /// Replaces the docked-column geometry after a frame is drawn.
    pub(crate) fn set_panel_layout(&mut self, layout: PanelLayout) {
        self.panel_layout = layout;
    }

    /// Which docked section contains `(row, column)`, or `None` beside the pane.
    pub(crate) fn panel_section_at(&self, row: usize, column: usize) -> Option<PanelSection> {
        if column < self.panel_layout.x {
            return None;
        }
        self.panel_layout
            .sections
            .iter()
            .find(|section| row >= section.top && row <= section.bottom)
            .map(|section| section.section)
    }

    /// Whether `row` is the section's title row, which toggles collapse.
    pub(crate) fn panel_section_header_at(&self, row: usize, column: usize) -> bool {
        if column < self.panel_layout.x {
            return false;
        }
        self.panel_layout
            .sections
            .iter()
            .any(|section| section.top == row)
    }

    /// Whether the docked TODO list is collapsed to its title.
    pub fn todos_pane_collapsed(&self) -> bool {
        self.todos_section.collapsed
    }

    /// Whether the docked sub-agent list is collapsed to its title.
    pub fn subagents_pane_collapsed(&self) -> bool {
        self.subagents_section.collapsed
    }

    /// How far a section's rows are scrolled from the top.
    pub(crate) fn panel_scroll(&self, section: PanelSection) -> usize {
        match section {
            PanelSection::Todos => self.todos_section.scroll,
            PanelSection::Subagents => self.subagents_section.scroll,
            PanelSection::Decisions => self.decisions_section.scroll,
        }
    }

    fn panel_section_state(&mut self, section: PanelSection) -> &mut PanelSectionState {
        match section {
            PanelSection::Todos => &mut self.todos_section,
            PanelSection::Subagents => &mut self.subagents_section,
            PanelSection::Decisions => &mut self.decisions_section,
        }
    }

    /// Collapses or expands a docked section from a click on its title.
    pub(crate) fn toggle_panel_section(&mut self, section: PanelSection) {
        let state = self.panel_section_state(section);
        state.collapsed = !state.collapsed;
        state.scroll = 0;
    }

    /// Records the scroll limit the last frame could use for `section`, clamping
    /// the stored offset so a shrunken list cannot scroll past its end.
    pub(crate) fn set_panel_max_scroll(&mut self, section: PanelSection, max_scroll: usize) {
        let state = self.panel_section_state(section);
        state.max_scroll = max_scroll;
        state.scroll = state.scroll.min(max_scroll);
    }

    /// Scrolls one docked section by `delta` rows, clamped to its content.
    pub(crate) fn scroll_panel_section(&mut self, section: PanelSection, delta: isize) {
        let max = match section {
            PanelSection::Todos => self.todos_section.max_scroll,
            PanelSection::Subagents => self.subagents.len().saturating_mul(2),
            PanelSection::Decisions => {
                let count = self
                    .decisions
                    .items
                    .iter()
                    .filter(|item| item.answer.is_none())
                    .count();
                count
            }
        };
        let state = self.panel_section_state(section);
        if state.collapsed {
            return;
        }
        state.scroll = (state.scroll as isize + delta).clamp(0, max as isize) as usize;
    }

    /// Whether any sub-agent row is still running.
    pub fn has_running_subagent(&self) -> bool {
        self.subagents
            .iter()
            .any(|row| matches!(row.status, SubagentStatus::Running))
    }

    /// Whether the model has a TODO list. The renderer still hides the pane on a
    /// terminal too narrow for a side-by-side split.
    pub fn todos_panel(&self) -> bool {
        self.todos.total > 0
    }

    /// Replaces the TODO list; an empty list closes the pane.
    pub fn set_todos(&mut self, todos: Todos) {
        if todos.total == 0 {
            self.todos_section = PanelSectionState::default();
        }
        self.todos = todos;
    }

    /// Whether any sub-agent row exists.
    pub fn subagents_panel(&self) -> bool {
        !self.subagents.is_empty()
    }

    /// Whether the model has any decisions.
    pub fn decisions_panel(&self) -> bool {
        self.decisions.pending > 0
    }

    /// Whether the docked decisions section is collapsed to its title.
    pub fn decisions_pane_collapsed(&self) -> bool {
        self.decisions_section.collapsed
    }

    pub fn shell_picker(&self) -> Option<&ShellPicker> {
        self.shells_panel.as_ref()
    }

    /// The active agent creation form, if any.
    pub fn agent_form(&self) -> Option<&AgentForm> {
        self.agent_form.as_ref()
    }

    /// The active agent creation form, if any (mutable).
    pub fn agent_form_mut(&mut self) -> Option<&mut AgentForm> {
        self.agent_form.as_mut()
    }

    /// Whether AI generation of the system prompt is in flight.
    pub fn agent_form_needs_generation(&self) -> bool {
        matches!(
            self.agent_form.as_ref(),
            Some(form) if form.step == AgentFormStep::Generate && form.generating
        )
    }

    /// Sets the AI-generated system prompt and advances the form to Review.
    pub fn set_agent_generated_prompt(&mut self, prompt: impl Into<String>) {
        let prompt = prompt.into();
        if self.agent_form.is_none() {
            return;
        }
        self.set_input(prompt.clone());
        let Some(form) = self.agent_form.as_mut() else {
            return;
        };
        form.system_prompt = prompt;
        form.generating = false;
        form.step = AgentFormStep::Review;
    }

    /// Takes the completed agent form and returns the `Agent` to save.
    pub fn take_agent_form(&mut self) -> Option<agents::Agent> {
        let form = self.agent_form.as_ref()?;
        if form.step != AgentFormStep::Done {
            return None;
        }
        let mut agent = match agents::Agent::new(&form.name, &form.system_prompt, &form.description)
        {
            Ok(agent) => agent,
            Err(_) => {
                // Unreachable: the name is validated before the form advances.
                self.cancel_agent_form();
                return None;
            }
        };
        agent.model = form.model.clone();
        agent.provider = form.provider.clone();
        agent.permissions = form.permissions.clone();
        self.cancel_agent_form();
        Some(agent)
    }

    /// Whether an overlay is open. The docked TODO pane is not one.
    pub fn has_overlay(&self) -> bool {
        self.permission.is_some()
            || self.admin.is_some()
            || self.decision_prompt.is_some()
            || self.agent_form.is_some()
            || self.picker.is_some()
            || self.shells_panel.is_some()
    }

    /// The open permission prompt, if a tool is waiting for an answer.
    pub fn permission_prompt(&self) -> Option<&PermissionPrompt> {
        self.permission.as_ref()
    }

    /// The open administrative prompt, if `request_admin` is waiting.
    pub fn admin_prompt(&self) -> Option<&AdminPrompt> {
        self.admin.as_ref()
    }

    /// Opens an administrative prompt, taking the screen from other overlays.
    ///
    /// The permission band is closed here on purpose: only one of the two can be
    /// answered at a time, and a `y` meant for a tool call must never land on an
    /// administrative request (or the reverse).
    pub fn show_admin_request(
        &mut self,
        operation: impl Into<String>,
        target: impl Into<String>,
        reason: impl Into<String>,
        runs: bool,
    ) {
        self.permission = None;
        self.decision_prompt = None;
        self.picker = None;
        self.shells_panel = None;
        self.agent_form = None;
        self.command_dismissed = true;
        self.mention_dismissed = true;
        self.admin = Some(AdminPrompt {
            operation: AdminPrompt::sanitize(&operation.into()),
            target: AdminPrompt::sanitize(&target.into()),
            reason: AdminPrompt::sanitize(&reason.into()),
            stage: AdminStage::Reviewing,
            runs,
        });
    }

    /// Closes the administrative prompt once it has been answered.
    pub fn clear_admin_prompt(&mut self) {
        self.admin = None;
    }

    /// Moves an open administrative prompt to its second phase (`r`).
    pub fn admin_begin_waiting(&mut self) {
        if let Some(prompt) = self.admin.as_mut() {
            prompt.begin_waiting();
        }
    }

    /// Opens a permission prompt, taking the screen from other overlays.
    pub fn show_permission(&mut self, tool: impl Into<String>, summary: impl Into<String>) {
        self.show_permission_with_grant(tool, summary, "");
    }

    /// Opens a permission prompt and says what the session grant would cover.
    pub fn show_permission_with_grant(
        &mut self,
        tool: impl Into<String>,
        summary: impl Into<String>,
        grant: impl Into<String>,
    ) {
        self.show_permission_wide(tool, summary, grant, "");
    }

    /// Opens a permission prompt with a warning about allowing it.
    pub fn show_permission_wide(
        &mut self,
        tool: impl Into<String>,
        summary: impl Into<String>,
        grant: impl Into<String>,
        warning: impl Into<String>,
    ) {
        self.picker = None;
        self.shells_panel = None;
        self.agent_form = None;
        self.command_dismissed = true;
        self.mention_dismissed = true;
        self.permission = Some(PermissionPrompt {
            tool: tool.into(),
            summary: summary.into(),
            grant: grant.into(),
            cache_visible: std::cell::Cell::new(false),
            cache: None,
            warning: warning.into(),
        });
    }

    /// Starts the agent creation form on its own screen.
    pub fn start_agent_form(&mut self) {
        self.shells_panel = None;
        self.picker = None;
        self.clear_input();
        self.agent_form = Some(AgentForm::start());
    }

    /// Cancels the agent creation form and drops any text typed into it.
    pub fn cancel_agent_form(&mut self) {
        self.agent_form = None;
        self.clear_input();
    }

    pub fn picker(&self) -> Option<&Picker> {
        self.picker.as_ref()
    }

    pub fn tick_count(&self) -> u64 {
        self.tick
    }

    /// Supplies the slash commands shown by the input autocomplete.
    pub fn set_commands(&mut self, commands: Vec<CommandEntry>) {
        self.commands = commands;
        self.command_selected = 0;
        self.command_dismissed = false;
    }

    /// Supplies the verbs a command accepts, keyed by command name.
    pub fn set_subcommands(&mut self, subcommands: Vec<(String, Vec<CommandEntry>)>) {
        self.subcommands = subcommands;
    }

    /// Supplies the installed skill names offered while typing `/skill:<name>`.
    pub fn set_skills(&mut self, skills: Vec<CommandEntry>) {
        self.skills = skills;
    }

    /// Supplies the agents, files, and directories offered after `@`.
    pub fn set_mentions(&mut self, mentions: Vec<MentionSuggestion>) {
        self.mentions = mentions;
        self.mention_selected = 0;
        self.mention_dismissed = false;
    }

    /// The current `/prefix` query, if the cursor is in the command name.
    pub(super) fn command_query(&self) -> Option<&str> {
        let rest = self.input.trim_start().strip_prefix('/')?;
        if rest.chars().any(char::is_whitespace) {
            return None;
        }
        Some(rest)
    }

    /// The verb being typed after a command that has subcommands, with that
    /// command's index. Only one partial word counts, so `/mcp add io` closes the
    /// menu and Enter submits.
    pub(super) fn subcommand_query(&self) -> Option<(usize, &str)> {
        let rest = self.input.trim_start().strip_prefix('/')?;
        let (command, partial) = rest.split_once(char::is_whitespace)?;
        if command.is_empty() || partial.chars().any(char::is_whitespace) {
            return None;
        }
        let index = self
            .subcommands
            .iter()
            .position(|(name, _)| name.strip_prefix('/') == Some(command))?;
        Some((index, partial))
    }

    /// The partial skill name while the user types `/skill:<name>`.
    pub(super) fn skill_query(&self) -> Option<&str> {
        let rest = self.input.trim_start().strip_prefix("/skill")?;
        let rest = match rest.strip_prefix(':') {
            Some(after) => after,
            None if rest.is_empty() => return None,
            None => rest.strip_prefix(' ')?,
        };
        if rest.chars().any(char::is_whitespace) {
            return None;
        }
        Some(rest)
    }

    /// Sets whether the composer is collecting a literal provider model ID.
    pub fn set_provider_model_input(&mut self, active: bool) {
        self.provider_model_input = active;
        self.command_dismissed = true;
        self.mention_dismissed = true;
    }

    /// Whether the composer is collecting a literal provider model ID.
    pub fn provider_model_input(&self) -> bool {
        self.provider_model_input
    }

    /// The filtered command list for the current input, or `None` to hide the menu.
    /// While a `/skill:` argument is being typed, the list switches to the
    /// installed skill names so the user can pick instead of typing them; after
    /// `/mcp ` it switches to that command's verbs for the same reason.
    pub fn command_menu(&self) -> Option<CommandMenu<'_>> {
        if self.command_dismissed
            || self.picker.is_some()
            || self.shells_panel.is_some()
            || self.agent_form.is_some()
        {
            return None;
        }
        if let Some(query) = self.skill_query() {
            return self.skill_menu(query);
        }
        if let Some((index, partial)) = self.subcommand_query() {
            return self.subcommand_menu(index, partial);
        }
        let query = self.command_query()?.to_ascii_lowercase();
        let mut scored: Vec<(i32, usize, &CommandEntry)> = self
            .commands
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                let name = entry.name.strip_prefix('/').unwrap_or(&entry.name);
                fuzzy_score(name, &query).map(|score| (score, index, entry))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        let items: Vec<&CommandEntry> = scored.into_iter().map(|(_, _, entry)| entry).collect();
        if items.is_empty() {
            return None;
        }
        let selected = self.command_selected.min(items.len() - 1);
        Some(CommandMenu { items, selected })
    }

    /// The rows for one command's verbs, ranked the same way as command names.
    fn subcommand_menu(&self, index: usize, partial: &str) -> Option<CommandMenu<'_>> {
        let (_, entries) = self.subcommands.get(index)?;
        let query = partial.to_ascii_lowercase();
        let mut scored: Vec<(i32, usize, &CommandEntry)> = entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                fuzzy_score(&entry.name, &query).map(|score| (score, index, entry))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        let items: Vec<&CommandEntry> = scored.into_iter().map(|(_, _, entry)| entry).collect();
        if items.is_empty() {
            return None;
        }
        let selected = self.command_selected.min(items.len() - 1);
        Some(CommandMenu { items, selected })
    }

    /// The `/skill:` picker rows.
    pub(super) fn skill_menu(&self, query: &str) -> Option<CommandMenu<'_>> {
        let query = query.to_ascii_lowercase();
        let mut scored: Vec<(i32, usize, &CommandEntry)> = self
            .skills
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                fuzzy_score(&entry.name, &query).map(|score| (score, index, entry))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        let items: Vec<&CommandEntry> = scored.into_iter().map(|(_, _, entry)| entry).collect();
        if items.is_empty() {
            return None;
        }
        let selected = self.command_selected.min(items.len() - 1);
        Some(CommandMenu { items, selected })
    }

    /// The `@` palette rows for the token the cursor sits in. `None` hides the
    /// menu when the cursor is not in a mention, nothing matches, an overlay is
    /// open, or Esc dismissed it.
    ///
    /// Unlike the command palette this ignores the whole input and looks only at
    /// the cursor's token, so `explain @src/ma` suggests paths while the prose
    /// around it stays untouched.
    pub fn mention_menu(&self) -> Option<MentionMenu<'_>> {
        if self.mention_dismissed
            || self.picker.is_some()
            || self.shells_panel.is_some()
            || self.agent_form.is_some()
        {
            return None;
        }
        if self.input.trim_start().starts_with('/') {
            return None;
        }
        let query = mentions::mention_at(&self.input, self.cursor)?;
        let items = mentions::suggest(&query, &self.mentions);
        if items.is_empty() {
            return None;
        }
        let selected = self.mention_selected.min(items.len() - 1);
        Some(MentionMenu {
            items,
            selected,
            start: query.start,
            quoted: query.quoted,
        })
    }

    /// Replaces the token under the cursor with the chosen mention, quoting a
    /// target that contains a space.
    pub(super) fn complete_mention(&mut self, target: &str, start: usize, quoted: bool) {
        let end = self.cursor;
        let mut text = if quoted || target.contains(' ') {
            format!("@\"{}\"", target)
        } else {
            format!("@{}", target)
        };
        // A skill mention is an invocation and needs a task after it; a path or
        // an `@mcp:` mention does not.
        if target.starts_with("skill:") {
            text.push(' ');
        }
        self.replace_range(start, end, &text);
        self.mention_dismissed = true;
        self.mention_selected = 0;
    }

    /// Replaces characters `start..=end` with `text`, cursor after it.
    pub(super) fn replace_range(&mut self, start: usize, end: usize, text: &str) {
        let start_byte = self.byte_index(start);
        let end_byte = self.byte_index(end);
        self.input.replace_range(start_byte..end_byte, text);
        self.cursor = start + text.chars().count();
        self.input_changed();
    }

    pub(super) fn complete_command(&mut self, name: &str, arguments: &str) {
        let text = if arguments.trim().is_empty() {
            name.to_string()
        } else {
            format!("{name} ")
        };
        self.set_input(text);
        self.command_selected = 0;
        let keeps_menu = self.input.trim_start().starts_with("/skill")
            || self
                .subcommands
                .iter()
                .any(|(command, subs)| command == name.trim() && !subs.is_empty());
        if !keeps_menu {
            self.command_dismissed = true;
        }
    }

    /// The command line that completes `name` after the command at `index`.
    pub(super) fn subcommand_completion(&self, index: usize, name: &str) -> Option<String> {
        let (command, _) = self.subcommands.get(index)?;
        Some(format!("{command} {name}"))
    }

    /// Replaces the partial verb after `index`'s command with the selected one.
    /// The trailing space ends the verb token, so the next Enter runs it.
    pub(super) fn complete_subcommand(&mut self, index: usize, name: &str) {
        let Some(text) = self.subcommand_completion(index, name) else {
            return;
        };
        self.set_input(format!("{text} "));
        self.command_selected = 0;
    }

    /// Replaces the partial skill name with the selected one. The trailing space
    /// is deliberate: without it the palette keeps matching the name itself.
    pub(super) fn complete_skill(&mut self, name: &str) {
        self.set_input(format!("/skill:{} ", name));
        self.command_selected = 0;
        self.command_dismissed = false;
    }

    /// Editing the input re-arms the menus and selects the top match again.
    pub(super) fn input_changed(&mut self) {
        self.command_selected = 0;
        self.command_dismissed = false;
        self.mention_selected = 0;
        self.mention_dismissed = false;
    }
}
