//! Interactive confirmation handlers for state-changing slash commands.

use super::*;

/// Applies a `/memorize` confirmation typed as `y`.
pub(super) fn apply_memorize_confirmation(
    chat: &mut ChatSession<'_>,
    plan: &app::memorize::Plan,
    memory: &store::MemoryStore,
    text: &str,
) -> SubmissionResult {
    if text.trim().eq_ignore_ascii_case("y") {
        match apply_memorize(chat.store(), memory, plan) {
            Ok(applied) => {
                for line in app::memorize::report_lines(&applied) {
                    chat.info(line);
                }
            }
            Err(error) => chat.error(format!("Could not apply the memory plan: {:#}", error)),
        }
    } else {
        chat.info("Memory plan discarded; nothing was changed.");
    }
    SubmissionResult::Continue
}

pub(super) fn confirm_skill_remove(
    chat: &mut ChatSession<'_>,
    name: &str,
    scope: commands::SkillScope,
    text: &str,
) -> SubmissionResult {
    if text.trim().eq_ignore_ascii_case("y") {
        let store = if scope == commands::SkillScope::Project {
            commands::SkillStore::for_project(
                std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")),
            )
        } else {
            match commands::SkillStore::default() {
                Ok(store) => store,
                Err(error) => {
                    chat.error(format!("Could not open skill store: {error:#}"));
                    return SubmissionResult::Continue;
                }
            }
        };
        match store.remove(name) {
            Ok(true) => chat.info(format!("Skill '{}' removed.", name)),
            Ok(false) => chat.warning(format!("Skill '{}' not found.", name)),
            Err(error) => chat.error(format!("Could not remove skill '{}': {:#}", name, error)),
        }
    } else {
        chat.info(format!("Skill '{}' kept.", name));
    }
    SubmissionResult::Continue
}

/// `/workflow add` confirmation: saves the draft through `store.save`, which
/// rejects an empty step list and duplicate names.
pub(super) fn confirm_workflow_draft(
    chat: &mut ChatSession<'_>,
    name: &str,
    draft: &commands::WorkflowDraft,
    text: &str,
) -> SubmissionResult {
    if text.trim().eq_ignore_ascii_case("y") {
        let store = match commands::WorkflowStore::default() {
            Ok(store) => store,
            Err(error) => {
                chat.error(format!("Could not open workflow store: {error:#}"));
                return SubmissionResult::Continue;
            }
        };
        if draft.included.is_empty() {
            chat.error(format!("Workflow '{name}' has no steps; nothing saved."));
        } else {
            let workflow = commands::Workflow::new(name, "", draft.included.clone());
            match store.save(&workflow) {
                Ok(()) => chat.info(format!("Saved workflow '{name}'.")),
                Err(error) => chat.error(format!("Could not save workflow '{name}': {error:#}")),
            }
        }
    } else {
        chat.info(format!("Workflow '{name}' not saved."));
    }
    SubmissionResult::Continue
}

/// `/workflow remove` confirmation.
pub(super) fn confirm_workflow_remove(
    chat: &mut ChatSession<'_>,
    name: &str,
    text: &str,
) -> SubmissionResult {
    if text.trim().eq_ignore_ascii_case("y") {
        let store = match commands::WorkflowStore::default() {
            Ok(store) => store,
            Err(error) => {
                chat.error(format!("Could not open workflow store: {error:#}"));
                return SubmissionResult::Continue;
            }
        };
        match store.remove(name) {
            Ok(true) => chat.info(format!("Removed workflow '{name}'.")),
            Ok(false) => chat.warning(format!("Workflow '{name}' not found.")),
            Err(error) => chat.error(format!("Could not remove workflow '{name}': {error:#}")),
        }
    } else {
        chat.info(format!("Workflow '{name}' kept."));
    }
    SubmissionResult::Continue
}
