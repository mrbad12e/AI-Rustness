use super::*;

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
        let cache = tools::sandbox::cache::offer(request);
        if let Some(text) = cache {
            println!("  {text}");
        }
        print!(
            "  [y] allow once   [a] allow for this session   [p] allow for this project   [n] deny: "
        );
        let _ = io::stdout().flush();
        let mut answer = String::new();
        if io::stdin().read_line(&mut answer).unwrap_or(0) == 0 {
            return Some(Approval::Deny);
        }
        Some(match answer.trim().to_ascii_lowercase().as_str() {
            "c" if cache.is_some() => Approval::OnceWithCache,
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
        println!("  Do it in your own terminal now, then say what happened.");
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
