use super::*;

use decision::{DecisionReply, DecisionRequest, DecisionResponder};

/// Reads a `y`/`a`/`n` answer from stdin for an `ask` verdict.
pub(super) struct StdinApprover;

impl Approver for StdinApprover {
    /// The line REPL has a person on the other end of stdin, so `os-managed`
    /// mode may start a privileged run here. `--prompt` and a schedule use
    /// `DenyApprover` and keep the trait's `false`.
    fn admin_interactive(&self) -> bool {
        true
    }

    fn poll_admin(
        &mut self,
        request: &permissions::admin::AdminRequest,
    ) -> Option<permissions::admin::AdminOutcome> {
        // Answered in one call: the REPL is line-oriented, so there is no event
        // loop to keep live while a person reads the request.
        Some(self.ask_admin(request))
    }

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

impl StdinApprover {
    /// Asks about one administrative request, in two phases.
    ///
    /// `r` means "I will do it", not "allowed": the second phase is where the
    /// user reports whether the operation worked. EOF at either phase is a
    /// refusal, because a closed stdin is not consent.
    fn ask_admin(
        &mut self,
        request: &permissions::admin::AdminRequest,
    ) -> permissions::admin::AdminOutcome {
        use permissions::admin::AdminOutcome;
        if request.runs() {
            // A `privileged` request: one question, and `r` runs it. There is no
            // second phase, because the user did not perform anything themselves.
            println!("\nAdministrative action requested: {}", request.summary());
            println!("  reason: {}", request.reason);
            println!(
                "  The harness runs this with `sudo -n`: only your sudo policy decides, the \
                 agent gets no shell, and this covers this one command."
            );
            print!("  [r] run it now   [n] deny: ");
            let _ = io::stdout().flush();
            let mut answer = String::new();
            if io::stdin().read_line(&mut answer).unwrap_or(0) == 0 {
                return AdminOutcome::Denied;
            }
            return match answer.trim().to_ascii_lowercase().as_str() {
                "r" | "run" | "y" | "yes" => AdminOutcome::UserApprovedRun,
                _ => AdminOutcome::Denied,
            };
        }
        println!("\nAdministrative action requested: {}", request.summary());
        println!("  reason: {}", request.reason);
        println!(
            "  You perform this yourself. The agent gets no privileged shell and no stored \
             approval, and this covers one request."
        );
        print!("  [r] review and perform it   [n] deny: ");
        let _ = io::stdout().flush();
        let mut answer = String::new();
        if io::stdin().read_line(&mut answer).unwrap_or(0) == 0 {
            return AdminOutcome::Denied;
        }
        match answer.trim().to_ascii_lowercase().as_str() {
            "r" | "review" | "y" | "yes" => {}
            _ => return AdminOutcome::Denied,
        }
        println!(
            "  Do it in your own terminal now, then say what happened."
        );
        print!("  [c] done   [f] attempted, failed   [Enter] cancel: ");
        let _ = io::stdout().flush();
        let mut outcome = String::new();
        if io::stdin().read_line(&mut outcome).unwrap_or(0) == 0 {
            return AdminOutcome::Cancelled;
        }
        match outcome.trim().to_ascii_lowercase().as_str() {
            "c" | "done" | "y" | "yes" => AdminOutcome::UserReportedCompleted,
            "f" | "failed" | "n" | "no" => AdminOutcome::UserReportedFailed,
            _ => AdminOutcome::Cancelled,
        }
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
    fn respond(&self, request: &DecisionRequest<'_>) -> Option<DecisionReply> {
        println!("\nDecision required: {}", request.question);
        if !request.context.is_empty() {
            println!("  {}", request.context);
        }
        for (index, option) in request.options.iter().enumerate() {
            let mark = if request.multiple { "[ ] " } else { "" };
            println!("  {}{}. {}", mark, index + 1, option);
        }
        // Multiple-select takes a comma-separated list ("1,3") because stdin
        // has no Space to toggle with: the TUI's interaction cannot be reused
        // on a line-oriented loop, so the syntax carries the set instead.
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
        // Every entry must be a number for this to be a set answer; if any is
        // not, the whole line is the user's own words instead of being
        // silently truncated to the part that happened to parse.
        let mut indices: Vec<usize> = Vec::new();
        let mut all_numeric = true;
        for part in trimmed.split(',') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            match part.parse::<usize>() {
                Ok(n) => match n.checked_sub(1) {
                    // `n` is 1-based on screen; `0 - 1` would wrap, so check first.
                    Some(index) if index < request.options.len() => indices.push(index),
                    _ => {
                        all_numeric = false;
                        break;
                    }
                },
                Err(_) => {
                    all_numeric = false;
                    break;
                }
            }
        }
        if indices.is_empty() {
            // No parsable number at all: treat the line as a typed answer, which
            // is how a single-select prompt has always behaved.
            return Some(DecisionReply::Text(trimmed.to_string()));
        }
        if !all_numeric {
            return Some(DecisionReply::Text(trimmed.to_string()));
        }
        indices.sort_unstable();
        indices.dedup();
        match indices.len() {
            1 => Some(DecisionReply::One(indices[0])),
            _ if request.multiple => Some(DecisionReply::Many(indices)),
            // Several numbers on a single-select prompt: say so and let the
            // agent proceed rather than picking one of them for the user.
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
