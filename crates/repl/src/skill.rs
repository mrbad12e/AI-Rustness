use super::*;

/// Runs one turn under an installed skill: `/skill:<name> <task>`.
///
/// The turn is an ordinary one — the model gets the skill's instructions as a
/// user message and works normally, with this session's rules and tools. Nothing
/// here widens a permission: a skill is a *procedure*, and the block it is
/// wrapped in says so.
///
/// The task is `@`-expanded before the prompt is composed, but the skill file is
/// not: `SKILL.md` is prose a user wrote, so a code sample containing `@media` or
/// a decorator is not a mention. That is also why this does not simply call
/// `run_once_report`, whose job is to expand the whole line.
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_skill(
    client: &Client,
    session: &mut Session,
    api_key: &str,
    options: &SessionOptions,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    store: &mut Store,
    invocation: commands::SkillInvocation,
    observer: &mut dyn ChatObserver,
    approver: &mut dyn Approver,
    cancel: &CancelToken,
) -> Result<()> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let expanded = expand_with_installed_agents(&invocation.task, &cwd);
    for warning in &expanded.warnings {
        observer.warning(warning);
    }
    // The task may name `@image.png`; the same reader the typed path uses, so a
    // skill invocation does not leave an `[image attached: …]` line with no picture.
    let images = load_pending_images(&expanded.images, observer);
    let invocation = invocation.with_task(expanded.text);

    observer.info(&format!(
        "Running skill '{}' from {} for: {}",
        invocation.name,
        invocation.path.display(),
        invocation.display()
    ));

    submit_turn_with_images(
        client,
        session,
        api_key,
        options,
        history,
        next_seq,
        store,
        &invocation.prompt(),
        &images,
        observer,
        approver,
        &Steering::default(),
        cancel,
    )
    .await
    .map(|_| ())
}
