//! `request_admin`: the model asks for an OS operation it cannot perform itself.
//!
//! Intercepted in the turn loop rather than run by `execute_tool`, for the same
//! reason `subagent` is: it needs the approver, it may await a person, and it must
//! never become a privileged shell. Two modes exist, and the model holds no
//! authority in either:
//!
//! - **manual** asks a human, who performs the operation in their own terminal
//!   and says what happened. The result is what a witness can say, nothing more.
//! - **os-managed** has the harness run the exact operation built by
//!   [`tools::os_plan`] — `sudo -n` and a fixed argv, never a shell — so the
//!   host's own policy decides whether it may happen. `-n` means the password is
//!   never read from anywhere: a policy that would ask fails instantly, and the
//!   authentication boundary stays between the user and the operating system.
//! - **privileged** lets the model name a program and its argv words, but the
//!   harness runs them only after a person approved that exact command line. So
//!   both controls apply: the user's `privileged_programs` list narrows what may
//!   be named, the band shows the whole argv, and the `sudoers` file still
//!   decides whether root will run it. `-n` and the cleared environment are
//!   unchanged, so this is not a password prompt wearing a different hat.
//!
//! Four things are refused before anybody or anything is asked, in this order:
//!
//! 1. a disabled feature, which only `~/.agents/config.toml` can enable;
//! 2. a delegated child, which must not be able to obtain administration;
//! 3. a malformed or unsupported operation, so nothing is ever approved that
//!    already looked wrong;
//! 4. an operation the user's `allowed_operations` does not list.
//!
//! Interactivity is not checked against a flag for the manual path: an approver
//! that cannot ask a human keeps the trait's default answer,
//! [`AdminOutcome::Unavailable`], which is how `--prompt`, a schedule and a
//! sub-agent fail closed without a second code path. The `os-managed` path uses
//! [`Approver::admin_interactive`], whose default is `false` for the same reason.

use chat_protocol::ChatObserver;
use permissions::Approver;
use permissions::admin::{AdminContext, AdminMode, AdminOutcome, AdminRequest, AdminSettings};
use store::Store;

use crate::cancel::CancelToken;

/// The tool that asks for a system administration operation.
pub(crate) const ADMIN_TOOL: &str = "request_admin";

/// Runs one administrative request end to end and returns the tool result body.
///
/// `Ok` means the request was answered (by a person, or by the host), `Err` means
/// it was refused, cancelled, timed out, not eligible, or the privileged run
/// failed — every one of which the model must read as a decision rather than a
/// transient failure.
/// `settings` is passed rather than read from `tools::admin_settings()` here, so a
/// test can exercise both the enabled and the disabled path in one process (the
/// real value is a `OnceLock`, which takes the first call only).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn answer(
    session: &store::Session,
    settings: &AdminSettings,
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

    let request = match settings.mode() {
        AdminMode::Privileged => AdminRequest::from_command_args(args)?,
        AdminMode::Manual | AdminMode::OsManaged => AdminRequest::from_args(args)?,
    };
    // `allowed_operations` gates the two named operations. A privileged request
    // has no operation to gate: its allowlist is `privileged_programs`, checked
    // when the argv is built, so an empty `allowed_operations` cannot widen it.
    if request.command.is_none() && !settings.allows(request.operation) {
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

    // The plan is built before anybody is told anything: an unknown package
    // manager is a mistake the model can fix, not a refusal worth auditing.
    let plan = match settings.mode() {
        AdminMode::Manual => None,
        AdminMode::OsManaged => Some(tools::os_plan_for(
            request.operation,
            &request.target,
            settings,
        )?),
        AdminMode::Privileged => match request.command.as_ref() {
            Some(command) => Some(tools::privileged_plan(command, settings)?),
            // Unreachable: the request was parsed by `from_command_args` above.
            None => {
                return Err(
                    "a privileged request must name a 'command'; the request was refused \
                     before anything ran"
                        .to_string(),
                );
            }
        },
    };

    let (outcome, detail) = match &plan {
        None => (
            ask_manually(settings, &request, approver, observer, cancel).await,
            String::new(),
        ),
        // A command the harness would run needs a person's approval of *this*
        // argv first. The sudoers rule narrows what root will do; it does not
        // replace the human check this mode exists for, so both are required and
        // neither is inferred from the other.
        Some(plan) if request.runs() => {
            if !approver.admin_interactive() {
                observer.warning(
                    "privileged administration needs an interactive session; nothing was run",
                );
                (AdminOutcome::Unavailable, String::new())
            } else {
                match ask_manually(settings, &request, approver, observer, cancel).await {
                    AdminOutcome::UserApprovedRun => {
                        run_managed(plan, settings, true, true, observer, cancel).await
                    }
                    other => (other, String::new()),
                }
            }
        }
        Some(plan) => {
            run_managed(
                plan,
                settings,
                approver.admin_interactive(),
                false,
                observer,
                cancel,
            )
            .await
        }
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

    // Only a command that actually ran can verify an operation; a person's report
    // never can, and the manual path says so in the line it returns.
    let line = tools::admin_result(
        request.operation,
        &request.target,
        outcome,
        outcome.verified(),
    );
    respond(&line, plan.as_ref(), outcome, &detail)
}

/// Asks the user, then waits for them to report what happened.
async fn ask_manually(
    settings: &AdminSettings,
    request: &AdminRequest,
    approver: &mut (dyn Approver + '_),
    observer: &mut dyn ChatObserver,
    cancel: &CancelToken,
) -> AdminOutcome {
    // Say what is waiting before polling: a UI that fails to raise its band
    // otherwise leaves the turn silent for the whole timeout.
    observer.warning(&format!(
        "the user must decide: administrative request — {}",
        request.summary()
    ));
    let seconds = settings.timeout_secs();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(seconds);
    loop {
        if let Some(outcome) = approver.poll_admin(request) {
            return outcome;
        }
        // Esc while a person is being asked means "stop asking", which is a
        // refusal, not a completion: the model must not go on as if the package
        // were installed.
        if cancel.is_cancelled() {
            return AdminOutcome::Cancelled;
        }
        if tokio::time::Instant::now() >= deadline {
            observer.warning(&format!(
                "the administrative request was not answered within {seconds}s; it is refused"
            ));
            return AdminOutcome::Denied;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// Runs the fixed plan through the host's privilege wrapper.
///
/// No question is asked here: the host's policy is the authorization, which is
/// what makes this mode a different capability rather than a shortcut. What
/// remains is eligibility — a run with nobody attached never starts one, because
/// there is no session to attribute a system change to.
async fn run_managed(
    plan: &tools::OsPlan,
    settings: &AdminSettings,
    interactive: bool,
    approved: bool,
    observer: &mut dyn ChatObserver,
    cancel: &CancelToken,
) -> (AdminOutcome, String) {
    if !interactive {
        observer.warning("os-managed administration needs an interactive session; nothing was run");
        return (AdminOutcome::Unavailable, String::new());
    }
    if cancel.is_cancelled() {
        return (AdminOutcome::Cancelled, String::new());
    }

    // Named before it starts, because this is the one tool that can change the
    // host, and the transcript should say what was run even when it fails.
    observer.warning(&format!(
        "{}: running `{}` — only a rule in your sudo policy can allow it",
        if approved {
            "privileged administration (approved for this one request)"
        } else {
            "os-managed administration"
        },
        plan.summary
    ));
    let plan = plan.clone();
    let timeout = settings.timeout_secs();
    // Which pair of outcomes the run reports, because the audit must tell a
    // person's approval of a model-written argv from the host authorizing a fixed
    // one: `reviewed` versus `os_managed`.
    let (completed, failed) = if approved {
        (
            AdminOutcome::PrivilegedCompleted,
            AdminOutcome::PrivilegedFailed,
        )
    } else {
        (
            AdminOutcome::OsManagedCompleted,
            AdminOutcome::OsManagedFailed,
        )
    };
    match tokio::task::spawn_blocking(move || tools::run_os_plan(&plan, timeout)).await {
        Ok(Ok(run)) => (if run.success { completed } else { failed }, run.output),
        // A spawn failure is not a refusal by the host's policy and not a
        // success: report it as a failed operation that the model must not retry
        // in this turn.
        Ok(Err(error)) => (failed, error),
        Err(error) => (
            failed,
            format!("the privileged run could not be awaited: {error}"),
        ),
    }
}

/// Turns an outcome into the tool result body.
fn respond(
    line: &str,
    plan: Option<&tools::OsPlan>,
    outcome: AdminOutcome,
    detail: &str,
) -> Result<String, String> {
    let detail = detail.trim();
    let with_detail = |text: String| {
        if detail.is_empty() {
            text
        } else {
            format!("{line}\n\n{detail}\n\n{text}")
        }
    };
    match outcome {
        AdminOutcome::UserReportedCompleted => Ok(format!(
            "{line}\n\nThe user reports they performed this. You still have no \
             administrative authority: verify by re-running the command that needed it."
        )),
        AdminOutcome::UserReportedFailed => Ok(format!(
            "{line}\n\nThe user tried and it did not work. Do not ask for the same \
             operation again in this turn; say what is still blocked and what the user must do."
        )),
        AdminOutcome::OsManagedCompleted => Ok(with_detail(format!(
            "The host ran `{}` and it succeeded. You still hold no administrative \
             authority: confirm what is now available by re-running the command that was \
             blocked, and do not assume anything else changed.",
            plan.map(|plan| plan.summary.as_str())
                .unwrap_or("the operation")
        ))),
        // A refusal by the host's policy and a command that failed both end up
        // here. The output is what tells them apart, so it is always included.
        AdminOutcome::OsManagedFailed => Err(with_detail(format!(
            "The host did not complete `{}`. If the output says a password is required, or \
             that the user is not allowed to run this, then your host's policy does not \
             permit it: tell the user the exact {}-word rule their sudoers file needs \
             (NOPASSWD for that one command), and do not retry in this turn.",
            plan.map(|plan| plan.summary.as_str())
                .unwrap_or("the operation"),
            // Spelled with the manager, because the rule must name the same
            // program the harness runs.
            plan.and_then(|plan| plan.manager)
                .map(|manager| manager.as_str())
                .unwrap_or("program")
        ))),
        // A person approved this exact argv, and the host ran it. The approval
        // covers that one command line, so the model must not read it as a grant.
        AdminOutcome::PrivilegedCompleted => Ok(with_detail(format!(
            "You approved `{}` and the host ran it; it succeeded. The approval covered that \
             one command line and nothing else: you still hold no administrative authority, so \
             confirm the effect by re-running the command that was blocked, and do not follow \
             up with another privileged command without asking again.",
            plan.map(|plan| plan.summary.as_str())
                .unwrap_or("the command")
        ))),
        AdminOutcome::PrivilegedFailed => Err(with_detail(format!(
            "The host did not complete `{}`. The user did approve this exact command line, so \
             the output says why it failed: a missing sudoers rule (NOPASSWD for that one \
             command), a wrong program or argument, or the program's own error. Do not retry \
             it in this turn; report the cause from the output.",
            plan.map(|plan| plan.summary.as_str())
                .unwrap_or("the command")
        ))),
        // Defensive: the caller runs the approved plan, so this only reaches the
        // model if the run never started. Nothing was performed.
        AdminOutcome::UserApprovedRun => Err(format!(
            "{line}\n\nThe command was approved but never started, so nothing was performed. Do \
             not repeat the request in this turn; say what is still blocked."
        )),
        AdminOutcome::Denied => Err(format!(
            "{line}\n\nThe user refused this operation. This is a decision, not a \
             transient failure: do not ask again in this turn, and report what is blocked \
             and what the user would have to install or restart themselves."
        )),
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
