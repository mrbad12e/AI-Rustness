use super::*;

/// Sends a code-review request for `target` (defaults to the current directory)
/// to the model, appending the review as a user turn. Files are read with
/// `expand_with_installed_agents` so they are attached exactly like `@path` content.
pub(super) async fn review_code(
    client: &Client,
    session: &mut Session,
    api_key: &str,
    options: &SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    store: &mut Store,
    target: Option<&str>,
    observer: &mut dyn ChatObserver,
    approver: &mut dyn Approver,
    cancel: &CancelToken,
) -> Result<()> {
    let target = target.unwrap_or(".");
    let cwd = std::env::current_dir()
        .map(|d| d.to_string_lossy().to_string())
        .unwrap_or_else(|_| ".".to_string());

    // Read the target files using the same mention-resolution machinery that
    // @path uses, so large/binary files are handled consistently.
    let expanded = expand_with_installed_agents(target, std::path::Path::new(&cwd));
    for warning in &expanded.warnings {
        observer.warning(warning);
    }

    // If no files could be attached at all, the expanded text is just the raw
    // path; review that path directly so the model can report the problem.
    let file_block = if expanded.text == target {
        format!("<path>{}</path>", target)
    } else {
        expanded.text
    };

    let review_prompt = format!(
        "Please review the following code from path `{}` in this project.\n\n\
         For each issue you find, report:\n\
         1. File and line (if known)\n\
         2. Severity: minor / major / critical\n\
         3. A clear description of the problem\n\
         4. A suggested fix\n\n\
         Be concise and focus on correctness, bugs, security, and maintainability.\
         Do not just praise the code; look for real issues.\n\n{}",
        target, file_block
    );

    history.push(ChatMessage {
        role: "user".to_string(),
        content: Some(review_prompt.clone()),
        tool_call_id: None,
        tool_calls: None,
    });
    store.append_message(&session.id, *next_seq, &NewMessage::user(&review_prompt))?;
    *next_seq += 1;

    run_turn(
        client,
        session,
        api_key,
        options,
        history,
        next_seq,
        store,
        observer,
        approver,
        &Steering::default(),
        cancel,
    )
    .await
    .map(|_| ())
}

