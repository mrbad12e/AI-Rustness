use super::*;

use decision::{DecisionRequest, DecisionResponder};

/// Reads a `y`/`a`/`n` answer from stdin for an `ask` verdict.
pub(super) struct StdinApprover;

impl Approver for StdinApprover {
    fn poll(&mut self, request: &ApprovalRequest<'_>) -> Option<Approval> {
        println!("\nPermission required: {}", request.summary());
        let grant = request.grant_summary();
        if grant != request.summary() {
            println!("  allow for this session grants: {grant}");
        }
        // Said here because it cannot be said later: an allowed interpreter runs
        // programs the policy never sees, so the answer is wider than it looks.
        if let Some(warning) = request.warning() {
            println!("  warning: {warning}");
        }
        print!("  [y] allow once   [a] allow for this session   [p] allow for this project   [n] deny: ");
        let _ = io::stdout().flush();
        let mut answer = String::new();
        if io::stdin().read_line(&mut answer).unwrap_or(0) == 0 {
            return Some(Approval::Deny);
        }
        Some(match answer.trim().to_ascii_lowercase().as_str() {
            "y" | "yes" => Approval::Once,
            "a" | "always" => Approval::Session,
            "p" | "project" => Approval::Project,
            _ => Approval::Deny,
        })
    }
}

/// Reads a numbered choice from stdin for a `decision_ask` decision.
///
/// Prints the question, the optional context, then a numbered list of the
/// options, then `  choose [1-N] (Enter = let the agent decide): `. EOF is
/// `None`; a number in range is `Some(index)`; anything else is `None` (the
/// agent proceeds on its own).
pub(super) struct StdinDecisionResponder;

impl DecisionResponder for StdinDecisionResponder {
    fn respond(&self, request: &DecisionRequest<'_>) -> Option<usize> {
        println!("\nDecision required: {}", request.question);
        if !request.context.is_empty() {
            println!("  {}", request.context);
        }
        for (index, option) in request.options.iter().enumerate() {
            println!("  {}. {}", index + 1, option);
        }
        print!("  choose [1-{}] (Enter = let the agent decide): ", request.options.len());
        let _ = io::stdout().flush();
        let mut answer = String::new();
        if io::stdin().read_line(&mut answer).unwrap_or(0) == 0 {
            return None;
        }
        let trimmed = answer.trim();
        if trimmed.is_empty() {
            return None;
        }
        if trimmed.starts_with('/') {
            // The prompt loop cannot get this line back, so the command would
            // otherwise vanish and the turn would sit here until its timeout.
            println!("  '{trimmed}' is a command, not an option; answer with a number, or press Enter to let the agent decide.");
            return None;
        }
        trimmed.parse::<usize>().ok().and_then(|n| {
            // `n` is 1-based on screen; `0 - 1` would wrap, so check first.
            let index = n.checked_sub(1)?;
            (index < request.options.len()).then_some(index)
        })
    }
}
