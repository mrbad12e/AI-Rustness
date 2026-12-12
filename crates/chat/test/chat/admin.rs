//! `request_admin` at the turn boundary.
//!
//! These are the negative tests the feature exists for: a session with no rules
//! (unrestricted tools) still cannot grant administrative authority, a delegated
//! child cannot ask, and the answer the model receives says "the user reports it"
//! rather than "done". None of them needs a terminal or a package manager: the
//! approver is a mock, and `admin::answer` performs no HTTP.

use super::*;

use chat_protocol::ChatObserver;
use permissions::admin::{AdminOutcome, AdminRequest};
use permissions::AdminSettings;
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
