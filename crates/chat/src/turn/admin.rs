//! `request_admin`: the model asks a human to perform an OS operation.
//!
//! Intercepted in the turn loop rather than run by `execute_tool`, for the same
//! reason `subagent` is: it needs the approver, it awaits a person, and it must
//! never become a privileged shell. What the model gets back is exactly what a
//! witness can say — "the user reports they did it" — and never authority of its
//! own: no grant, no rule and no stored approval is written here.
//!
//! Four things are refused before anybody is asked, in this order:
//!
//! 1. a disabled feature, which only `~/.agents/config.toml` can enable;
//! 2. a delegated child, which has no human to answer it;
//! 3. a malformed or unsupported operation, so the user is never asked to
//!    approve text that already looked wrong;
//! 4. an operation the user's `allowed_operations` does not list.
//!
//! Interactivity is not checked against a flag: an approver that cannot ask a
//! human keeps the trait's default answer, [`AdminOutcome::Unavailable`], which
//! is how `--prompt`, a schedule and a sub-agent fail closed without a second
//! code path.

use chat_protocol::ChatObserver;
use permissions::admin::{AdminContext, AdminOutcome, AdminRequest};
use permissions::Approver;
use store::Store;

use crate::cancel::CancelToken;

/// The tool that asks the user to perform a system administration operation.
pub(crate) const ADMIN_TOOL: &str = "request_admin";

/// Runs one administrative request end to end and returns the tool result body.
///
/// `Ok` means the user answered, `Err` means they refused, cancelled, timed out,
/// or the request was not eligible — every one of which the model must read as a
/// decision rather than a transient failure.
/// `settings` is passed rather than read from `tools::admin_settings()` here, so a
/// test can exercise both the enabled and the disabled path in one process (the
/// real value is a `OnceLock`, which takes the first call only).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn answer(
    session: &store::Session,
    settings: &permissions::AdminSettings,
    tool_call_id: &str,
    args: &serde_json::Value,
    approver: &mut (dyn Approver + '_),
    observer: &mut dyn ChatObserver,
    store: &mut Store,
    cancel: &CancelToken,
) -> Result<String, String> {
    let context = AdminContext {
        enabled: settings.enabled,
        is_subagent: !session.parent_id.is_empty(),
    };
    if let Some(refusal) = context.refusal() {
        observer.warning(&format!("administrative request refused: {refusal}"));
        return Err(refusal.to_string());
    }

    let request = AdminRequest::from_args(args)?;
    if !settings.allows(request.operation) {
        let allowed = settings
            .operations()
            .iter()
            .map(|operation| operation.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "'{}' is not in the user's allowed_operations ({allowed}); ask for one of those, \
             or tell the user what to do",
            request.operation.as_str()
        ));
    }

    // Say what is waiting before polling: a UI that fails to raise its band
    // otherwise leaves the turn silent for the whole timeout.
    observer.warning(&format!(
        "the user must decide: administrative request — {}",
        request.summary()
    ));
    let seconds = settings.timeout_secs();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(seconds);
    let outcome = loop {
        if let Some(outcome) = approver.poll_admin(&request) {
            break outcome;
        }
        // Esc while a person is being asked means "stop asking", which is a
        // refusal, not a completion: the model must not go on as if the package
        // were installed.
        if cancel.is_cancelled() {
            break AdminOutcome::Cancelled;
        }
        if tokio::time::Instant::now() >= deadline {
            observer.warning(&format!(
                "the administrative request was not answered within {seconds}s; it is refused"
            ));
            break AdminOutcome::Denied;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };

    // The audit row is written here, after the outcome, so the record is never a
    // guess. A failed write is a warning: the turn's job is the answer, and the
    // transcript already carries it.
    if let Err(error) = store.record_admin_request(
        &session.id,
        tool_call_id,
        request.operation.as_str(),
        &request.target,
        &request.reason,
        outcome.decision(),
        outcome.as_str(),
    ) {
        observer.warning(&format!(
            "could not record the administrative request: {error:#}"
        ));
    }

    let line = tools::admin_result(request.operation, &request.target, outcome);
    match outcome {
        AdminOutcome::UserReportedCompleted => Ok(format!(
            "{line}\n\nThe user reports they performed this. You still have no \
             administrative authority: verify by re-running the command that needed it."
        )),
        AdminOutcome::UserReportedFailed => Ok(format!(
            "{line}\n\nThe user tried and it did not work. Do not ask for the same \
             operation again in this turn; say what is still blocked and what the user must do."
        )),
        AdminOutcome::Denied => {
            Err(format!(
                "{line}\n\nThe user refused this operation. This is a decision, not a \
                 transient failure: do not ask again in this turn, and report what is blocked \
                 and what the user would have to install or restart themselves."
            ))
        }
        AdminOutcome::Cancelled => Err(format!(
            "{line}\n\nThe request was dismissed before the user decided. Do not repeat it \
             in this turn; continue with what you can do, or stop and say what is blocked."
        )),
        AdminOutcome::Unavailable => Err(format!(
            "{line}\n\nNo interactive session is attached, so nobody could approve this. Say \
             what the user must install or restart themselves."
        )),
    }
}
