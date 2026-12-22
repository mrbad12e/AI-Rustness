use decision::{DecisionReply, DecisionRequest, DecisionResponder};
use std::io::{self, Write};

/// Reads a numbered choice from stdin for a `decision_ask` decision.
///
/// Prints the question, the optional context, then a numbered list of the
/// options. EOF or an empty line lets the agent decide instead of polling again.
pub(super) struct StdinDecisionResponder;

impl DecisionResponder for StdinDecisionResponder {
    fn respond(&self, request: &DecisionRequest<'_>) -> Option<DecisionReply> {
        println!("\nDecision required: {}", request.question);
        if !request.context.is_empty() {
            println!("  {}", request.context);
        }
        for (index, option) in request.options.iter().enumerate() {
            let mark = if request.multiple { "[ ] " } else { "" };
            println!("  {}{}. {}", mark, index + 1, option);
        }
        let prompt = if request.multiple {
            format!(
                "  choose [1-{}] (comma-separated for several; text = your own answer; Enter = let the agent decide): ",
                request.options.len()
            )
        } else {
            format!(
                "  choose [1-{}] (text = your own answer; Enter = let the agent decide): ",
                request.options.len()
            )
        };
        print!("{prompt}");
        let _ = io::stdout().flush();
        let mut answer = String::new();
        if io::stdin().read_line(&mut answer).unwrap_or(0) == 0 {
            return Some(DecisionReply::Unavailable);
        }
        let trimmed = answer.trim();
        if trimmed.is_empty() {
            return Some(DecisionReply::Unavailable);
        }
        if trimmed.starts_with('/') {
            println!(
                "  '{trimmed}' is a command, not an option; answer with a number, or press Enter to let the agent decide."
            );
            return None;
        }
        let mut indices = Vec::new();
        let mut all_numeric = true;
        for part in trimmed.split(',') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            match part.parse::<usize>().ok().and_then(|n| n.checked_sub(1)) {
                Some(index) if index < request.options.len() => indices.push(index),
                _ => {
                    all_numeric = false;
                    break;
                }
            }
        }
        if indices.is_empty() || !all_numeric {
            return Some(DecisionReply::Text(trimmed.to_string()));
        }
        indices.sort_unstable();
        indices.dedup();
        match indices.len() {
            1 => Some(DecisionReply::One(indices[0])),
            _ if request.multiple => Some(DecisionReply::Many(indices)),
            _ => {
                println!(
                    "  this question takes one answer; '{}' is several. Use multiple_ask for a set.",
                    trimmed
                );
                None
            }
        }
    }
}
