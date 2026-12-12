//! Unit tests for the `subagent` feature.
//!
//! Everything here is offline: the parts worth pinning are the decisions (which
//! tools a child gets, which rules bound it, how the depth counter behaves, what
//! the parent reads back), not the HTTP request itself.

use super::*;
use crate::subagent::{
    compose_subagent_prompt, deeper, render_run_notes, tool_spec, DelegationObserver, NoteDigest,
};
use crate::{SubagentEvent, SubagentInfo};
use permissions::Rule;
use serde_json::json;
use std::sync::{Arc, Mutex};

fn parent_session(permissions: Vec<Rule>) -> store::Session {
    store::Session {
        id: "parent-session".to_string(),
        title: String::new(),
        provider: "test".to_string(),
        base_url: "http://localhost/v1".to_string(),
        dialect: "openai".to_string(),
        model: "model-a".to_string(),
        cwd: "/tmp".to_string(),
        system_prompt: "You are a test.".to_string(),
        options_json: "{}".to_string(),
        context_summary: String::new(),
        compacted_until: -1,
        context_window: 0,
        permissions,
        sandbox_grants: vec![],
        parent_id: String::new(),
        agent: String::new(),
        created_at: String::new(),
        updated_at: String::new(),
    }
}

// --------------------------------------------------------------- the request

/// A digest entry, built the way `run_subagent` builds it.
fn digest(subject: &str, first_line: &str) -> NoteDigest {
    NoteDigest {
        subject: subject.to_string(),
        first_line: first_line.to_string(),
    }
}

#[derive(Default)]
struct Recorded {
    attributions: Vec<String>,
    /// How many attributed blocks were closed (the trait method takes no text).
    attribution_ends: usize,
    /// Child-scoped starts.
    started: Vec<SubagentInfo>,
    /// Child-scoped structured events.
    events: Vec<SubagentEvent>,
    /// Child-scoped finishes, with the step count and stop reason the trait
    /// reports alongside the child's identity.
    finished: Vec<(SubagentInfo, usize, Option<String>)>,
    assistant: String,
    thinking: String,
    tool_calls: Vec<String>,
    tool_results: Vec<String>,
}

/// A cloneable handle onto a [`Recorded`].
///
/// `DelegationObserver` holds a `&mut dyn ChatObserver` for as long as it is
/// alive, so a test that asserts *between* deltas cannot also hold the borrow.
/// Going through `Arc<Mutex<_>>` lets the handle be cloned into the observer
/// while the test keeps one to read, and lets one observer span several blocks
/// (which is the case the once-per-block flag actually has to survive).
#[derive(Default, Clone)]
struct Labelled {
    inner: Arc<Mutex<Recorded>>,
}

impl Labelled {
    fn attributions(&self) -> Vec<String> {
        self.inner.lock().unwrap().attributions.clone()
    }

    fn attribution_ends(&self) -> usize {
        self.inner.lock().unwrap().attribution_ends
    }

    fn assistant(&self) -> String {
        self.inner.lock().unwrap().assistant.clone()
    }

    fn thinking(&self) -> String {
        self.inner.lock().unwrap().thinking.clone()
    }

    fn tool_calls(&self) -> Vec<String> {
        self.inner.lock().unwrap().tool_calls.clone()
    }

    fn tool_results(&self) -> Vec<String> {
        self.inner.lock().unwrap().tool_results.clone()
    }

    fn started(&self) -> Vec<SubagentInfo> {
        self.inner.lock().unwrap().started.clone()
    }

    fn events(&self) -> Vec<SubagentEvent> {
        self.inner.lock().unwrap().events.clone()
    }

    fn finished(&self) -> Vec<(SubagentInfo, usize, Option<String>)> {
        self.inner.lock().unwrap().finished.clone()
    }
}

impl ChatObserver for Labelled {
    fn attribution(&mut self, who: &str) {
        self.inner
            .lock()
            .unwrap()
            .attributions
            .push(who.to_string());
    }

    fn attribution_end(&mut self) {
        self.inner.lock().unwrap().attribution_ends += 1;
    }

    fn subagent_started(&mut self, child: &SubagentInfo) {
        self.inner.lock().unwrap().started.push(child.clone());
    }

    fn subagent_event(&mut self, event: &SubagentEvent) {
        self.inner.lock().unwrap().events.push(event.clone());
    }

    fn subagent_finished(&mut self, child: &SubagentInfo, steps: usize, stopped: Option<&str>) {
        self.inner.lock().unwrap().finished.push((
            child.clone(),
            steps,
            stopped.map(str::to_string),
        ));
    }

    fn assistant_delta(&mut self, text: &str) {
        self.inner.lock().unwrap().assistant.push_str(text);
    }

    fn thinking_delta(&mut self, text: &str) {
        self.inner.lock().unwrap().thinking.push_str(text);
    }

    fn tool_call(&mut self, name: &str, _arguments: &str) {
        self.inner
            .lock()
            .unwrap()
            .tool_calls
            .push(name.to_string());
    }

    fn tool_result(&mut self, name: &str, _text: &str, _is_error: bool) {
        self.inner
            .lock()
            .unwrap()
            .tool_results
            .push(name.to_string());
    }
}


mod spec;
mod depth;
mod lane;
mod report;
mod digest;
mod prompt;
mod tool_spec;
mod observer_tests;
