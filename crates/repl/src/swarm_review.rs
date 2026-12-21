//! The native interactive review entry point shared by the REPL and the TUI.
//!
//! Both frontends dispatch a leading `@swarm-god <goal>` here. The service owns
//! eligibility, preflight, the owning transcript's user/final entries, and the
//! call into `swarm::review_with_decision`; the frontends own only how a summary
//! is confirmed and how progress is drawn. Ordinary `@agent` mentions and the
//! generic `subagent` tool never pass through this module. `inspect_run` backs the
//! read-only `/swarm [<run_id>]` command in both frontends.

use std::collections::BTreeMap;

use anyhow::{Context as _, Result, bail, ensure};
use app::config::AgentsConfig;
use app::mentions::SWARM_GOD_AGENT;
use chat::{CancelToken, ChatMessage, ChatObserver, Role};
use reqwest::Client;
use store::{NewMessage, Session, Store};

/// A trusted dispatch says the goal was newly typed at an interactive root
/// prompt. The fields are private so a caller cannot assemble one accidentally;
/// the service still re-checks session lineage and goal text.
pub struct NativeReviewInvocation<'a> {
    session: &'a Session,
    goal: &'a str,
    project_root: &'a str,
    _private: (),
}

impl<'a> NativeReviewInvocation<'a> {
    pub fn interactive(session: &'a Session, goal: &'a str, project_root: &'a str) -> Self {
        Self {
            session,
            goal,
            project_root,
            _private: (),
        }
    }
}

/// Why a native review invocation was refused before any run or provider call.
fn validate_invocation(
    invocation: &NativeReviewInvocation<'_>,
    persona_installed: bool,
    decision_installed: bool,
) -> Result<()> {
    ensure!(
        invocation.session.parent_id.is_empty(),
        "`@swarm-god` requires a root session; a delegated session cannot start a native review"
    );
    ensure!(
        !invocation.goal.trim().is_empty(),
        "usage: @swarm-god <goal>"
    );
    ensure!(
        !invocation.project_root.trim().is_empty(),
        "a native review needs a project root"
    );
    ensure!(
        persona_installed,
        "`@swarm-god` requires the installed `swarm-god` agent persona; restore ~/.agents/agents/swarm-god.json or install it with `/agent add swarm-god`"
    );
    ensure!(
        decision_installed,
        "`@swarm-god` requires an installed swarm decision layer; configure [swarm.decision] and a credentialed provider, then restart"
    );
    Ok(())
}

fn swarm_god_installed() -> bool {
    agents::AgentStore::open()
        .ok()
        .and_then(|store| store.get(SWARM_GOD_AGENT).ok().flatten())
        .is_some()
}

/// Resolve and validate the decision endpoint before we write a transcript row
/// or create a run. No network request is sent here; a missing credential is a
/// local refusal rather than a fallback to another provider.
fn preflight_decision(
    settings: &::swarm::DecisionSettings,
    resolver: &dyn ::swarm::decision::DecisionEndpointResolver,
    session: &Session,
) -> Result<()> {
    settings
        .validate()
        .context("validating decision settings")?;
    let selection = settings
        .selection(session)
        .context("selecting the decision endpoint")?;
    let resolved = resolver
        .resolve(&selection)
        .context("resolving the decision endpoint")?;
    ensure!(
        resolved.session.provider == selection.provider
            && resolved.session.model == selection.model,
        "resolver changed the configured decision endpoint"
    );
    ensure!(
        !resolved.api_key.is_empty(),
        "decision endpoint has no credential"
    );
    Ok(())
}

fn worker_models(project_root: &str, cfg: &AgentsConfig) -> Result<BTreeMap<String, Vec<String>>> {
    let roster = app::workers::load(project_root)
        .map_err(|error| anyhow::anyhow!("reading worker roster: {error}"))?;
    let known: Vec<String> = cfg.keys().cloned().collect();
    Ok(app::workers::text_models(&roster, &known))
}

/// Validate eligibility, resolve the model roster, preflight the decision
/// endpoint, and run the native read-only reviewer.
///
/// The user goal and the final rendered result are appended to the owning root
/// transcript exactly once. On success the rendered result is also sent to
/// `observer.assistant` once, so both frontends display the same text.
#[allow(clippy::too_many_arguments)]
pub async fn native_review(
    client: &Client,
    store: &mut Store,
    session: &Session,
    api_key: &str,
    goal: &str,
    project_root: &str,
    cfg: &AgentsConfig,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    observer: &mut dyn ChatObserver,
    cancel: &CancelToken,
    confirm: impl AsyncFnOnce(String) -> bool,
) -> Result<::swarm::ReviewResult> {
    let invocation = NativeReviewInvocation::interactive(session, goal, project_root);
    validate_invocation(&invocation, swarm_god_installed(), true)?;
    let layer = ::swarm::decision::installed().ok_or_else(|| {
        anyhow::anyhow!(
            "`@swarm-god` requires an installed swarm decision layer; configure [swarm.decision] and restart"
        )
    })?;
    preflight_decision(&layer.settings, layer.resolver.as_ref(), session)?;
    let models = worker_models(project_root, cfg)?;
    native_review_with_layer(
        client,
        store,
        session,
        api_key,
        invocation,
        &models,
        history,
        next_seq,
        observer,
        cancel,
        &layer.settings,
        layer.resolver.as_ref(),
        true,
        confirm,
    )
    .await
}

/// The shared implementation with an explicit decision layer, so tests can use
/// a scripted resolver without installing a process-wide one.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn native_review_with_layer(
    client: &Client,
    store: &mut Store,
    session: &Session,
    api_key: &str,
    invocation: NativeReviewInvocation<'_>,
    models: &BTreeMap<String, Vec<String>>,
    history: &mut Vec<ChatMessage>,
    next_seq: &mut i64,
    observer: &mut dyn ChatObserver,
    cancel: &CancelToken,
    settings: &::swarm::DecisionSettings,
    resolver: &dyn ::swarm::decision::DecisionEndpointResolver,
    persona_installed: bool,
    confirm: impl AsyncFnOnce(String) -> bool,
) -> Result<::swarm::ReviewResult> {
    validate_invocation(&invocation, persona_installed, true)?;
    preflight_decision(settings, resolver, session)?;

    // The owning transcript gets the user goal once, before planning. A refusal
    // above this line writes nothing and creates no run.
    history.push(ChatMessage::new(Role::USER, invocation.goal.to_string()));
    store.append_message(&session.id, *next_seq, &NewMessage::user(invocation.goal))?;
    *next_seq += 1;

    let outcome = ::swarm::review_with_decision(
        client,
        store,
        session,
        api_key,
        invocation.project_root,
        invocation.goal,
        models,
        observer,
        cancel,
        settings,
        resolver,
        confirm,
    )
    .await;
    match outcome {
        Ok(result) => {
            let rendered = ::swarm::render(&result);
            history.push(ChatMessage::new(Role::ASSISTANT, rendered.clone()));
            store.append_message(
                &session.id,
                *next_seq,
                &NewMessage::assistant(Some(&rendered), None, None),
            )?;
            *next_seq += 1;
            observer.assistant(&rendered);
            Ok(result)
        }
        Err(error) => {
            let message = format!("swarm review failed: {error:#}");
            history.push(ChatMessage::new(Role::ASSISTANT, message.clone()));
            store.append_message(
                &session.id,
                *next_seq,
                &NewMessage::assistant(Some(&message), None, None),
            )?;
            *next_seq += 1;
            bail!("{message}");
        }
    }
}

/// Read-only run inspection for `/swarm [<run_id>]`. No provider call, cursor
/// move or transcript append happens here.
pub fn inspect_run(store: &Store, session_id: &str, run_id: Option<&str>) -> Result<String> {
    let id = match run_id.map(str::trim).filter(|id| !id.is_empty()) {
        Some(id) => id.to_string(),
        None => match store.latest_run_for_session(session_id)? {
            Some(run) => run.id,
            None => return Ok("No swarm runs for this session yet.".to_string()),
        },
    };
    let inspection = ::swarm::inspect(store, &id)?;
    Ok(::swarm::render_inspection(&inspection))
}

#[cfg(test)]
#[path = "../test/swarm_review.rs"]
mod tests;
