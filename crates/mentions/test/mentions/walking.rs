use super::*;

#[test]
fn walk_lists_files_and_directories_and_skips_noise() {
    let dir = scratch_dir("walk");
    fs::create_dir_all(dir.join("src/nested")).unwrap();
    fs::create_dir_all(dir.join("target")).unwrap();
    fs::write(dir.join("src/main.rs"), "fn main() {}").unwrap();
    fs::write(dir.join("src/nested/mod.rs"), "").unwrap();
    fs::write(dir.join("README.md"), "# readme").unwrap();
    fs::write(dir.join("target/ignored.rs"), "").unwrap();

    let entries = walk(&dir, 100);
    let targets: Vec<&str> = entries.iter().map(|entry| entry.target.as_str()).collect();

    assert!(targets.contains(&"src/"), "{targets:?}");
    assert!(targets.contains(&"src/main.rs"), "{targets:?}");
    assert!(targets.contains(&"src/nested/mod.rs"), "{targets:?}");
    assert!(targets.contains(&"README.md"), "{targets:?}");
    // Build output is noise and must not be suggested.
    assert!(
        !targets.iter().any(|target| target.starts_with("target/")),
        "{targets:?}"
    );
    cleanup(&dir);
}

#[test]
fn walk_respects_the_entry_limit() {
    let dir = scratch_dir("walk-limit");
    for index in 0..20 {
        fs::write(dir.join(format!("f{index}.txt")), "").unwrap();
    }

    assert_eq!(walk(&dir, 5).len(), 5);
    cleanup(&dir);
}

#[test]
fn collect_entries_puts_agents_first() {
    let dir = scratch_dir("collect");
    fs::write(dir.join("a.rs"), "").unwrap();
    let agents = [reviewer()];

    let entries = collect_entries(&dir, &agents, &[], &[], 100);

    assert_eq!(entries[0].kind, MentionKind::Agent);
    assert_eq!(entries[0].target, "reviewer");
    assert!(entries.iter().any(|entry| entry.target == "a.rs"));
    cleanup(&dir);
}

#[test]
fn collect_entries_puts_skills_after_agents_and_before_paths() {
    let dir = scratch_dir("collect-skills");
    fs::write(dir.join("a.rs"), "").unwrap();
    let agents = [reviewer()];
    let skills = [SkillInfo::new(
        "swarm",
        "fan out",
        "# Swarm",
        "/skills/swarm/SKILL.md",
    )];

    let entries = collect_entries(&dir, &agents, &skills, &[], 100);

    assert_eq!(entries[0].kind, MentionKind::Agent);
    assert_eq!(entries[1].kind, MentionKind::Skill);
    // The `skill:` prefix is part of the target so the palette row can be
    // selected without rewriting what the user types.
    assert_eq!(entries[1].target, "skill:swarm");
    assert_eq!(entries[1].detail, "fan out");
    assert_eq!(entries[2].kind, MentionKind::File);
    cleanup(&dir);
}
