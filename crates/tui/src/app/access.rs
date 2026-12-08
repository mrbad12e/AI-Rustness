use super::*;

impl App {
    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Mutable access so the renderer can memoize each entry's wrapped lines.
    ///
    /// Deliberately narrow: the caller is the draw path, which only ever writes
    /// the layout cache. Anything that changes an entry's text or collapse state
    /// must invalidate it (see `Entry::invalidate_layout`).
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
        self.scroll
    }

    pub fn follow(&self) -> bool {
        self.follow
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn last_revision(&self) -> u64 {
        self.last_revision
    }

    pub fn last_max_scroll(&self) -> usize {
        self.last_max_scroll
    }

    pub fn busy(&self) -> bool {
        self.busy
    }

    /// Whether the current busy turn has started writing its answer (as opposed
    /// to still thinking or calling tools). Used to decide whether a steering
    /// message should cut the answer short.
    pub fn streaming_answer(&self) -> bool {
        self.answer_started
    }

    pub fn thinking(&self) -> bool {
        self.thinking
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

    pub fn context_usage(&self) -> Option<&ContextUsage> {
        self.context_usage.as_ref()
    }

    /// Whether `Ctrl-O` has expanded tool output.
    pub fn shows_tool_output(&self) -> bool {
        self.show_tool_output
    }

    pub fn shells(&self) -> &Shells {
        &self.shells
    }

    /// How many background shells are still running.
    pub fn running_shells(&self) -> usize {
        self.shells.running()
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

    /// Opens a decision modal and resets the cursor to the first option.
    /// It takes over the screen from other overlays so the answer cannot be
    /// typed into something else by accident.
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

    /// Ticks or unticks the option under the cursor. No-op unless the open
    /// prompt is multiple-select, so Space stays free on other screens.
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

    /// The entries the main panel currently draws: the focused child's
    /// transcript, or the session's own.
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

    /// Focuses a child's transcript, or returns to the session transcript when
    /// the same child is focused again.
    pub fn toggle_focus(&mut self, id: &str) {
        if self.focused_child.as_deref() == Some(id) {
            self.focused_child = None;
        } else if self.subagents.iter().any(|row| row.id == id) {
            self.focused_child = Some(id.to_string());
        } else {
            return;
        }
        // Each view keeps no scroll state of its own; opening one starts at the
        // newest output, which is what a reader wanting to watch it expects.
        self.scroll = 0;
        self.follow = true;
        self.revision = self.revision.wrapping_add(1);
    }

    /// Returns the main panel to the session transcript.
    pub fn focus_main(&mut self) {
        if self.focused_child.take().is_some() {
            self.scroll = 0;
            self.follow = true;
            self.revision = self.revision.wrapping_add(1);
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

    /// One entry of the transcript currently on screen (the focused child's,
    /// or the session's own), matching what the renderer numbered in
    /// `row_to_entry`.
    pub(crate) fn transcript_entry(&self, index: usize) -> Option<&Entry> {
        match self.focused_child.as_deref() {
            Some(id) if self.child_entries.contains_key(id) => {
                self.child_entries.get(id)?.get(index)
            }
            _ => self.entries.get(index),
        }
    }

    /// The docked-column geometry recorded by the last frame. Only the
    /// render-module tests inspect it directly; input goes through
    /// `panel_section_at`.
    #[cfg(test)]
    pub(crate) fn panel_layout(&self) -> &PanelLayout {
        &self.panel_layout
    }

    /// Replaces the docked-column geometry after a frame is drawn.
    pub(crate) fn set_panel_layout(&mut self, layout: PanelLayout) {
        self.panel_layout = layout;
    }

    /// Which docked section contains `(row, column)`, if the pane is visible
    /// there. Columns left of the pane (the transcript and separator) return
    /// `None`, so transcript clicks and scrolling keep working beside it.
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

    /// Collapses or expands a docked section from a click on its title. A
    /// collapsed section cannot be scrolled, so its offset is dropped; an
    /// expanded one starts at the top.
    pub(crate) fn toggle_panel_section(&mut self, section: PanelSection) {
        let state = self.panel_section_state(section);
        state.collapsed = !state.collapsed;
        state.scroll = 0;
        self.revision = self.revision.wrapping_add(1);
    }

    /// Records the scroll limit the last frame could use for `section`.
    ///
    /// A section whose rows wrap (the TODO list) has more rows than items, so
    /// its limit cannot be derived from the item count: the renderer knows the
    /// real row count and reports it here. The stored offset is clamped as a
    /// side effect, so a shrunken list cannot keep a scroll position past its
    /// end.
    pub(crate) fn set_panel_max_scroll(&mut self, section: PanelSection, max_scroll: usize) {
        let state = self.panel_section_state(section);
        state.max_scroll = max_scroll;
        state.scroll = state.scroll.min(max_scroll);
    }

    /// Scrolls one docked section by `delta` rows, clamped to its content.
    /// Collapsed sections ignore the wheel instead of hiding more content.
    pub(crate) fn scroll_panel_section(&mut self, section: PanelSection, delta: isize) {
        let max = match section {
            // The renderer reports the exact limit for a wrapped list.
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

    /// Whether the docked TODO pane should be drawn: it is ambient, appearing
    /// exactly while the model has a list.
    ///
    /// This is the ambient state, not the layout: the renderer still hides it
    /// on terminals too narrow for a side-by-side split.
    pub fn todos_panel(&self) -> bool {
        self.todos.total > 0
    }

    /// Replaces the TODO list. An empty list returns the pane to ambient, so it
    /// cannot sit open on nothing after the model clears its plan; a later list
    /// appears again without a keypress.
    pub fn set_todos(&mut self, todos: Todos) {
        if todos.total == 0 {
            // An empty list drops the previous collapse/scroll state, so the
            // model's next plan starts visible at its first item.
            self.todos_section = PanelSectionState::default();
        }
        self.todos = todos;
    }

    /// Whether the docked sub-agent section should be drawn: ambient, like the
    /// TODO pane, and hidden by the renderer on too-narrow terminals.
    pub fn subagents_panel(&self) -> bool {
        !self.subagents.is_empty()
    }

    /// Whether the docked decisions section should be drawn: ambient while the
    /// model has pending decisions, hidden on too-narrow terminals.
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

    /// Returns `true` when the form is at the Generate step and AI generation
    /// is in flight (waiting for the caller to produce a system prompt).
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
        // Keep the editable buffer in sync so back-navigating to the Generate
        // step shows the generated text instead of an empty field.
        self.set_input(prompt.clone());
        let Some(form) = self.agent_form.as_mut() else {
            return;
        };
        form.system_prompt = prompt;
        form.generating = false;
        form.step = AgentFormStep::Review;
    }

    /// Takes the completed agent form and returns the `Agent` to save.
    /// Returns `None` unless the form is at the Done step.
    pub fn take_agent_form(&mut self) -> Option<agents::Agent> {
        let form = self.agent_form.as_ref()?;
        if form.step != AgentFormStep::Done {
            return None;
        }
        let mut agent = match agents::Agent::new(&form.name, &form.system_prompt, &form.description) {
            Ok(agent) => agent,
            Err(_) => {
                // The name is validated before the form can advance, so this is
                // unreachable in practice. Drop the form anyway instead of
                // leaving it stuck on Done with nothing left to save.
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

    /// Returns `true` when an agent form, picker, shells panel, or permission
    /// prompt is open. The docked TODO pane is not an overlay: transcript
    /// clicks and the other overlay-gated behaviours must keep working while the
    /// model has a plan.
    pub fn has_overlay(&self) -> bool {
        self.permission.is_some()
            || self.decision_prompt.is_some()
            || self.agent_form.is_some()
            || self.picker.is_some()
            || self.shells_panel.is_some()
    }

    /// The open permission prompt, if a tool is waiting for an answer.
    pub fn permission_prompt(&self) -> Option<&PermissionPrompt> {
        self.permission.as_ref()
    }

    /// Opens a permission prompt. It takes over the screen from other overlays
    /// so the answer cannot be typed into something else by accident.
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

    /// Opens a permission prompt, spelling out a consequence of allowing it that
    /// the summary cannot express (see `ApprovalRequest::warning`).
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

    /// Supplies the verbs a command accepts, so `/mcp ` can complete `search`,
    /// `add`, and the rest instead of leaving the user to remember them. Keys
    /// are the command names (`/mcp`); commands with no entry keep their old
    /// name-only behaviour.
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

    /// The verb being typed after a command that has subcommands, with the
    /// index of that command's entry in `self.subcommands`.
    ///
    /// Only a command word followed by one partial word counts, so the menu
    /// disappears as soon as the argument after the verb starts (`/mcp add io`),
    /// which is what keeps Enter working as "submit" there.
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

    /// The partial skill name while the user types `/skill:<name>` or
    /// `/skill <name>`, so installed skills can be picked from the palette
    /// instead of typed from memory.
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

    /// Filters the command list for the current input. `None` hides the menu
    /// when the input is not a command, no command matches, or Esc dismissed it.
    /// While a `/skill:` argument is being typed, the list switches to the
    /// installed skill names so the user can pick instead of typing them; after
    /// `/mcp ` it switches to that command's verbs for the same reason.
    pub fn command_menu(&self) -> Option<CommandMenu<'_>> {
        if self.command_dismissed || self.picker.is_some() || self.shells_panel.is_some() || self.agent_form.is_some() {
            return None;
        }
        if let Some(query) = self.skill_query() {
            return self.skill_menu(query);
        }
        if let Some((index, partial)) = self.subcommand_query() {
            return self.subcommand_menu(index, partial);
        }
        let query = self.command_query()?.to_ascii_lowercase();
        // Rank exact/prefix matches above looser subsequence matches, keeping
        // the catalog order as the tie-breaker so the list is stable.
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
        let items: Vec<&CommandEntry> = scored
            .into_iter()
            .map(|(_, _, entry)| entry)
            .collect();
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
        let items: Vec<&CommandEntry> = scored
            .into_iter()
            .map(|(_, _, entry)| entry)
            .collect();
        if items.is_empty() {
            return None;
        }
        let selected = self.command_selected.min(items.len() - 1);
        Some(CommandMenu { items, selected })
    }

    /// The `/skill:` picker rows: installed skill names with their descriptions.
    /// A name starting with the typed text ranks first, then substring matches.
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
        let items: Vec<&CommandEntry> = scored
            .into_iter()
            .map(|(_, _, entry)| entry)
            .collect();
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
        // A slash command is never an `@` mention; keep the two palettes from
        // fighting over the input.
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

    /// Replaces the token under the cursor with the chosen mention, quoting the
    /// target when it contains a space so the tokenizer finds it again.
    ///
    /// Takes the pieces it needs by value so the caller is free to hold a menu
    /// borrow while calling it.
    pub(super) fn complete_mention(&mut self, target: &str, start: usize, quoted: bool) {
        // The token runs to the cursor; a quoted token also consumed the opening
        // quote, which `start` points at.
        let end = self.cursor;
        let mut text = if quoted || target.contains(' ') {
            format!("@\"{}\"", target)
        } else {
            format!("@{}", target)
        };
        // A skill mention is an invocation and needs a task after it (`@skill:swarm
        // <task>`), so a completed skill gets a trailing space the same way a
        // slash command with arguments does. A path or an MCP server does not: a
        // path may still be extended, and an `@mcp:` mention takes no argument.
        if target.starts_with("skill:") {
            text.push(' ');
        }
        self.replace_range(start, end, &text);
        // Completing closes the palette (the next Enter sends the message), the
        // same way a completed command name stops matching itself. Editing the
        // input re-arms it, so a directory target can still be extended.
        self.mention_dismissed = true;
        self.mention_selected = 0;
    }

    /// Replaces characters `start..=end` (character indices) with `text` and
    /// puts the cursor after it.
    pub(super) fn replace_range(&mut self, start: usize, end: usize, text: &str) {
        let start_byte = self.byte_index(start);
        let end_byte = self.byte_index(end);
        self.input.replace_range(start_byte..end_byte, text);
        self.cursor = start + text.chars().count();
        self.input_changed();
    }

    pub(super) fn complete_command(&mut self, name: &str, arguments: &str) {
        // Commands that accept arguments get a trailing space so the user can
        // type them without adding it manually. Argument-less commands are
        // completed exactly and submitted with the next Enter.
        let text = if arguments.trim().is_empty() {
            name.to_string()
        } else {
            format!("{name} ")
        };
        self.set_input(text);
        // A completed command keeps its own list open (so `/skill ` immediately
        // shows the installed skills and `/mcp ` its verbs), but a completed
        // command name must not keep matching itself: the query is reset instead
        // of dismissing.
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

    /// The command line that completes `name` after the command at `index`,
    /// without the trailing space this palette adds when completing.
    pub(super) fn subcommand_completion(&self, index: usize, name: &str) -> Option<String> {
        let (command, _) = self.subcommands.get(index)?;
        Some(format!("{command} {name}"))
    }

    /// Replaces the partial verb after `index`'s command with the selected one.
    ///
    /// The trailing space always follows, even for a verb that takes no
    /// argument: it ends the verb token, so the palette closes and the next
    /// Enter runs the command instead of re-selecting the same word.
    pub(super) fn complete_subcommand(&mut self, index: usize, name: &str) {
        let Some(text) = self.subcommand_completion(index, name) else {
            return;
        };
        self.set_input(format!("{text} "));
        self.command_selected = 0;
    }

    /// Replaces the partial skill name with the selected one, keeping the
    /// `/skill:` form.
    ///
    /// The trailing space is deliberate: `/skill:<name>` alone shows the skill,
    /// and the useful form is `/skill:<name> <task>`. Completing without the
    /// space would leave the palette matching the name itself, so the next
    /// keystroke would be read as more of the name; with the space the user can
    /// type the task straight away.
    pub(super) fn complete_skill(&mut self, name: &str) {
        self.set_input(format!("/skill:{} ", name));
        self.command_selected = 0;
        // Keep the skill list open: the next keystrokes are the task, which
        // dismisses it on the first character anyway (`skill_query` returns
        // `None` once the line contains a space after the name).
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
