//! Stale tool calls must not reactivate background delegation.
use super::*;
use crate::{CancelToken, TurnMode};
use chat_protocol::{ChatMessage, Role, SessionOptions};

#[tokio::test]
async fn background_delegation_is_rejected_even_with_legacy_opt_in() {
    for mode in [
        TurnMode::default(),
        TurnMode::interactive().with_background_subagents(true),
    ] {
        let (url, _) = serve_denied_twice_then_ok(
            "subagent",
            r#"{"agent":"explorer","task":"Inspect files","scope":"repo","background":true}"#,
        );
        let (mut store, mut session, _db) = denial_fixture(&url, &[], "background-disabled");
        let mut history = vec![ChatMessage::new(Role::USER, "Delegate.")];
        let mut next_seq = 1;
        let names = ["subagent", "background_poll", "background_kill"].map(String::from);
        crate::with_turn_mode(
            mode,
            crate::run_turn_with(
                &reqwest::Client::new(),
                &mut session,
                "",
                &SessionOptions::from_json(r#"{"stream":false}"#),
                &mut history,
                &mut next_seq,
                &mut store,
                &mut PrintObserver::default(),
                &mut permissions::DenyApprover,
                &names,
                &CancelToken::default(),
                None,
                None,
            ),
        )
        .await
        .expect("parent turn");
        let rows = store
            .load_session(&session.id)
            .expect("load session")
            .messages;
        assert!(rows.iter().any(|row| {
            row.role == "tool"
                && row
                    .content
                    .as_deref()
                    .unwrap_or_default()
                    .contains("background delegation is disabled")
        }));
        assert!(tools::list_background_jobs_for(&session.id).is_empty());
    }
}

#[test]
fn delegation_defaults_to_foreground_and_rejects_invalid_flags() {
    let mut args = serde_json::json!({"agent":"explorer", "task":"Inspect files"});
    assert!(!crate::SubagentRequest::parse(&args).unwrap().background);
    args["background"] = serde_json::json!(false);
    assert!(!crate::SubagentRequest::parse(&args).unwrap().background);
    args["background"] = serde_json::json!("false");
    assert!(crate::SubagentRequest::parse(&args).is_err());
}
