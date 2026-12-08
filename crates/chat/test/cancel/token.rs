use super::*;

#[test]
fn default_token_is_not_cancelled() {
    let token = CancelToken::default();
    assert!(!token.is_cancelled());
}


#[test]
fn cancel_is_visible_to_a_clone() {
    let token = CancelToken::default();
    let clone = token.clone();
    token.cancel();
    assert!(clone.is_cancelled());
    assert!(token.is_cancelled());
}


#[test]
fn reset_clears_cancellation() {
    let token = CancelToken::default();
    token.cancel();
    assert!(token.is_cancelled());
    token.reset();
    assert!(!token.is_cancelled());
}


#[test]
fn a_cancelled_tool_call_has_one_fixed_shape() {
    // The string the model reads for a call that never ran. Pinned literally:
    // the model is told what happened, and `[tool error: …]` is the prefix it
    // already understands.
    assert_eq!(
        crate::turn::cancellation_result("read_file"),
        "[tool error: read_file] cancelled before this tool ran"
    );
}


