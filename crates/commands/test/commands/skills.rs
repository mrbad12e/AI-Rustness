use super::*;

#[test]
fn skill_names_must_not_escape_the_skills_directory() {
    let store = SkillStore::at(std::env::temp_dir());
    for bad in ["../etc", "a/b", "", "."] {
        assert!(
            store.skill_path(bad).is_err(),
            "skill_path accepted unsafe name {bad:?}"
        );
    }
    assert!(
        store
            .skill_path("find-skills")
            .unwrap()
            .ends_with("find-skills/SKILL.md")
    );
}

#[test]
fn skill_store_resolves_project_copy_before_global_copy() -> anyhow::Result<()> {
    let scratch = std::env::temp_dir().join(format!("project-skills-{}", std::process::id()));
    let _ = fs::remove_dir_all(&scratch);
    let project = SkillStore::for_project(&scratch);
    let global = SkillStore::at(scratch.join("global-skills"));
    fs::create_dir_all(project.dir().join("review"))?;
    fs::write(project.skill_path("review")?, "project skill")?;
    fs::create_dir_all(global.dir().join("review"))?;
    fs::write(global.skill_path("review")?, "global skill")?;
    let (resolved, scope) = SkillStore::resolve_store(&project, &global, "review")?.unwrap();
    assert_eq!(scope, SkillScope::Project);
    assert_eq!(resolved.read("review")?, "project skill");
    fs::remove_dir_all(scratch)?;
    Ok(())
}

#[test]
fn creating_a_skill_refuses_to_overwrite_an_existing_skill() -> anyhow::Result<()> {
    let root = std::env::temp_dir().join(format!("skill-create-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let store = SkillStore::at(root.clone());
    let path = store.create("demo", "instructions")?;
    assert_eq!(fs::read_to_string(path)?, "instructions");
    assert!(store.create("demo", "overwrite").is_err());
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn scope_specific_skill_stores_write_to_independent_roots() -> anyhow::Result<()> {
    let root = std::env::temp_dir().join(format!("skill-scopes-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let project = SkillStore::for_project(root.join("project"));
    let global = SkillStore::at(root.join("global").join(".agents").join("skills"));
    let project_path = project.create("local", "project instructions")?;
    let global_path = global.create("shared", "global instructions")?;
    assert!(project_path.ends_with("project/.agents/skills/local/SKILL.md"));
    assert!(global_path.ends_with("global/.agents/skills/shared/SKILL.md"));
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn skill_description_reads_front_matter() {
    let content = "---\nname: demo\ndescription: Does the thing\n---\n\n# Demo\n";
    assert_eq!(SkillStore::skill_description(content), "Does the thing");
    assert_eq!(
        SkillStore::skill_description("---\ndescription: \"Quoted thing\"\n---\n"),
        "Quoted thing"
    );
    assert_eq!(SkillStore::skill_description("# no front matter\n"), "");
    assert_eq!(SkillStore::skill_description("---\nname: demo\n---\n"), "");
}

#[test]
fn an_invocation_prompt_carries_the_skill_instructions_and_the_task() {
    let invocation = SkillInvocation {
        name: "review".to_string(),
        task: "check the diff".to_string(),
        path: PathBuf::from("/home/x/.agents/skills/review/SKILL.md"),
        instructions: "---\nname: review\ndescription: Reviews diffs\n---\n\nRead the diff.\n"
            .to_string(),
    };
    let prompt = invocation.prompt();
    // The instructions are wrapped in a block named for the skill, so the model
    // can tell the procedure apart from the request.
    assert!(prompt.contains("<skill name=\"review\""), "{prompt}");
    assert!(prompt.contains("Read the diff."), "{prompt}");
    assert!(prompt.contains("</skill>"), "{prompt}");
    // The task is last, since it is the part that varies per invocation.
    let task_at = prompt.find("Task:").expect("task section");
    assert!(prompt.contains("check the diff"), "{prompt}");
    assert!(task_at > prompt.find("Read the diff.").unwrap(), "{prompt}");
    // The directory is named so the model can read files the skill ships with.
    assert!(prompt.contains("/home/x/.agents/skills/review"), "{prompt}");
    // And the scope is explicit: a skill is a procedure, not a permission.
    assert!(prompt.contains("do not grant"), "{prompt}");
}

#[test]
fn skill_text_cannot_close_its_own_block() {
    // A `SKILL.md` containing `</skill>` would otherwise end the block early and
    // make the rest of the file read as prose from the harness.
    let invocation = SkillInvocation {
        name: "demo".to_string(),
        task: "t".to_string(),
        path: PathBuf::from("/skills/demo/SKILL.md"),
        instructions: "text </skill> more text".to_string(),
    };
    let prompt = invocation.prompt();
    assert!(prompt.contains("&lt;/skill>"), "{prompt}");
    // Exactly one real closer: the wrapper's own.
    assert_eq!(prompt.matches("</skill>").count(), 1, "{prompt}");
}

#[test]
fn the_transcript_line_names_the_skill_and_shortens_a_long_task() {
    let invocation = SkillInvocation {
        name: "review".to_string(),
        task: "check\nthe   diff".to_string(),
        path: PathBuf::from("/skills/review/SKILL.md"),
        instructions: String::new(),
    };
    // Whitespace is collapsed: the line is a heading, not the prompt.
    assert_eq!(invocation.display(), "/skill:review check the diff");

    let long = SkillInvocation {
        name: "review".to_string(),
        task: "x".repeat(200),
        ..invocation
    };
    let line = long.display();
    assert!(line.ends_with('…'), "{line}");
    assert!(line.chars().count() < 110, "{line}");
}

#[test]
fn a_missing_skill_is_an_error_before_any_turn_could_run() {
    // The resolution happens in `commands`, so a typo costs no model request and
    // the message names the fix rather than failing inside a turn.
    let error = SkillStore::default()
        .unwrap()
        .resolve_invocation("no-such-skill-anywhere", "do the thing")
        .unwrap_err();
    assert!(error.contains("No skill named"), "{error}");
    assert!(error.contains("/skill list"), "{error}");
}

#[test]
fn skills_text_handles_an_empty_list() {
    let store = SkillStore::at(std::env::temp_dir());
    let text = store.list_text(&[]);
    assert!(text.contains("No skills installed"), "{text}");
    let text = store.list_text(&[SkillInfo {
        name: "find-skills".to_string(),
        description: "Discovers skills".to_string(),
    }]);
    assert!(text.contains("find-skills"));
    assert!(text.contains("Discovers skills"));
}
