use super::*;

/// Bridge the `todo` crate's mutation listener to the TUI's update channel.
///
/// The listener runs inside whichever thread performs the mutation (a tool call
/// runs on a blocking worker), so it only sends a snapshot: the UI parses it and
/// repaints on its own thread, and a disconnected channel is ignored because
/// the alternative is a panic on a thread that is merely finishing a tool call.
pub(super) fn publish_todos(updates_tx: Sender<Update>) {
    let tx = updates_tx;
    todo::todo_api().set_listener(Some(std::sync::Arc::new(move |snapshot| {
        if let Some(todos) = Todos::from_json(&snapshot.to_json()) {
            let _ = tx.send(Update::Todos(todos));
        }
    })));
}

/// Bridge the `decision` crate's mutation listener to the TUI's update channel.
///
/// Mirrors `publish_todos`: the snapshot is opaque JSON, so `chat-tui` stays
/// free of a `decision` model dependency.
pub(super) fn publish_decisions(updates_tx: Sender<Update>) {
    let tx = updates_tx;
    decision::decision_api().set_listener(Some(std::sync::Arc::new(move |snapshot| {
        let raw = snapshot.to_json();
        if let Some(decisions) = tui::Decisions::from_json(&raw) {
            let _ = tx.send(tui::Update::Decisions(decisions));
        }
    })));
}

/// How long a cancelled turn gets to reach its next tool boundary and write
/// its cancellation rows before the future is dropped.
pub(super) const GRACE_PERIOD: std::time::Duration = std::time::Duration::from_secs(5);

pub(super) struct TuiObserver {
    pub(super) tx: Sender<Update>,
    /// The id of the sub-agent run whose events are currently being forwarded,
    /// if any. `DelegationObserver` is child-scoped, so every event between
    /// `subagent_started` and `subagent_finished` belongs to this child.
    pub(super) current_child: Option<String>,
}

impl TuiObserver {
    /// A fresh observer for a step that is not inside a sub-agent run.
    pub(super) fn new(tx: Sender<Update>) -> Self {
        Self {
            tx,
            current_child: None,
        }
    }

    fn send(&self, update: Update) {
        let _ = self.tx.send(update);
    }
}

impl ChatObserver for TuiObserver {
    fn attribution(&mut self, who: &str) {
        self.send(Update::Attribution(who.to_string()));
    }

    fn attribution_end(&mut self) {
        self.send(Update::AttributionEnd);
    }

    fn subagent_started(&mut self, child: &SubagentInfo) {
        self.current_child = Some(child.id.clone());
        self.send(Update::SubagentStarted(tui::SubagentRow {
            id: child.id.clone(),
            agent: child.agent.clone(),
            provider: child.provider.clone(),
            model: child.model.clone(),
            task: child.task.clone(),
            status: tui::SubagentStatus::Running,
            steps: 0,
            last: String::new(),
        }));
    }

    fn subagent_event(&mut self, event: &SubagentEvent) {
        let Some(id) = self.current_child.clone() else {
            return;
        };
        match event {
            SubagentEvent::ToolCall { tool, detail } => {
                self.send(Update::SubagentEvent {
                    id: id.clone(),
                    event: tui::SubagentEventView::ToolCall {
                        tool: tool.clone(),
                        detail: detail.clone(),
                    },
                });
            }
            SubagentEvent::Message { text } => {
                self.send(Update::SubagentEvent {
                    id: id.clone(),
                    event: tui::SubagentEventView::Message {
                        text: text.clone(),
                    },
                });
            }
            SubagentEvent::Warning { text } => {
                self.send(Update::SubagentEvent {
                    id: id.clone(),
                    event: tui::SubagentEventView::Warning {
                        text: text.clone(),
                    },
                });
            }
        }
    }

    fn subagent_finished(&mut self, _child: &SubagentInfo, steps: usize, stopped: Option<&str>) {
        let Some(id) = self.current_child.take() else {
            return;
        };
        self.send(Update::SubagentFinished {
            id,
            steps,
            stopped: stopped.map(str::to_string),
        });
    }

    fn thinking(&mut self, text: &str) {
        self.send(Update::Thinking(text.to_string()));
    }

    fn thinking_delta(&mut self, text: &str) {
        self.send(Update::ThinkingDelta(text.to_string()));
    }

    fn thinking_end(&mut self) {
        self.send(Update::ThinkingEnd);
    }

    fn assistant(&mut self, text: &str) {
        self.send(Update::Assistant(text.to_string()));
    }

    fn assistant_delta(&mut self, text: &str) {
        self.send(Update::AssistantDelta(text.to_string()));
    }

    fn assistant_end(&mut self) {
        self.send(Update::AssistantEnd);
    }

    fn tool_call(&mut self, name: &str, arguments: &str) {
        self.send(Update::ToolCall {
            name: name.to_string(),
            arguments: arguments.to_string(),
        });
    }

    fn tool_result(&mut self, name: &str, text: &str, is_error: bool) {
        self.send(Update::Tool {
            name: name.to_string(),
            text: text.to_string(),
            is_error,
        });
    }

    fn error(&mut self, text: &str) {
        self.send(Update::Error(text.to_string()));
    }

    fn warning(&mut self, text: &str) {
        self.send(Update::Warning(text.to_string()));
    }

    fn steering(&mut self, text: &str) {
        self.send(Update::Steered {
            text: text.to_string(),
        });
    }
}

/// Asks the TUI for permission to run a tool.
///
/// The turn future polls this every 20 ms, so the UI event loop stays live and
/// `y`/`a`/`n` can answer the prompt. `asked` remembers the question currently
/// on screen so the panel appears once per *question* instead of on every poll —
/// a plain "already asked" flag raised the panel for the first `ask` of a turn
/// and then swallowed every later one, leaving the next tool to wait out the
/// 300 s approval timeout with nothing on screen.
pub struct TuiApprover {
    pub(super) tx: Sender<Update>,
    answers: std::sync::mpsc::Receiver<permissions::Approval>,
    /// `(tool, summary)` of the prompt currently displayed, if any.
    asked: Option<(String, String)>,
    /// Keys pressed on the administrative band (`r`, `n`, `c`, `f`, Esc).
    admin_answers: std::sync::mpsc::Receiver<permissions::AdminReply>,
    /// The request whose band is currently displayed, if any.
    admin_asked: Option<permissions::AdminRequest>,
}

impl TuiApprover {
    pub fn new(
        tx: Sender<Update>,
    ) -> (
        Self,
        std::sync::mpsc::Sender<permissions::Approval>,
        std::sync::mpsc::Sender<permissions::AdminReply>,
    ) {
        let (answer_tx, answer_rx) = std::sync::mpsc::channel();
        let (admin_tx, admin_rx) = std::sync::mpsc::channel();
        (
            Self {
                tx,
                answers: answer_rx,
                asked: None,
                admin_answers: admin_rx,
                admin_asked: None,
            },
            answer_tx,
            admin_tx,
        )
    }
}

impl permissions::Approver for TuiApprover {
    /// A full-screen session has a user looking at it, so `os-managed` mode may
    /// start a privileged run here. It is deliberately not a flag the caller can
    /// pass in: only a front end that can actually reach a person opts in.
    fn admin_interactive(&self) -> bool {
        true
    }

    /// Raises the administrative band and waits for the user.
    ///
    /// The two phases are driven by the keys: `r` keeps the band up (the caller's
    /// prompt has already moved to "waiting") and returns `None`, `n` and Esc deny
    /// or cancel, and `c`/`f` report the outcome. A reply that would be wrong for
    /// the phase is refused by the band's own key handling, so this stays a plain
    /// mapping rather than a second state machine.
    fn poll_admin(
        &mut self,
        request: &permissions::AdminRequest,
    ) -> Option<permissions::AdminOutcome> {
        use permissions::{AdminOutcome, AdminReply};
        if let Ok(reply) = self.admin_answers.try_recv() {
            match reply {
                AdminReply::Review => return None,
                AdminReply::Denied => {
                    self.admin_asked = None;
                    return Some(AdminOutcome::Denied);
                }
                AdminReply::Cancelled => {
                    self.admin_asked = None;
                    return Some(AdminOutcome::Cancelled);
                }
                AdminReply::Completed => {
                    self.admin_asked = None;
                    return Some(AdminOutcome::UserReportedCompleted);
                }
                AdminReply::Failed => {
                    self.admin_asked = None;
                    return Some(AdminOutcome::UserReportedFailed);
                }
            }
        }
        if self.admin_asked.as_ref() != Some(request) {
            self.admin_asked = Some(request.clone());
            let _ = self.tx.send(Update::AdminRequest {
                operation: request.operation.label().to_string(),
                target: request.target.clone(),
                reason: request.reason.clone(),
            });
        }
        None
    }

    fn poll(
        &mut self,
        request: &permissions::ApprovalRequest<'_>,
    ) -> Option<permissions::Approval> {
        if let Some(answer) = self.answers.try_recv().ok() {
            // The panel that produced this answer is gone; the next question
            // (this one again, after a denial, or a different tool in the same
            // turn) has to raise a fresh one.
            self.asked = None;
            return Some(answer);
        }

        let question = (request.tool.to_string(), request.summary());
        if self.asked.as_ref() != Some(&question) {
            self.asked = Some(question.clone());
            let _ = self.tx.send(Update::Permission {
                tool: question.0,
                summary: question.1,
                grant: request.grant_summary(),
                warning: request.warning().unwrap_or_default(),
            });
        }
        None
    }
}

/// Asks the TUI for an answer to a pending decision.
///
/// The turn future polls this every 20 ms, so the UI event loop stays live and
/// the user can pick an option from the modal or type free text. `asked`
/// remembers the decision id currently on screen so the modal appears once per
/// *decision* instead of on every poll — the responder is re-entered every 25
/// ms while `ask_and_wait` waits, and without this guard the channel would be
/// flooded with the same prompt.
///
/// `DecisionResponder::respond` takes `&self`, not `&mut self`, so the asked
/// guard and the answer channel live behind interior mutability.
pub struct TuiDecisionResponder {
    tx: Sender<Update>,
    answers: std::sync::Mutex<std::sync::mpsc::Receiver<usize>>,
    /// The id of the decision whose prompt is currently displayed, if any.
    asked: std::sync::Mutex<Option<String>>,
    /// Free-text answer waiting to be delivered to `ask_and_wait`. `None`
    /// until the user typed `DecideFree` on the input line.
    free_text: std::sync::Mutex<Option<String>>,
    /// Indices ticked for a `multiple_ask` prompt, waiting to be delivered.
    /// `None` until the user submitted with `DecideMulti`.
    multi: std::sync::Mutex<Option<Vec<usize>>>,
}

impl TuiDecisionResponder {
    pub fn new(tx: Sender<Update>) -> (std::sync::Arc<Self>, std::sync::mpsc::Sender<usize>) {
        let (answer_tx, answer_rx) = std::sync::mpsc::channel();
        (
            std::sync::Arc::new(Self {
                tx,
                answers: std::sync::Mutex::new(answer_rx),
                asked: std::sync::Mutex::new(None),
                free_text: std::sync::Mutex::new(None),
                multi: std::sync::Mutex::new(None),
            }),
            answer_tx,
        )
    }

    /// Stores free text typed on the input line while the decision modal is
    /// open, so the next `respond` call can persist it as the decision's
    /// answer.
    pub fn set_free_text(&self, text: String) {
        let _ = self.free_text.lock().unwrap().replace(text);
    }

    /// Stores the set ticked in a `multiple_ask` prompt, so the next `respond`
    /// call can persist it. An empty set is ignored: the modal refuses to
    /// submit nothing, so an empty set here is not a choice.
    pub fn set_multi(&self, indices: Vec<usize>) {
        if indices.is_empty() {
            return;
        }
        let _ = self.multi.lock().unwrap().replace(indices);
    }
}

impl decision::DecisionResponder for TuiDecisionResponder {
    fn respond(&self, request: &decision::DecisionRequest<'_>) -> Option<decision::DecisionReply> {
        // Raise the modal once per decision id: `poll`/`respond` re-enters
        // every 25 ms while `ask_and_wait` waits, and without this guard the
        // same prompt would flood the channel.
        let mut asked = self.asked.lock().unwrap();
        let already = asked.as_deref() == Some(request.id);
        if !already {
            *asked = Some(request.id.to_string());
        }
        drop(asked);
        if !already {
            let _ = self.tx.send(tui::Update::DecisionPrompt(tui::DecisionPrompt {
                id: request.id.to_string(),
                question: request.question.to_string(),
                options: request.options.to_vec(),
                context: request.context.to_string(),
                multiple: request.multiple,
            }));
        }

        // A set ticked in a multiple prompt.
        if let Some(indices) = self.multi.lock().unwrap().take() {
            return Some(decision::DecisionReply::Many(indices));
        }

        // A numbered option arrived first.
        if let Ok(answer) = self.answers.lock().unwrap().try_recv() {
            return Some(decision::DecisionReply::One(answer));
        }

        // Free text typed on the input line while the modal was open. Returned
        // as a reply now that the trait carries one: the previous version
        // persisted the text and returned `None`, relying on the wait loop to
        // notice it on the next poll.
        if let Some(text) = self.free_text.lock().unwrap().take() {
            if !text.is_empty() {
                return Some(decision::DecisionReply::Text(text));
            }
        }

        None
    }
}

/// The session's provider-reported window, or the conservative fallback for
/// sessions created before metadata detection (or providers that omit it).
fn session_context_window(session: &Session) -> usize {
    usize::try_from(session.context_window)
        .ok()
        .filter(|window| *window > 0)
        .unwrap_or(context::DEFAULT_CONTEXT_WINDOW)
}

impl ChatSession<'_> {
    /// The session's provider-reported window, or the conservative fallback for
    /// sessions created before metadata detection (or providers that omit it).
    fn window(&self) -> usize {
        session_context_window(&self.session)
    }

    /// Updates only the status-line gauge, without warning or triggering anything.
    pub(super) fn update_context_gauge(&mut self) -> context::ContextUsage {
        let usage = context::ContextUsage::new(
            context::estimate_tokens(&self.history),
            self.window(),
        );
        // The UI crate has its own level enum so it stays independent of `context`.
        let level = match usage.level() {
            context::ContextLevel::Normal => ContextLevel::Normal,
            context::ContextLevel::Warning => ContextLevel::Warning,
            context::ContextLevel::Critical => ContextLevel::Critical,
        };
        self.app().apply(Update::ContextUsage(ContextUsage {
            text: usage.label(),
            level,
        }));
        usage
    }

    /// Updates the gauge and warns once per severity crossing. Dropping back to
    /// normal (after a compaction, say) re-arms the warning for later.
    /// Returns `true` when usage just crossed upward into a warning level.
    pub(super) fn refresh_context_usage(
        &mut self,
        alert: &mut context::ContextAlert,
    ) -> bool {
        let usage = self.update_context_gauge();
        let Some(level) = alert.observe(usage.level()) else {
            return false;
        };
        // Compaction needs an older user turn to summarize. A single-turn session
        // (for example one giant tool result) has nowhere to split, so promising
        // to compact would only produce a "nothing to compact" no-op.
        if context::split_index(&self.history, context::thresholds().keep_recent).is_none() {
            let headline = match level {
                context::ContextLevel::Critical => "Context is almost full",
                _ => "Context is getting full",
            };
            self.warning(format!(
                "{} ({}), but there is no older user turn to compact. Start a new session with /new or trim this one with /rewind.",
                headline,
                usage.label()
            ));
            return false;
        }
        match level {
            context::ContextLevel::Warning => self.warning(format!(
                "Context is getting full ({}). Compacting older messages automatically.",
                usage.label()
            )),
            context::ContextLevel::Critical => self.warning(format!(
                "Context is almost full ({}). Compacting older messages now.",
                usage.label()
            )),
            context::ContextLevel::Normal => {}
        }
        true
    }

    /// Refreshes the gauge and, when usage has just crossed into warning
    /// territory, runs a compaction before the next request. Returns `true` if
    /// the user quit while it ran.
    ///
    /// A failed or useless compaction is not retried at the same level: the alert
    /// only re-arms once usage falls back below the threshold.
    pub(super) async fn auto_compact_on_threshold(
        &mut self,
        client: &Client,
        updates_tx: &Sender<Update>,
        events: &Receiver<Event>,
        updates: &Receiver<Update>,
        alert: &mut context::ContextAlert,
    ) -> Result<bool> {
        if self.app().pending_new() || !self.refresh_context_usage(alert) || self.app().busy() {
            return Ok(false);
        }

        let quit = run_ui_compact(
            client,
            &self.session,
            &self.api_key,
            &mut self.store,
            &mut self.history,
            self.next_seq,
            updates_tx,
            &events,
            &updates,
            &mut self.app,
            &mut self.terminal,
        )
        .await?;
        if !quit {
            // The transcript just gained a compacted span; show a boundary row so
            // the reader can expand it to see what was folded.
            push_compacted_boundary(&mut self.store, &self.session, &mut self.app);
            // Re-gauge and re-arm. `observe` returns Some only on an upward
            // crossing, so staying at the same level cannot re-fire a compaction
            // here; dropping back to Normal re-arms later crossings.
            let usage = self.update_context_gauge();
            alert.observe(usage.level());
            // A compaction that ran but did not relieve the pressure would
            // otherwise go unmentioned: the alert is latched at this level and
            // will not warn again, so the gauge would be the only hint.
            if usage.level() != context::ContextLevel::Normal
                && context::split_index(&self.history, context::thresholds().keep_recent).is_some()
            {
                let headline = match usage.level() {
                    context::ContextLevel::Critical => "Context is still almost full",
                    _ => "Context is still getting full",
                };
                // Phrased as an outcome, not an action: `compact_history` swallows
                // a failed summarization into an `observer.error` and returns `Ok`,
                // so this line runs whether the compaction under-delivered or never
                // happened. "After compacting" would claim work that may not have run.
                self.warning(format!(
                    "{} ({}) — compaction did not free enough context. Start a new session with /new or trim this one with /rewind.",
                    headline,
                    usage.label()
                ));
            }
        }
        Ok(quit)
    }
}

