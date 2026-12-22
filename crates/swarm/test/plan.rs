//! Slice B's "done when": malformed, over-budget, cyclic, unauthorized, unknown-agent
//! and workspace-escaping plans are refused **in code**, each with an audit reason.
//!
//! These run against the pure validator, so they need no model, no server and no
//! database — which is the point of keeping the plan contract in its own crate.

use std::path::PathBuf;

use crate::{
    AcceptedPlan, Budget, Candidates, Capability, Context, Limits, ProposedPlan, ProposedTask,
    Refused, WorkspaceMode, parse_plan, validate_plan,
};

/// A context that knows two providers and one agent, rooted at `/project`.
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

fn task(title: &str) -> ProposedTask {
    ProposedTask {
        title: title.to_string(),
        brief: format!("Do the thing called {title}."),
        role: None,
        agent: None,
        provider: None,
        model: None,
        depends_on: Vec::new(),
        workspace_mode: WorkspaceMode::SharedReadonly,
        capability_profile: Capability::RepoReadonly,
        write_scopes: Vec::new(),
        exclusive: false,
        acceptance: vec!["The report cites the files it looked at".to_string()],
        workspace: None,
        budget: Budget::default(),
    }
}

fn plan(tasks: Vec<ProposedTask>) -> ProposedPlan {
    ProposedPlan { tasks }
}

fn refuse(plan: Submitted, context: &Context) -> Refused {
    match plan {
        Submitted::Json(json) => match parse_plan(&json) {
            Ok(plan) => {
                validate_plan(&plan, context).expect_err("the plan should have been refused")
            }
            Err(refused) => refused,
        },
        Submitted::Plan(plan) => {
            validate_plan(&plan, context).expect_err("the plan should have been refused")
        }
    }
}

enum Submitted {
    Json(String),
    Plan(ProposedPlan),
}

impl From<ProposedPlan> for Submitted {
    fn from(plan: ProposedPlan) -> Self {
        Submitted::Plan(plan)
    }
}

// --- the accepted path ------------------------------------------------------

#[test]
fn a_minimal_task_is_accepted_with_its_defaults_filled_in() {
    let accepted = validate_plan(&plan(vec![task("Inspect the parser")]), &context()).unwrap();
    assert_eq!(accepted.tasks.len(), 1);

    let only = &accepted.tasks[0];
    assert_eq!(only.id, "t1");
    assert_eq!(only.index, 0);
    // A role is a label, and an unnamed one gets a neutral name rather than none.
    assert_eq!(only.role, "worker");
    // The fail-closed defaults: read the project, share the checkout, no persona.
    assert_eq!(only.capability, Capability::RepoReadonly);
    assert_eq!(only.workspace_mode, WorkspaceMode::SharedReadonly);
    assert!(only.agent.is_none() && only.provider.is_none() && only.model.is_none());
    assert_eq!(only.budget, Budget::default());
    assert_eq!(
        accepted.total_requests(),
        u64::from(Budget::default().requests)
    );
}

#[test]
fn the_json_shape_from_the_architecture_doc_is_accepted_verbatim() {
    // §4's example, with the two fields the coordinator owns (`id`) absent.
    let json = r#"{
        "tasks": [{
            "title": "Inspect existing auth design",
            "brief": "Find the authentication flow and report entry points, files, and risks.",
            "role": "explorer",
            "agent": "explorer",
            "provider": null,
            "model": null,
            "depends_on": [],
            "workspace_mode": "shared_readonly",
            "capability_profile": "repo_readonly",
            "acceptance": ["Cite relevant files and symbols", "Do not edit files"],
            "budget": {"requests": 12, "tool_calls": 40, "wall_seconds": 900}
        }]
    }"#;
    let accepted = validate_plan(&parse_plan(json).unwrap(), &context()).unwrap();
    assert_eq!(accepted.tasks[0].role, "explorer");
    assert_eq!(accepted.tasks[0].agent.as_deref(), Some("explorer"));
    assert_eq!(accepted.tasks[0].acceptance.len(), 2);
}

#[test]
fn a_budget_defaults_field_by_field() {
    // Naming one bound must not zero the others: a zeroed `wall_seconds` would read as
    // "no time allowed" instead of "the default".
    let json = r#"{"tasks":[{"title":"t","brief":"b",
        "acceptance":["a"],"budget":{"requests":5}}]}"#;
    let accepted = validate_plan(&parse_plan(json).unwrap(), &context()).unwrap();
    assert_eq!(
        accepted.tasks[0].budget,
        Budget {
            requests: 5,
            tool_calls: 40,
            wall_seconds: 900,
        }
    );
}

#[test]
fn a_user_defined_role_is_allowed_because_a_role_grants_nothing() {
    // §2: role names do not grant capabilities, so an unusual label is a label, not a
    // fault — only its shape is checked.
    let mut proposed = task("Look at the tests");
    proposed.role = Some("test-triage".to_string());
    let accepted = validate_plan(&plan(vec![proposed]), &context()).unwrap();
    assert_eq!(accepted.tasks[0].role, "test-triage");
}

#[test]
fn dependencies_decide_execution_order_without_renaming_the_tasks() {
    let mut second = task("Report the design");
    second.depends_on = vec![1];
    // Proposed dependant-first on purpose: t1 waits on t2, so t2 runs first. The
    // coordinator reorders; the ids stay the proposal's.
    let accepted = validate_plan(&plan(vec![second, task("Read the code")]), &context()).unwrap();
    let ids: Vec<&str> = accepted.tasks.iter().map(|task| task.id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["t2", "t1"],
        "t1 must run before t2 even though it was proposed second"
    );
    assert_eq!(accepted.tasks[0].index, 1);
    assert_eq!(accepted.tasks[1].depends_on, vec!["t2".to_string()]);
}

#[test]
fn a_repeated_dependency_is_a_set_not_a_multiplicity() {
    let mut dependent = task("Summarise");
    dependent.depends_on = vec![0, 0];
    let accepted =
        validate_plan(&plan(vec![task("Read the code"), dependent]), &context()).unwrap();
    assert_eq!(accepted.tasks[1].depends_on, vec!["t1".to_string()]);
}

// --- malformed -------------------------------------------------------------

#[test]
fn a_payload_that_is_not_a_plan_is_refused_before_validation() {
    let refused = refuse(Submitted::Json("{not json".to_string()), &context());
    assert_eq!(refused.codes(), vec!["malformed-plan"]);
    assert!(
        refused.audit().contains("could not be read"),
        "{}",
        refused.audit()
    );
}

#[test]
fn an_unknown_field_is_refused_rather_than_ignored() {
    // The failure this prevents: an orchestrator that invents `"writes": true` gets a
    // plan accepted with the field dropped, so what runs is not what it proposed.
    let json = r#"{"tasks":[{"title":"t","brief":"b","acceptance":["a"],"writes":true}]}"#;
    let refused = refuse(Submitted::Json(json.to_string()), &context());
    assert_eq!(refused.codes(), vec!["malformed-plan"]);
    assert!(refused.audit().contains("writes"), "{}", refused.audit());
}

#[test]
fn an_empty_plan_says_so() {
    let refused = refuse(plan(Vec::new()).into(), &context());
    assert_eq!(refused.codes(), vec!["empty-plan"]);
}

// --- shape and identity ----------------------------------------------------

#[test]
fn a_title_must_be_present_bounded_and_unique() {
    let mut too_long = task("x");
    too_long.title = "x".repeat(121);
    let refused = refuse(plan(vec![too_long]).into(), &context());
    assert_eq!(refused.codes(), vec!["bad-title"]);
    assert!(
        refused.audit().contains("121-character title"),
        "{}",
        refused.audit()
    );

    let mut empty = task("x");
    empty.title = "   ".to_string();
    let refused = refuse(plan(vec![empty]).into(), &context());
    assert!(refused.has("bad-title"));

    // Two tasks reading `Fix the parser` are unaddressable in a digest.
    let refused = refuse(
        plan(vec![task("Fix the parser"), task("fix the PARSER")]).into(),
        &context(),
    );
    assert_eq!(refused.codes(), vec!["duplicate-title"]);
    assert!(
        refused.audit().contains("t2 repeats the title of t1"),
        "{}",
        refused.audit()
    );
}

#[test]
fn a_task_without_acceptance_cannot_be_verified() {
    let mut proposed = task("Do something");
    proposed.acceptance.clear();
    let refused = refuse(plan(vec![proposed]).into(), &context());
    assert_eq!(refused.codes(), vec!["missing-acceptance"]);
}

#[test]
fn a_role_must_be_a_label() {
    let mut proposed = task("t");
    proposed.role = Some("explorer; rm -rf /".to_string());
    let refused = refuse(plan(vec![proposed]).into(), &context());
    assert_eq!(refused.codes(), vec!["bad-role"]);
}

// --- unknown and unauthorized ----------------------------------------------

#[test]
fn an_agent_that_is_not_installed_is_refused_with_the_list_of_ones_that_are() {
    let mut proposed = task("t");
    proposed.agent = Some("nonexistent".to_string());
    let refused = refuse(plan(vec![proposed]).into(), &context());
    assert_eq!(refused.codes(), vec!["unknown-agent"]);
    assert!(
        refused.audit().contains("explorer"),
        "the known agents: {}",
        refused.audit()
    );
}

#[test]
fn an_agent_name_that_escapes_the_directory_is_refused_as_a_bad_name() {
    let mut proposed = task("t");
    proposed.agent = Some("../../etc/passwd".to_string());
    let refused = refuse(plan(vec![proposed]).into(), &context());
    assert_eq!(refused.codes(), vec!["bad-agent"]);
}

#[test]
fn a_provider_with_no_credential_is_refused() {
    let mut proposed = task("t");
    proposed.provider = Some("typo-provider".to_string());
    proposed.model = Some("some-model".to_string());
    let refused = refuse(plan(vec![proposed]).into(), &context());
    assert_eq!(refused.codes(), vec!["unknown-provider"]);
    assert!(refused.audit().contains("nvidia"), "{}", refused.audit());
}

#[test]
fn a_model_without_a_provider_is_refused() {
    // A model id alone does not identify an endpoint or a wire dialect.
    let mut proposed = task("t");
    proposed.model = Some("nvidia/some-model".to_string());
    let refused = refuse(plan(vec![proposed]).into(), &context());
    assert_eq!(refused.codes(), vec!["model-without-provider"]);
}

#[test]
fn a_model_outside_the_recorded_roster_is_refused() {
    use std::collections::BTreeMap;
    let mut recorded = BTreeMap::new();
    recorded.insert(
        "nvidia".to_string(),
        vec!["nemotron".to_string(), "llama-3.1".to_string()],
    );
    let mut with_roster = context();
    with_roster.candidates = with_roster.candidates.with_models(recorded);

    let mut good = task("t");
    good.provider = Some("nvidia".to_string());
    good.model = Some("nemotron".to_string());
    assert!(validate_plan(&plan(vec![good]), &with_roster).is_ok());

    let mut outside = task("t");
    outside.provider = Some("nvidia".to_string());
    outside.model = Some("gpt-4o".to_string());
    let refused = refuse(plan(vec![outside]).into(), &with_roster);
    assert_eq!(refused.codes(), vec!["unknown-model"]);
    assert!(refused.audit().contains("nemotron"), "{}", refused.audit());

    // A provider with no recorded list accepts any non-empty model: "we did not ask"
    // must not read as "it has none".
    let mut unknown_list = task("t");
    unknown_list.provider = Some("openrouter".to_string());
    unknown_list.model = Some("anything-at-all".to_string());
    assert!(validate_plan(&plan(vec![unknown_list]), &with_roster).is_ok());
}

#[test]
fn a_write_capability_needs_a_scope_and_a_run_that_allows_writing() {
    // With writes disabled the capability itself is refused: nothing in this run
    // promised it a workspace.
    let mut proposed = task("t");
    proposed.capability_profile = Capability::RepoWrite;
    let refused = refuse(plan(vec![proposed.clone()]).into(), &context());
    assert_eq!(refused.codes(), vec!["write-not-enabled"]);

    // With writes enabled, an empty scope list is still a refusal: "no scopes" is a
    // plan that never said what it would touch, not permission to touch anything.
    let mut enabled = context();
    enabled.allow_writes = true;
    let refused = refuse(plan(vec![proposed.clone()]).into(), &enabled);
    assert_eq!(refused.codes(), vec!["write-without-scope"]);

    // A scoped write is accepted, and the compiled scope is what the runtime mounts.
    let mut scoped = proposed;
    scoped.write_scopes = vec!["src/components/**".to_string()];
    let accepted = validate_plan(&plan(vec![scoped]), &enabled).unwrap();
    assert_eq!(
        accepted.tasks[0].write_scopes,
        vec!["src/components/**".to_string()]
    );
    assert!(!accepted.tasks[0].exclusive);

    // A worktree is still refused: Slice F has not built creation or cleanup yet.
    let mut with_worktree = task("w");
    with_worktree.workspace_mode = WorkspaceMode::IsolatedWorktree;
    with_worktree.workspace = Some("worktrees/w1".to_string());
    let refused = refuse(plan(vec![with_worktree]).into(), &enabled);
    assert!(refused.has("workspace-not-enabled"), "{}", refused.audit());
}

#[test]
fn a_scope_that_leaves_the_project_is_refused_not_normalised() {
    let mut enabled = context();
    enabled.allow_writes = true;
    for escape in ["/etc/**", "../outside/**", "src/../../outside/**"] {
        let mut proposed = task("t");
        proposed.capability_profile = Capability::RepoWrite;
        proposed.write_scopes = vec![escape.to_string()];
        let refused = refuse(plan(vec![proposed]).into(), &enabled);
        assert!(
            refused.has("write-scope-escape"),
            "{escape:?} was not refused: {}",
            refused.audit()
        );
    }
}

#[test]
fn two_writers_of_one_subtree_are_refused_unless_one_waits_for_the_other() {
    let mut enabled = context();
    enabled.allow_writes = true;
    let mut first = task("first");
    first.capability_profile = Capability::RepoWrite;
    first.write_scopes = vec!["src/components/**".to_string()];
    let mut second = task("second");
    second.capability_profile = Capability::RepoWrite;
    second.write_scopes = vec!["src/components/buttons/**".to_string()];

    // Parallel writers of one subtree: refused, with both ids in the audit.
    let refused = refuse(plan(vec![first.clone(), second.clone()]).into(), &enabled);
    assert_eq!(refused.codes(), vec!["conflicting-write-scope"]);
    assert!(refused.audit().contains("t1"), "{}", refused.audit());
    assert!(refused.audit().contains("t2"), "{}", refused.audit());

    // A dependency is the ordering that makes the overlap safe.
    let mut ordered = second;
    ordered.depends_on = vec![0];
    let accepted = validate_plan(&plan(vec![first, ordered]), &enabled).unwrap();
    assert_eq!(accepted.tasks.len(), 2);

    // Disjoint scopes never conflict.
    let mut other = task("other");
    other.capability_profile = Capability::RepoWrite;
    other.write_scopes = vec!["docs/**".to_string()];
    let mut first = task("first");
    first.capability_profile = Capability::RepoWrite;
    first.write_scopes = vec!["src/components/**".to_string()];
    assert!(validate_plan(&plan(vec![first, other]), &enabled).is_ok());
}

// --- workspace escaping ----------------------------------------------------

#[test]
fn a_workspace_cannot_leave_the_project_root() {
    let escapes = [
        ("/etc", "absolute-workspace"),
        ("../outside", "workspace-escape"),
        ("a/../../outside", "workspace-escape"),
        ("", "bad-workspace"),
    ];
    let mut enabled = context();
    enabled.allow_writes = true;
    for (path, code) in escapes {
        let mut proposed = task("t");
        proposed.workspace_mode = WorkspaceMode::IsolatedWorktree;
        proposed.workspace = Some(path.to_string());
        let refused = refuse(plan(vec![proposed]).into(), &enabled);
        assert!(
            refused.has(code),
            "{path:?} should be {code}: {}",
            refused.audit()
        );
    }
}

#[test]
fn a_workspace_without_an_isolated_mode_is_refused_rather_than_ignored() {
    // "Do not silently interpret": a path on a shared read-only task means the plan and
    // the coordinator disagree about where the worker runs.
    let mut proposed = task("t");
    proposed.workspace = Some("worktrees/w1".to_string());
    let refused = refuse(plan(vec![proposed]).into(), &context());
    assert_eq!(refused.codes(), vec!["unexpected-workspace"]);
}

// --- budgets ---------------------------------------------------------------

#[test]
fn a_task_budget_is_bounded_and_cannot_be_zero() {
    let mut zero = task("t");
    zero.budget.requests = 0;
    let refused = refuse(plan(vec![zero]).into(), &context());
    assert_eq!(refused.codes(), vec!["zero-budget"]);

    let mut greedy = task("t");
    greedy.budget.requests = 25; // max_requests_per_task is 24
    let refused = refuse(plan(vec![greedy]).into(), &context());
    assert_eq!(refused.codes(), vec!["task-over-budget"]);

    let mut slow = task("t");
    slow.budget.wall_seconds = 901;
    let refused = refuse(plan(vec![slow]).into(), &context());
    assert!(refused.has("task-over-budget"));
}

#[test]
fn a_plan_is_measured_against_the_run_budget_not_only_against_each_task() {
    // Eight tasks under the per-task cap (24 × 8 = 192) still exceed the run's 96.
    let greedy: Vec<_> = (0..8)
        .map(|index| {
            let mut proposed = task(&format!("Step {index}"));
            proposed.budget.requests = 24;
            proposed
        })
        .collect();
    let refused = refuse(plan(greedy).into(), &context());
    assert!(refused.has("run-over-budget"), "{}", refused.audit());
    assert!(
        refused.audit().contains("192 model request(s)"),
        "{}",
        refused.audit()
    );
    // Requests and wall seconds are separate totals, so both report; collapsing them
    // into one line would hide one. Tool calls are exactly *at* the 320 cap here, so
    // they are not over it — the boundary is inclusive, as a cap should be.
    assert_eq!(refused.codes(), vec!["run-over-budget"; 2]);
}

#[test]
fn too_many_tasks_are_refused() {
    let tasks = (0..9)
        .map(|index| {
            let mut proposed = task(&format!("Step {index}"));
            // Small enough that no run total is also exceeded: this test is about the
            // task count, and a second true fault would hide which rule fired.
            proposed.budget = Budget {
                requests: 5,
                tool_calls: 30,
                wall_seconds: 300,
            };
            proposed
        })
        .collect::<Vec<_>>();
    let refused = refuse(plan(tasks).into(), &context());
    assert_eq!(refused.codes(), vec!["too-many-tasks"]);
}

// --- the dependency graph --------------------------------------------------

#[test]
fn a_dependency_must_exist_and_must_not_be_the_task_itself() {
    let mut unknown = task("t1");
    unknown.depends_on = vec![7];
    let refused = refuse(plan(vec![unknown]).into(), &context());
    assert_eq!(refused.codes(), vec!["unknown-dependency"]);

    let mut cycle_me = task("t1");
    cycle_me.depends_on = vec![0];
    let refused = refuse(plan(vec![cycle_me]).into(), &context());
    assert_eq!(refused.codes(), vec!["self-dependency"]);
}

#[test]
fn a_cycle_is_refused_and_named_rather_than_silently_dropped() {
    let mut a = task("A");
    a.depends_on = vec![2];
    let mut b = task("B");
    b.depends_on = vec![0];
    let mut c = task("C");
    c.depends_on = vec![1];
    let refused = refuse(plan(vec![a, b, c]).into(), &context());
    assert_eq!(refused.codes(), vec!["cyclic-plan"]);
    // The path, not just "there is a cycle": a model can fix a named loop.
    assert!(
        refused.audit().contains("t1 -> t3 -> t2 -> t1"),
        "{}",
        refused.audit()
    );
}

// --- the audit ------------------------------------------------------------

#[test]
fn every_fault_is_reported_in_one_pass_and_the_audit_names_each_one() {
    // One turn to fix everything: refusing at the first fault would spend a request per
    // typo, and the orchestrator can only act on what it is told.
    let mut unknown_agent = task("First");
    unknown_agent.agent = Some("nope".to_string());
    unknown_agent.budget.wall_seconds = 300;
    let mut bad_budget = task("Second");
    bad_budget.budget.requests = 0;
    // Six tasks of 900s would also breach the run's 3600s, and that extra fault would
    // be real but incidental to what this test is checking.
    bad_budget.budget.wall_seconds = 300;
    let mut bad_dependency = task("Third");
    bad_dependency.depends_on = vec![9];
    bad_dependency.budget.wall_seconds = 300;
    let mut self_dependency = task("Fourth");
    self_dependency.depends_on = vec![3];
    self_dependency.budget.wall_seconds = 300;
    let mut cycle_a = task("Fifth");
    cycle_a.depends_on = vec![5];
    cycle_a.budget.wall_seconds = 300;
    let mut cycle_b = task("Sixth");
    cycle_b.depends_on = vec![4];
    cycle_b.budget.wall_seconds = 300;

    let refused = refuse(
        plan(vec![
            unknown_agent,
            bad_budget,
            bad_dependency,
            self_dependency,
            cycle_a,
            cycle_b,
        ])
        .into(),
        &context(),
    );
    assert_eq!(
        refused.codes(),
        vec![
            "unknown-agent",
            "zero-budget",
            "unknown-dependency",
            "self-dependency",
            "cyclic-plan"
        ],
        "{}",
        refused.audit()
    );
    let audit = refused.audit();
    assert!(
        audit.starts_with("refused plan: unknown-agent (t1 "),
        "{audit}"
    );
    assert!(audit.contains("; zero-budget (t2 "), "{audit}");
}

#[test]
fn the_audit_is_a_display_and_an_error_so_a_caller_can_propagate_it() {
    let refused = refuse(plan(Vec::new()).into(), &context());
    assert_eq!(refused.to_string(), refused.audit());
    let boxed: Box<dyn std::error::Error> = Box::new(refused);
    assert!(boxed.to_string().contains("empty-plan"));
}

#[test]
fn limits_are_rendered_from_their_values_not_from_the_prompt_prose() {
    // The prompt is shared by every run, so a number in its prose would be a second
    // source of truth for a value the coordinator owns.
    let custom = Limits {
        max_tasks: 3,
        max_requests_total: 7,
        ..Limits::default()
    };
    let described = custom.describe();
    assert!(described.contains("at most 3 task(s)"), "{described}");
    assert!(described.contains("7 for the run"), "{described}");
    assert!(!described.contains("96"), "{described}");
}

#[test]
fn an_accepted_plan_carries_no_field_the_coordinator_did_not_assign() {
    // A guard against the validator quietly copying proposal text through as policy.
    let accepted: AcceptedPlan = validate_plan(&plan(vec![task("t")]), &context()).unwrap();
    let only = &accepted.tasks[0];
    assert_eq!(only.id, "t1");
    assert!(only.depends_on.is_empty());
    assert!(only.workspace.is_none());
}
