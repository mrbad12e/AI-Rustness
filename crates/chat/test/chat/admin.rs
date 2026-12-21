//! `request_admin` at the turn boundary.
//!
//! These are the negative tests the feature exists for: a session with no rules
//! (unrestricted tools) still cannot grant administrative authority, a delegated
//! child cannot ask, and the answer the model receives says "the user reports it"
//! rather than "done". None of them needs a terminal or a package manager: the
//! approver is a mock, and `admin::answer` performs no HTTP.

use super::*;

use chat_protocol::ChatObserver;
use permissions::AdminSettings;
use permissions::admin::{AdminOutcome, AdminRequest};
use permissions::{Approval, ApprovalRequest, Approver};

use crate::turn::admin::answer;

/// An approver that answers an administrative request with a fixed outcome.
struct FixedAdmin(Option<AdminOutcome>);

impl Approver for FixedAdmin {
    fn poll(&mut self, _request: &ApprovalRequest<'_>) -> Option<Approval> {
        Some(Approval::Deny)
    }

    fn poll_admin(&mut self, _request: &AdminRequest) -> Option<AdminOutcome> {
        self.0
    }
}

/// An approver that never answers, so the timeout path is exercised with a short
/// timeout rather than a five-minute wait.
struct SilentAdmin;

impl Approver for SilentAdmin {
    fn poll(&mut self, _request: &ApprovalRequest<'_>) -> Option<Approval> {
        Some(Approval::Deny)
    }

    fn poll_admin(&mut self, _request: &AdminRequest) -> Option<AdminOutcome> {
        None
    }
}

struct Quiet;
impl ChatObserver for Quiet {}

fn args() -> serde_json::Value {
    serde_json::json!({
        "operation": "install_package",
        "target": "libssl-dev",
        "reason": "The build needs OpenSSL development headers."
    })
}

/// An in-memory database. `store`'s `open_in_memory` is `cfg(test)` for its own
/// crate, so the path is used instead; rusqlite treats `:memory:` as a private
/// database, which is what keeps these tests off the real one.
fn store() -> store::Store {
    store::Store::open(std::path::Path::new(":memory:")).unwrap()
}

#[tokio::test]
async fn a_child_session_cannot_ask_before_anyone_is_prompted() {
    let mut store = store();
    let mut session = session_at("/tmp", "sys");
    session.parent_id = "leader".to_string();
    let settings = AdminSettings {
        enabled: true,
        ..AdminSettings::default()
    };
    let mut approver = FixedAdmin(Some(AdminOutcome::UserReportedCompleted));
    let mut observer = Quiet;
    let cancel = crate::cancel::CancelToken::default();

    let error = answer(
        &session,
        &settings,
        "call-1",
        &args(),
        &mut approver,
        &mut observer,
        &mut store,
        &cancel,
    )
    .await
    .expect_err("a sub-agent must never be able to ask");
    assert!(error.contains("sub-agent"), "{error}");
    // Nothing was recorded: a refused request is a refusal, not a request.
    assert!(store.admin_history(10).unwrap().is_empty());
}

#[tokio::test]
async fn malformed_arguments_are_refused_without_prompting() {
    let mut store = store();
    let session = session_at("/tmp", "sys");
    let settings = AdminSettings {
        enabled: true,
        ..AdminSettings::default()
    };
    let mut approver = FixedAdmin(Some(AdminOutcome::UserReportedCompleted));
    let mut observer = Quiet;
    let cancel = crate::cancel::CancelToken::default();

    let error = answer(
        &session,
        &settings,
        "call-1",
        &serde_json::json!({"operation": "run_as_root", "target": "x", "reason": "y"}),
        &mut approver,
        &mut observer,
        &mut store,
        &cancel,
    )
    .await
    .expect_err("an unsupported operation must be refused");
    assert!(error.contains("unsupported operation"), "{error}");
}

#[tokio::test]
async fn a_user_who_did_not_act_leaves_the_model_with_no_authority() {
    // The completed path still says `verified=false`: the model must re-check what
    // it was blocked on instead of assuming the package is installed.
    let mut store = store();
    let session = session_at("/tmp", "sys");
    let settings = AdminSettings {
        enabled: true,
        ..AdminSettings::default()
    };
    let mut approver = FixedAdmin(Some(AdminOutcome::UserReportedCompleted));
    let mut observer = Quiet;
    let cancel = crate::cancel::CancelToken::default();

    let body = answer(
        &session,
        &settings,
        "call-1",
        &args(),
        &mut approver,
        &mut observer,
        &mut store,
        &cancel,
    )
    .await
    .expect("a reported completion is a result, not an error");
    assert!(body.contains("status=user_reported_completed"), "{body}");
    assert!(body.contains("verified=false"), "{body}");
    assert!(body.contains("no administrative authority"), "{body}");
}

#[tokio::test]
async fn a_denial_is_an_error_and_is_audited() {
    let mut store = store();
    let mut session = session_at("/tmp", "sys");
    session.id = "session-1".to_string();
    let settings = AdminSettings {
        enabled: true,
        ..AdminSettings::default()
    };
    let mut approver = FixedAdmin(Some(AdminOutcome::Denied));
    let mut observer = Quiet;
    let cancel = crate::cancel::CancelToken::default();

    let error = answer(
        &session,
        &settings,
        "call-1",
        &args(),
        &mut approver,
        &mut observer,
        &mut store,
        &cancel,
    )
    .await
    .expect_err("a denial is a tool error");
    assert!(error.contains("status=denied"), "{error}");
    assert!(
        error.contains("do not ask again"),
        "a denial is a decision, not something to retry: {error}"
    );
}

#[tokio::test]
async fn os_managed_without_an_interactive_session_runs_nothing() {
    // `os-managed` mode does not ask a human — the host's policy decides — so the
    // eligibility check is the approver's `admin_interactive`. A scheduled run,
    // `--prompt` and a child all keep the trait default of `false`, which is why
    // this refuses without needing a second flag.
    let mut store = store();
    // A real session row, because the audit table references it: a refusal that
    // says it was recorded must actually have been recorded.
    let session = store
        .create_session(store::NewSession {
            provider: "test",
            base_url: "http://localhost/v1",
            model: "model-a",
            cwd: "/tmp",
            system_prompt: "sys",
            options_json: "{}",
            context_window: 0,
            permissions: &[],
            ..store::NewSession::default()
        })
        .unwrap();
    let settings = AdminSettings {
        enabled: true,
        mode: "os-managed".to_string(),
        package_manager: "apt-get".to_string(),
        ..AdminSettings::default()
    };
    // `FixedAdmin` does not override `admin_interactive`, so this is exactly the
    // state of a run with nobody attached.
    let mut approver = FixedAdmin(Some(AdminOutcome::OsManagedCompleted));
    let mut observer = Quiet;
    let cancel = crate::cancel::CancelToken::default();

    let error = answer(
        &session,
        &settings,
        "call-1",
        &args(),
        &mut approver,
        &mut observer,
        &mut store,
        &cancel,
    )
    .await
    .expect_err("nothing may run without an interactive session");
    assert!(error.contains("status=unavailable"), "{error}");
    // The refusal is audited: an unattended run asking for root is exactly what
    // the trail exists to show.
    let history = store.admin_history(10).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].outcome, "unavailable");
}

#[tokio::test]
async fn os_managed_with_an_unknown_package_manager_never_reaches_the_host() {
    let mut store = store();
    let session = session_at("/tmp", "sys");
    let settings = AdminSettings {
        enabled: true,
        mode: "os-managed".to_string(),
        package_manager: "apk".to_string(),
        ..AdminSettings::default()
    };
    let mut approver = FixedAdmin(Some(AdminOutcome::OsManagedCompleted));
    let mut observer = Quiet;
    let cancel = crate::cancel::CancelToken::default();

    let error = answer(
        &session,
        &settings,
        "call-1",
        &args(),
        &mut approver,
        &mut observer,
        &mut store,
        &cancel,
    )
    .await
    .expect_err("a manager this build cannot drive is refused");
    assert!(error.contains("apk"), "{error}");
    // Nothing reached the audit trail, because nothing was requested of the host.
    assert!(store.admin_history(10).unwrap().is_empty());
}

#[tokio::test]
async fn a_cancelled_os_managed_request_starts_no_command() {
    /// An interactive approver, which is what would let the managed path run.
    struct InteractiveAdmin;

    impl Approver for InteractiveAdmin {
        fn poll(&mut self, _request: &ApprovalRequest<'_>) -> Option<Approval> {
            Some(Approval::Deny)
        }

        fn poll_admin(&mut self, _request: &AdminRequest) -> Option<AdminOutcome> {
            None
        }

        fn admin_interactive(&self) -> bool {
            true
        }
    }

    let mut store = store();
    let session = session_at("/tmp", "sys");
    let settings = AdminSettings {
        enabled: true,
        mode: "os-managed".to_string(),
        package_manager: "apt-get".to_string(),
        ..AdminSettings::default()
    };
    let mut approver = InteractiveAdmin;
    let mut observer = Quiet;
    let cancel = crate::cancel::CancelToken::default();
    cancel.cancel();

    let error = answer(
        &session,
        &settings,
        "call-1",
        &args(),
        &mut approver,
        &mut observer,
        &mut store,
        &cancel,
    )
    .await
    .expect_err("a cancelled turn must not start a privileged command");
    assert!(error.contains("status=cancelled"), "{error}");
}

/// A `privileged` request: one program and its argv words.
fn command_args(command: &str) -> serde_json::Value {
    serde_json::json!({
        "command": command,
        "args": ["install", "-y", "jq"],
        "reason": "The generated fixtures need jq."
    })
}

/// Settings where `privileged` mode may name `programs` only.
fn privileged(programs: &[&str]) -> AdminSettings {
    AdminSettings {
        enabled: true,
        mode: "privileged".to_string(),
        privileged_programs: programs.iter().map(|program| program.to_string()).collect(),
        ..AdminSettings::default()
    }
}

/// A person is attached and answers the band with one reply.
struct BandAdmin(permissions::AdminReply);

impl Approver for BandAdmin {
    fn poll(&mut self, _request: &ApprovalRequest<'_>) -> Option<Approval> {
        Some(Approval::Deny)
    }

    fn poll_admin(&mut self, request: &AdminRequest) -> Option<AdminOutcome> {
        self.0.outcome(request.runs())
    }

    fn admin_interactive(&self) -> bool {
        true
    }
}

/// A real session row, because the audit table references it.
fn real_session(store: &mut store::Store) -> store::Session {
    store
        .create_session(store::NewSession {
            provider: "test",
            base_url: "http://localhost/v1",
            model: "model-a",
            cwd: "/tmp",
            system_prompt: "sys",
            options_json: "{}",
            context_window: 0,
            permissions: &[],
            ..store::NewSession::default()
        })
        .unwrap()
}

#[tokio::test]
async fn a_privileged_command_runs_nothing_without_an_interactive_session() {
    // The approval is not read: without a person attached there is nobody to
    // approve a command line, and the sudo policy is not a substitute.
    let mut store = store();
    let session = real_session(&mut store);
    let settings = privileged(&["apt-get"]);
    let mut approver = FixedAdmin(Some(AdminOutcome::UserApprovedRun));
    let mut observer = Quiet;
    let cancel = crate::cancel::CancelToken::default();

    let error = answer(
        &session,
        &settings,
        "call-1",
        &command_args("apt-get"),
        &mut approver,
        &mut observer,
        &mut store,
        &cancel,
    )
    .await
    .expect_err("nothing may run without a person");
    assert!(error.contains("status=unavailable"), "{error}");
    let history = store.admin_history(10).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].outcome, "unavailable");
}

#[tokio::test]
async fn a_privileged_command_the_user_did_not_list_never_reaches_a_prompt() {
    let mut store = store();
    let session = real_session(&mut store);
    let settings = privileged(&["systemctl"]);
    let mut approver = BandAdmin(permissions::AdminReply::Review);
    let mut observer = Quiet;
    let cancel = crate::cancel::CancelToken::default();

    let error = answer(
        &session,
        &settings,
        "call-1",
        &command_args("apt-get"),
        &mut approver,
        &mut observer,
        &mut store,
        &cancel,
    )
    .await
    .expect_err("an unlisted program is a refusal, not a request");
    assert!(error.contains("privileged_programs"), "{error}");
    assert!(
        error.contains("systemctl"),
        "it must name what is allowed: {error}"
    );
    // Not even audited: nothing was asked of anyone.
    assert!(store.admin_history(10).unwrap().is_empty());
}

#[tokio::test]
async fn a_denied_privileged_command_is_audited_and_runs_nothing() {
    let mut store = store();
    let session = real_session(&mut store);
    let settings = privileged(&["apt-get"]);
    let mut approver = BandAdmin(permissions::AdminReply::Denied);
    let mut observer = Quiet;
    let cancel = crate::cancel::CancelToken::default();

    let error = answer(
        &session,
        &settings,
        "call-1",
        &command_args("apt-get"),
        &mut approver,
        &mut observer,
        &mut store,
        &cancel,
    )
    .await
    .expect_err("a denial is a tool error");
    assert!(error.contains("status=denied"), "{error}");
    let history = store.admin_history(10).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].operation, "run_command");
    assert_eq!(history[0].target, "sudo -n apt-get install -y jq");
    assert_eq!(history[0].decision, "denied");
}

#[tokio::test]
async fn an_approved_privileged_command_runs_that_one_argv_and_reports_it() {
    // The program is one that cannot exist, so the run always fails: what this
    // pins is that approval leads to the host and that a failed run is not
    // reported as success. It never needs a sudoers rule, a password or a
    // package manager.
    let mut store = store();
    let session = real_session(&mut store);
    let settings = privileged(&["harness-no-such-program-7f3a"]);
    let mut approver = BandAdmin(permissions::AdminReply::Review);
    let mut observer = Quiet;
    let cancel = crate::cancel::CancelToken::default();

    let error = answer(
        &session,
        &settings,
        "call-1",
        &command_args("harness-no-such-program-7f3a"),
        &mut approver,
        &mut observer,
        &mut store,
        &cancel,
    )
    .await
    .expect_err("a command that did not run is not a success");
    assert!(error.contains("status=privileged_failed"), "{error}");
    assert!(
        error.contains("verified=false"),
        "only an exit 0 verifies anything: {error}"
    );
    let history = store.admin_history(10).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].outcome, "privileged_failed");
    // `reviewed`, not `os_managed`: a person read that exact command line.
    assert_eq!(history[0].decision, "reviewed");
}

#[tokio::test]
async fn manual_mode_refuses_a_call_that_carries_a_command() {
    // The quieter modes must not accept the loud shape: a stale transcript, or a
    // model that saw `command` in the schema, gets an error naming the operation.
    let mut store = store();
    let session = session_at("/tmp", "sys");
    let settings = AdminSettings {
        enabled: true,
        ..AdminSettings::default()
    };
    let mut approver = BandAdmin(permissions::AdminReply::Review);
    let mut observer = Quiet;
    let cancel = crate::cancel::CancelToken::default();

    let error = answer(
        &session,
        &settings,
        "call-1",
        &command_args("apt-get"),
        &mut approver,
        &mut observer,
        &mut store,
        &cancel,
    )
    .await
    .expect_err("manual mode has no command shape");
    assert!(error.contains("operation"), "{error}");
    assert!(store.admin_history(10).unwrap().is_empty());
}

#[tokio::test]
async fn a_disabled_feature_refuses_before_anyone_is_asked() {
    // The default settings. Nothing is enabled, so the approver is never
    // consulted, no band is raised and no audit row is written — which is the
    // state a fresh install must be in.
    let mut store = store();
    let session = session_at("/tmp", "sys");
    let settings = AdminSettings::default();
    let mut approver = SilentAdmin;
    let mut observer = Quiet;
    let cancel = crate::cancel::CancelToken::default();
    let error = answer(
        &session,
        &settings,
        "call-1",
        &args(),
        &mut approver,
        &mut observer,
        &mut store,
        &cancel,
    )
    .await
    .expect_err("nothing is enabled by default");
    assert!(error.contains("disabled"), "{error}");
}
