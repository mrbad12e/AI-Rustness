use super::*;

#[test]
fn to_tool_text_appends_run_notes_digest() {
    let report = SubagentReport {
        diagnostics: String::new(),
        session_id: "s".to_string(),
        agent: "explorer".to_string(),
        model: "m".to_string(),
        provider: "p".to_string(),
        answer: "Found the parser.".to_string(),
        steps: 2,
        cancelled: false,
        stopped: None,
        run_notes: vec![digest("src/parse.rs", "the tokenizer is hand-written")],
        run_note_total: 1,
    };
    let text = report.to_tool_text();
    // The answer is what the leader reads first; the digest follows it so the
    // findings cannot be mistaken for the report.
    assert!(
        text.trim_end().ends_with("the tokenizer is hand-written"),
        "{text}"
    );
    let answer = text.find("Found the parser.").expect("answer");
    let digest_at = text.find("Already established this run:").expect("digest");
    assert!(answer < digest_at, "the digest follows the answer: {text}");
}

#[test]
fn compose_subagent_prompt_includes_established_notes_block() {
    let parent = parent_session(vec![]);
    let target = SubagentTarget {
        provider: "test".to_string(),
        base_url: "http://localhost/v1".to_string(),
        api_key: String::new(),
        model: "model-a".to_string(),
        fallbacks: None,
        dialect: chat_protocol::Dialect::OpenAi,
        agent: "explorer".to_string(),
        system_prompt: "You explore code.".to_string(),
        global_instructions: String::new(),
        skills: String::new(),
        permissions: vec![],
        thinking: None,
        effort: None,
    };
    let request =
        SubagentRequest::parse(&json!({"agent": "explorer", "task": "find the parser"})).unwrap();
    let notes = vec![digest("src/parse.rs", "the tokenizer is hand-written")];

    let block = render_run_notes(&notes, notes.len());
    let with_notes = compose_subagent_prompt(&parent, &target, &["grep"], &request, &block);
    assert!(
        with_notes.contains("Already established this run:"),
        "a child must be told what the run already knows: {with_notes}"
    );
    assert!(with_notes.contains("src/parse.rs"));

    // Nothing recorded: the section is absent rather than empty, so a first
    // child's prompt is not padded with a header for an empty list.
    let without = compose_subagent_prompt(&parent, &target, &["grep"], &request, "");
    assert!(!without.contains("Already established this run:"));
}

// ------------------------------------------------------------------ the prompt

#[test]
fn the_child_prompt_frames_the_run_and_names_its_tools() {
    let parent = parent_session(vec![]);
    let target = SubagentTarget {
        provider: "test".to_string(),
        base_url: "http://localhost/v1".to_string(),
        api_key: String::new(),
        model: "model-a".to_string(),
        fallbacks: None,
        dialect: chat_protocol::Dialect::OpenAi,
        agent: "explorer".to_string(),
        system_prompt: "You explore code.".to_string(),
        global_instructions: String::new(),
        skills: String::new(),
        permissions: vec![],
        thinking: None,
        effort: None,
    };
    let request =
        SubagentRequest::parse(&json!({"agent": "explorer", "task": "find the parser"})).unwrap();
    let prompt = compose_subagent_prompt(&parent, &target, &["read_file", "grep"], &request, "");

    // The persona comes first, as the child's own instructions.
    assert!(prompt.starts_with("You explore code."));
    assert!(prompt.contains("sub-agent for the session parent-session"));
    // The task is restated, and the tool list is spelled out.
    assert!(prompt.contains("find the parser"));
    assert!(prompt.contains("read_file, grep"));
    // Two things the child must be told because nobody is watching it.
    assert!(prompt.contains("Do not ask questions"));
    assert!(prompt.contains("Your last message is your entire report"));
    assert!(prompt.contains("Do not try to delegate further"));
    // The child is told which lane it is in and how to share findings.
    assert!(prompt.contains("Your lane:"), "{prompt}");
    assert!(prompt.contains("Knowledge handoff"), "{prompt}");
    // The fixture offers only read_file and grep. Request-time guidance
    // covers handoff tools when offered, without hardcoding them here.
    assert!(!prompt.contains("note_search"), "{prompt}");
    assert!(!prompt.contains("note_add"), "{prompt}");
    // A child's TODO list is its own; sharing it was the bug that merged an
    // explorer's checklist into the leader's plan.
    assert!(prompt.contains("belongs to this sub-session"), "{prompt}");
    assert!(
        !prompt.contains("list is shared with the leader"),
        "{prompt}"
    );
    // A denial must be presented as final. A child that reads "permission
    // denied" as a transient error re-asks, and each re-ask is a paid request:
    // one delegation spent four requests in three seconds that way and the
    // burst tripped the provider's rate limit, killing the run.
    assert!(prompt.contains("Tool refusals are final"), "{prompt}");
    assert!(prompt.contains("do not call it again"), "{prompt}");
    assert!(prompt.contains("Group independent tool calls"));
    assert!(prompt.contains("follow any required ordering"));
    assert!(prompt.contains("subject to permission checks"));
}

#[test]
fn an_agent_with_empty_instructions_gets_a_standalone_prompt() {
    let parent = parent_session(vec![]);
    let target = SubagentTarget {
        provider: "test".to_string(),
        base_url: "http://localhost/v1".to_string(),
        api_key: String::new(),
        model: "model-a".to_string(),
        fallbacks: None,
        dialect: chat_protocol::Dialect::OpenAi,
        agent: "explorer".to_string(),
        system_prompt: String::new(),
        global_instructions: String::new(),
        skills: String::new(),
        permissions: vec![],
        thinking: None,
        effort: None,
    };
    let request = SubagentRequest::parse(&json!({"agent": "explorer", "task": "t"})).unwrap();
    let prompt = compose_subagent_prompt(&parent, &target, &["read_file"], &request, "");
    // Without an agent there is still an identity, not an empty system prompt.
    assert!(prompt.starts_with("You are a sub-agent"));
}

#[test]
fn the_child_prompt_names_installed_skills_when_the_host_supplies_them() {
    // A skill lives outside the launch directory, so a read grant alone is not
    // enough: the child must be told where the file is. The host (the binary)
    // supplies the line; this crate only places it.
    let parent = parent_session(vec![]);
    let mut target = SubagentTarget {
        provider: "test".to_string(),
        base_url: "http://localhost/v1".to_string(),
        api_key: String::new(),
        model: "model-a".to_string(),
        fallbacks: None,
        dialect: chat_protocol::Dialect::OpenAi,
        agent: "explorer".to_string(),
        system_prompt: "You explore code.".to_string(),
        global_instructions: String::new(),
        skills: String::new(),
        permissions: vec![],
        thinking: None,
        effort: None,
    };
    let request = SubagentRequest::parse(&json!({"agent": "explorer", "task": "t"})).unwrap();

    // Nothing installed / not supplied: absent rather than an empty section.
    let plain = compose_subagent_prompt(&parent, &target, &["read_file"], &request, "");
    assert!(!plain.contains("Installed skills"), "{plain}");

    target.skills =
        "Installed skills live in `/home/x/.agents/skills` as `<name>/SKILL.md`.".to_string();
    let with_skills = compose_subagent_prompt(&parent, &target, &["read_file"], &request, "");
    assert!(
        with_skills.contains("/home/x/.agents/skills"),
        "{with_skills}"
    );
}

// ------------------------------------------------------------------ the host

#[test]
fn a_missing_host_refuses_rather_than_granting_more() {
    // `NoSubagentHost` is what runs when the binary installed nothing. Falling
    // back to an unrestricted child would be worse than failing.
    let host = NoSubagentHost;
    let parent = parent_session(vec![]);
    let request = SubagentRequest::parse(&json!({"agent": "explorer", "task": "t"})).unwrap();
    let error = host.resolve(&request, &parent).unwrap_err();
    assert!(format!("{error:#}").contains("delegation is not available"));
}
