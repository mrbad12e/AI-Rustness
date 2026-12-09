use super::*;

use commands::{
    LOOP_DONE, LoopRequest, loop_continuation, loop_is_done, loop_is_stuck,
};

/// Two readings of one transcript, kept together because the loop needs both.
///
/// A borrowed view rather than an owned one: the caller keeps the live history and
/// re-reads it after every turn.
pub struct Transcript<'a>(pub &'a [ChatMessage]);

impl<'a> Transcript<'a> {
    /// The last assistant message with text in the transcript.
    ///
    /// A turn's final answer is the last assistant message, but a turn can also end
    /// on a tool call that never got a result (cancellation or a provider failure).
    /// Those assistant rows have no content, so the search skips them rather than
    /// treating the turn as an empty answer.
    pub fn last_assistant_answer(&self) -> Option<String> {
        self.0
            .iter()
            .rev()
            .find(|message| {
                message.is_assistant()
                    && message
                        .content
                        .as_deref()
                        .is_some_and(|content| !content.trim().is_empty())
            })
            .and_then(|message| message.content.clone())
    }

    /// Number of tool-result rows in a transcript.
    ///
    /// The loop diffs this around a turn to know whether the turn did any work.
    /// `TurnReport::steps` cannot answer that for an interactive turn: it is only
    /// populated for a delegated run, whose `StepCounter` the runner supplies.
    pub fn tool_result_count(&self) -> usize {
        self.0.iter().filter(|message| message.is_tool()).count()
    }
}

/// Runs `/loop` in the REPL: one ordinary turn per iteration.
///
/// The task is sent exactly as typed on the first turn. Continuation turns carry
/// the protocol (`commands::loop_continuation`), so the stored transcript stays
/// free of a repeated instruction block. The run stops when:
///
/// - the model ends a message with `LOOP_DONE`,
/// - a turn is cancelled or its provider request fails,
/// - two consecutive turns answer identically without running any tool, or
/// - `max_iterations` turns have run.
pub(super) async fn run_loop(
    client: &Client,
    session: &mut Session,
    api_key: &str,
    options: &SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    store: &mut Store,
    request: LoopRequest,
) -> Result<()> {
    let max = request.max_iterations;
    println!(
        "\nLoop: running up to {} iteration(s); end a message with {} to finish early. \
         Permissions are still asked on stdin.",
        max, LOOP_DONE
    );

    let mut previous_answer: Option<String> = None;
    let mut previous_ran_tools = false;
    for iteration in 1..=max {
        let text = if iteration == 1 {
            request.task.clone()
        } else {
            println!("\nLoop iteration {} of {}...", iteration, max);
            loop_continuation(iteration, max)
        };

        // Each iteration is a fresh turn, so it gets a fresh token. Nothing in
        // the REPL can set it yet (the TUI's Esc is the interactive cancel
        // path), but keeping the plumbing identical means a future Ctrl-C
        // handler only has to call `cancel()`.
        let cancel = CancelToken::default();
        let mut approver = StdinApprover;
        decision::decision_api().set_responder(Some(Arc::new(StdinDecisionResponder)));
        let mut observer = PrintObserver::default();
        let tools_before = Transcript(history).tool_result_count();
        let report = run_once_report(
            client,
            session,
            api_key,
            options,
            history,
            next_seq,
            store,
            &text,
            &mut observer,
            &mut approver,
            &Steering::default(),
            &cancel,
        )
        .await?;

        if report.cancelled {
            println!("Loop stopped: the turn was cancelled.");
            return Ok(());
        }
        if let Some(failure) = report.failure.as_deref() {
            println!("Loop stopped after an error: {}", failure);
            return Ok(());
        }

        let transcript = Transcript(history);
        let answer = transcript.last_assistant_answer().unwrap_or_default();
        if loop_is_done(&answer) {
            println!("Loop complete after {} iteration(s).", iteration);
            return Ok(());
        }
        // A repeated no-op answer means the next iteration would ask the same
        // thing again. Only compare answers when this turn ran no tools: a turn
        // that did work may legitimately end with the same status sentence.
        let tools_ran = transcript.tool_result_count() > tools_before;
        // Both turns must be no-ops: a model that pauses once after real work
        // may still take the next step on the following turn.
        if !tools_ran && !previous_ran_tools && loop_is_stuck(previous_answer.as_deref(), &answer) {
            println!(
                "Loop stopped: the model repeated its answer without taking any action. \
                 The task did not report {}.",
                LOOP_DONE
            );
            return Ok(());
        }
        previous_answer = Some(answer);
        previous_ran_tools = tools_ran;

        if iteration == max {
            println!(
                "Loop stopped after the {} iteration cap; the task did not report {}.",
                max, LOOP_DONE
            );
        }
    }

    Ok(())
}
