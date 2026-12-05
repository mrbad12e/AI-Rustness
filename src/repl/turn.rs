use super::*;

/// Reads a `y`/`a`/`n` answer from stdin for an `ask` verdict.
pub(super) struct StdinApprover;

impl Approver for StdinApprover {
    fn poll(&mut self, request: &ApprovalRequest<'_>) -> Option<Approval> {
        println!("\nPermission required: {}", request.summary());
        let grant = request.grant_summary();
        if grant != request.summary() {
            println!("  allow for this session grants: {grant}");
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
