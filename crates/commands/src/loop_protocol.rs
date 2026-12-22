/// How many turns `/loop` runs when the user does not name a cap.
pub const DEFAULT_LOOP_ITERATIONS: usize = 5;

/// Hard ceiling for `/loop`, so a typo cannot start an unattended run that
/// keeps issuing model requests for hours.
pub const MAX_LOOP_ITERATIONS: usize = 20;

/// The line a model ends its final message with when a `/loop` task is done.
///
/// This is a text protocol rather than a tool because `/loop` adds no tool to
/// the model's palette: a normal turn already answers, and the loop only needs
/// a way to tell "finished" from "stopped early".
pub const LOOP_DONE: &str = "LOOP_DONE";

/// One `/loop` request: the task plus the number of turns it may take.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopRequest {
    pub task: String,
    pub max_iterations: usize,
}

impl LoopRequest {
    /// Parses `/loop`'s arguments. The first word is an iteration cap only when it
    /// is a bare number, so a task whose first word merely contains digits ("3x
    /// flaky tests ...") is still a task rather than a truncated prompt.
    pub fn parse(rest: &str) -> Self {
        let rest = rest.trim();
        let (max_iterations, task) = match rest.split_once(char::is_whitespace) {
            Some((first, tail)) => match first.parse::<usize>() {
                Ok(value) => (value, tail.trim()),
                Err(_) => (DEFAULT_LOOP_ITERATIONS, rest),
            },
            None => match rest.parse::<usize>() {
                Ok(value) => (value, ""),
                Err(_) => (DEFAULT_LOOP_ITERATIONS, rest),
            },
        };
        LoopRequest {
            task: task.to_string(),
            max_iterations: max_iterations.clamp(1, MAX_LOOP_ITERATIONS),
        }
    }
}

/// The message for one continuation turn.
///
/// The first turn sends the task exactly as typed. This message carries the
/// whole loop protocol, so a task that finishes in its first turn only costs
/// one extra request (the model confirms with [`LOOP_DONE`]) and the stored
/// transcript does not repeat a long instruction block in every session.
pub fn loop_continuation(iteration: usize, max_iterations: usize) -> String {
    format!(
        "[loop {iteration}/{max_iterations}] Continue the task autonomously until it is fully \
         complete. Do not ask the user questions and do not stop to summarize instead of \
         acting. If the task is already complete, reply with a line containing only {LOOP_DONE} \
         and nothing else."
    )
}

/// Whether a final assistant message reports the loop complete.
///
/// Only the last non-empty line counts. A model that repeats the instruction
/// ("I will finish with LOOP_DONE") in its plan must not end the loop early,
/// so a marker anywhere else in the message is deliberately ignored. Light
/// Markdown decoration around the marker is accepted because models often bold
/// or backtick it.
pub fn loop_is_done(answer: &str) -> bool {
    answer
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .is_some_and(|line| {
            let trimmed = line.trim().trim_matches(|c: char| {
                c.is_whitespace()
                    || matches!(c, '*' | '_' | '`' | '#' | '"' | '\'' | '.' | '!' | ':')
            });
            trimmed.eq_ignore_ascii_case(LOOP_DONE)
        })
}

/// Whether two final answers say the same thing, whitespace and case aside.
///
/// The runner only consults this when the turn made no tool calls: two
/// identical no-op answers mean another turn would just repeat the request.
pub fn loop_is_stuck(previous: Option<&str>, current: &str) -> bool {
    let Some(previous) = previous else {
        return false;
    };
    normalize_loop_answer(previous) == normalize_loop_answer(current)
}

fn normalize_loop_answer(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}
