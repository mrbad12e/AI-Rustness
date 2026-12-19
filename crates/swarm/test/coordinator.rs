//! The coordinator's pure half: prompt assembly, the reply reader, and the agreement
//! between the response schema and the parser.
//!
//! The network half (`start`) is exercised end to end against a scripted provider in
//! `fake-model/run_swarm_plan.py`, because a fake `reqwest::Client` would test the
//! mock rather than the request.

use std::path::PathBuf;

use crate::coordinator::{PROMPT, clip, judge, system_prompt};
use crate::{
    Candidates, Capability, Context, Limits, ProposedPlan, Refused, RunRequest, WorkspaceMode,
    extract_json, parse_plan, plan_format,
};

fn request() -> RunRequest {
    RunRequest {
        goal: "Find every place the parser is called and report the call sites".to_string(),
        owner_session_id: "session-owner".to_string(),
        project_root: PathBuf::from("/project"),
        limits: Limits::default(),
        candidates: Candidates::new(
            vec!["nvidia".to_string(), "openrouter".to_string()],
            vec!["explorer".to_string()],
        ),
        orchestrator: store::Session {
            id: "session-orchestrator".to_string(),
            title: String::new(),
            provider: "nvidia".to_string(),
            base_url: String::new(),
            model: "planner-model".to_string(),
            dialect: "openai".to_string(),
            cwd: "/project".to_string(),
            system_prompt: String::new(),
            options_json: String::new(),
            context_summary: String::new(),
            compacted_until: -1,
            context_window: 0,
            permissions: Vec::new(),
            sandbox_grants: Vec::new(),
            parent_id: String::new(),
            agent: String::new(),
            created_at: String::new(),
            updated_at: String::new(),
        },
        api_key: "not-a-real-key".to_string(),
    }
}

fn context() -> Context {
    Context {
        limits: Limits::default(),
        candidates: Candidates::new(
            vec!["nvidia".to_string(), "openrouter".to_string()],
            vec!["explorer".to_string()],
        ),
        root: PathBuf::from("/project"),
        allow_writes: false,
    }
}

// --- the prompt ------------------------------------------------------------

#[test]
fn the_prompt_carries_the_procedure_and_this_runs_facts() {
    let prompt = system_prompt(&request());
    // The code-owned procedure, verbatim: a run must not lose its instructions.
    assert!(prompt.starts_with(PROMPT), "the procedure must come first");
    assert!(prompt.contains("Find every place the parser is called"));
    assert!(prompt.contains("/project"));
    // Limits are rendered from the value, so a custom `Limits` is described correctly.
    assert!(prompt.contains("at most 8 task(s) in one plan"));
    assert!(
        prompt.contains("96 for the run"),
        "the run total, not the per-task cap"
    );
    assert!(prompt.contains("nvidia, openrouter"));
    assert!(prompt.contains("agents: explorer"));
    // No roster recorded: the prompt says so per provider rather than listing nothing,
    // because an empty line reads as "it serves no model".
    assert!(
        prompt.contains("- nvidia: any model (no roster entry for it)"),
        "{prompt}"
    );
    assert!(prompt.contains("- openrouter: any model"), "{prompt}");
}

#[test]
fn the_prompt_lists_each_providers_recorded_models() {
    use std::collections::BTreeMap;
    let mut request = request();
    let mut models = BTreeMap::new();
    models.insert(
        "nvidia".to_string(),
        vec!["nemotron".to_string(), "llama-3.1".to_string()],
    );
    request.candidates = request.candidates.with_models(models);
    let prompt = system_prompt(&request);
    assert!(prompt.contains("- nvidia: nemotron, llama-3.1"), "{prompt}");
    assert!(
        prompt.contains("- openrouter: any model (no roster entry for it)"),
        "{prompt}"
    );
}

#[test]
fn an_empty_candidate_list_says_so_instead_of_looking_like_an_empty_line() {
    // Fail-closed visibility: a prompt that silently omitted the section would read as
    // "there are no restrictions" to a model, which is the opposite of what an empty
    // `Candidates` means (nothing is installed, so nothing may be named).
    let mut request = request();
    request.candidates = Candidates::default();
    let prompt = system_prompt(&request);
    assert!(prompt.contains("providers: none configured"), "{prompt}");
    assert!(prompt.contains("agents: none installed"), "{prompt}");
}

#[test]
fn the_prompt_never_restates_a_limit_as_prose() {
    // The prose is shared by every run; a number written into it would be a second
    // source of truth for a value the coordinator owns.
    assert!(!PROMPT.contains("max_plans"));
    assert!(!PROMPT.contains("96"));
    assert!(PROMPT.contains("The caps below are hard"));
}

// --- the reply reader ------------------------------------------------------

#[test]
fn a_fenced_reply_is_still_read() {
    // A provider that ignores the schema and answers in a code fence must not cost the
    // run a whole proposal round.
    let reply = "Here is the plan:\n\n```json\n{\"tasks\": [{\"title\": \"t\", \"brief\": \"b\", \
                 \"acceptance\": [\"a\"]}]}\n```\n";
    let accepted = judge(reply, &context()).unwrap();
    assert_eq!(accepted.tasks.len(), 1);
    assert_eq!(accepted.tasks[0].id, "t1");
}

#[test]
fn a_reply_with_no_json_is_refused_as_unreadable() {
    let refused = judge("I would rather discuss the plan first.", &context()).unwrap_err();
    assert_eq!(refused.codes(), vec!["unreadable-reply"]);
    // The detail quotes the reply, clipped: a looping reply must not be pasted whole
    // into an audit line the ledger stores.
    assert!(
        refused.audit().contains("I would rather discuss"),
        "{}",
        refused.audit()
    );
}

#[test]
fn json_that_is_not_a_plan_is_a_different_refusal_from_no_json() {
    let refused = judge("{\"plan\": []}", &context()).unwrap_err();
    assert_eq!(refused.codes(), vec!["malformed-plan"]);
    assert!(refused.audit().contains("tasks"), "{}", refused.audit());
}

#[test]
fn the_coordinator_applies_exactly_the_validators_rules() {
    // Not a second copy of the rules: the same `validate_plan`, so a rule cannot hold on
    // one path and not the other.
    let reply = r#"{"tasks":[{"title":"t","brief":"b","acceptance":["a"],"agent":"ghost"}]}"#;
    let refused = judge(reply, &context()).unwrap_err();
    assert_eq!(refused.codes(), vec!["unknown-agent"]);
}

#[test]
fn the_outermost_braces_are_what_is_read() {
    assert_eq!(extract_json("  {\"a\": 1}  \n"), Some("{\"a\": 1}"));
    assert_eq!(extract_json("text {\"a\": 1} more"), Some("{\"a\": 1}"));
    assert_eq!(extract_json("no object here"), None);
    // A closer before an opener is not an object: reading `}{` as JSON would hand serde
    // a string that cannot parse and blame the model for it.
    assert_eq!(extract_json("}{"), None);
}

// --- the schema and the parser must agree ----------------------------------

#[test]
fn the_response_schema_names_and_shapes_match_what_serde_accepts() {
    let format = plan_format();
    assert_eq!(format.name(), "swarm_plan", "OpenAI's alphabet only");
    assert!(
        !format.is_strict(),
        "strict mode requires every property in `required`, which optional task fields \
         cannot satisfy"
    );

    // The minimal object the schema declares must be a plan serde accepts. This is the
    // test that fails if a field is renamed in one place only — a provider would satisfy
    // the schema while the parser refused its reply.
    let schema = format.schema();
    let required: Vec<&str> = schema["required"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect();
    assert_eq!(required, vec!["tasks"]);

    let task = &schema["properties"]["tasks"]["items"];
    let task_required: Vec<&str> = task["required"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect();
    assert_eq!(task_required, vec!["title", "brief", "acceptance"]);

    let minimal = r#"{"tasks":[{"title":"t","brief":"b","acceptance":["a"]}]}"#;
    assert!(parse_plan(minimal).is_ok());
}

#[test]
fn every_enum_the_schema_advertises_is_a_spelling_serde_understands() {
    let schema = plan_format().schema().clone();
    let task = &schema["properties"]["tasks"]["items"]["properties"];

    for value in task["capability_profile"]["enum"].as_array().unwrap() {
        let spelling = value.as_str().unwrap();
        let json = format!(
            r#"{{"tasks":[{{"title":"t","brief":"b","acceptance":["a"],"capability_profile":"{spelling}"}}]}}"#
        );
        assert!(
            parse_plan(&json).is_ok(),
            "the schema advertises capability {spelling:?}, which serde does not accept"
        );
    }
    for value in task["workspace_mode"]["enum"].as_array().unwrap() {
        let spelling = value.as_str().unwrap();
        let json = format!(
            r#"{{"tasks":[{{"title":"t","brief":"b","acceptance":["a"],"workspace_mode":"{spelling}"}}]}}"#
        );
        assert!(
            parse_plan(&json).is_ok(),
            "the schema advertises workspace mode {spelling:?}, which serde does not accept"
        );
    }
}

#[test]
fn the_schema_offers_every_capability_the_validator_can_enforce() {
    // Slice C compiles write scopes into policy rules *and* sandbox mounts, so
    // `repo_write` is advertised now; withholding it would invite a plan the
    // validator accepts while the schema never mentioned it.
    let schema = plan_format().schema().clone();
    let capabilities =
        schema["properties"]["tasks"]["items"]["properties"]["capability_profile"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap().to_string())
            .collect::<Vec<_>>();
    assert!(
        capabilities.contains(&"repo_write".to_string()),
        "{capabilities:?}"
    );
    assert!(Capability::RepoWrite.writes());
    assert!(!Capability::RepoReadonly.writes());
    // The two fields a write plan needs are offered, or the model cannot say them.
    let properties = &schema["properties"]["tasks"]["items"]["properties"];
    assert!(properties.get("write_scopes").is_some());
    assert!(properties.get("exclusive").is_some());
}

#[test]
fn the_accepted_plan_type_is_what_a_refusal_cannot_produce() {
    let refused = judge("{\"tasks\":[]}", &context()).unwrap_err();
    assert!(matches!(refused, Refused { .. }));
    let plan: ProposedPlan = parse_plan(
        r#"{"tasks":[{"title":"t","brief":"b","acceptance":["a"],"workspace_mode":"shared_readonly"}]}"#,
    )
    .unwrap();
    assert_eq!(plan.tasks[0].workspace_mode, WorkspaceMode::SharedReadonly);
}

#[test]
fn a_long_reply_is_clipped_and_marked() {
    let long = "x".repeat(10);
    assert_eq!(clip(&long, 10), long, "an exact fit is not clipped");
    let clipped = clip(&long, 4);
    assert_eq!(clipped, "xxxx…", "a clip says so");
}
