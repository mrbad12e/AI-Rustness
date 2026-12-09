//! The observer channel: what a running turn reports while it works.

/// Receives human-visible output while a turn runs.
///
/// The REPL uses `PrintObserver` for plain stdout; the TUI forwards these calls
/// into its transcript instead. Every method is a no-op by default, so a caller
/// implements only what it cares about and adding one never breaks an
/// implementor.
pub trait ChatObserver: Send {
    /// A complete reasoning block (non-streaming responses).
    fn thinking(&mut self, _text: &str) {}
    /// Reasoning text received while a response streams.
    fn thinking_delta(&mut self, _text: &str) {}
    /// Ends the streamed reasoning block, if one was opened.
    fn thinking_end(&mut self) {}
    /// A complete assistant message (non-streaming responses).
    fn assistant(&mut self, _text: &str) {}
    /// Assistant text received while a response streams.
    fn assistant_delta(&mut self, _text: &str) {}
    /// Ends the streamed assistant block, if one was opened.
    fn assistant_end(&mut self) {}
    /// A tool request, emitted before the tool runs.
    fn tool_call(&mut self, _name: &str, _arguments: &str) {}
    fn tool_result(&mut self, _name: &str, _text: &str, _is_error: bool) {}
    fn error(&mut self, _text: &str) {}
    fn warning(&mut self, _text: &str) {}
    /// A neutral status note (e.g. the result of `/compact`).
    fn info(&mut self, _text: &str) {}

    /// A message the user typed while the model was already working.
    ///
    /// It was inserted into the running turn, so the UI can show it where the
    /// model actually read it instead of at the bottom of the transcript.
    fn steering(&mut self, _text: &str) {}

    /// Announces that the streamed output which follows comes from the given
    /// attribution (for example `[subagent:explorer]`).
    ///
    /// Called once at the start of a block, never once per delta, so the label is
    /// not mistaken for the parent session's own output.
    fn attribution(&mut self, _who: &str) {}

    /// Ends the attributed block opened by [`ChatObserver::attribution`];
    /// anything reported after this belongs to the parent session again.
    fn attribution_end(&mut self) {}

    /// A sub-agent run has started.
    ///
    /// The observer owns exactly one [`SubagentInfo`] per run, which is what makes
    /// it child-scoped: every event that follows belongs to this child until
    /// [`ChatObserver::subagent_finished`] closes it out.
    fn subagent_started(&mut self, _child: &SubagentInfo) {}

    /// One structured event from a running child, mirroring what the parent's
    /// observer would otherwise only see as labelled text.
    fn subagent_event(&mut self, _event: &SubagentEvent) {}

    /// The child run has ended, exactly once.
    ///
    /// This is the only "done" signal: it carries the run's step count and the
    /// reason it stopped early, so a UI that tracks the child closes the row here
    /// rather than reconstructing the end from a stream of events.
    fn subagent_finished(&mut self, _child: &SubagentInfo, _steps: usize, _stopped: Option<&str>) {}
}

/// Identity of one delegated child session.
///
/// An observer owns exactly one per run, so a child-scoped observer never mixes
/// events from two different delegations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubagentInfo {
    pub id: String,
    pub agent: String,
    pub provider: String,
    pub model: String,
    pub task: String,
}

impl SubagentInfo {
    /// How this child is named inside the *parent's* transcript:
    /// `subagent:<agent>`, or bare `subagent` for an unnamed run.
    pub fn label(&self) -> String {
        if self.agent.is_empty() {
            "subagent".to_string()
        } else {
            format!("subagent:{}", self.agent)
        }
    }

    /// A tool call from this child, labelled so the parent's transcript says
    /// whose it was: `subagent:<agent>:<tool>`.
    pub fn tool_label(&self, tool: &str) -> String {
        format!("{}:{}", self.label(), tool)
    }

    /// The bracket a report prefixes this child's text with: `[subagent:<agent>]`.
    pub fn bracket(&self) -> String {
        format!("[{}]", self.label())
    }
}

/// A structured event from a running sub-agent, for the observer channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubagentEvent {
    ToolCall { tool: String, detail: String },
    Message { text: String },
    Warning { text: String },
}

impl SubagentEvent {
    pub fn tool_call(tool: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::ToolCall {
            tool: tool.into(),
            detail: detail.into(),
        }
    }

    pub fn message(text: impl Into<String>) -> Self {
        Self::Message { text: text.into() }
    }

    pub fn warning(text: impl Into<String>) -> Self {
        Self::Warning { text: text.into() }
    }
}
