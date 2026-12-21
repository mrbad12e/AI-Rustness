use super::*;

#[test]
fn installed_skills_are_readable_but_credentials_are_not() {
    // A skill is an instruction a session is expected to follow, and it lives in
    // `~/.agents/skills/<name>/SKILL.md` — outside the launch directory, so
    // without this rule every read fell through to `deny_read("/**")` and a model
    // could see `/skill list` work while being unable to read the file it named.
    let policy = Policy::new().with_rules(default_session_rules("/repo"));

    // Build the rule the way the profile does, so the test follows the real home
    // directory instead of pinning one machine's path.
    let home = home_dir();
    assert!(
        !home.trim().is_empty(),
        "a test machine needs a home directory"
    );
    let skill = format!("{home}/.agents/skills/find-skills/SKILL.md");
    assert_eq!(
        policy.allows(&Action::read_file(&skill)).unwrap(),
        Verdict::Allowed,
        "a skill must be readable: {skill}"
    );
    // Listing the skills directory is how a child discovers what is installed, so
    // the directory itself is granted too — the same shape `scoped_path_rules`
    // uses for the launch directory. What must stay denied is the `~/.agents`
    // parent above it.
    assert_eq!(
        policy
            .allows(&Action::read_file(&format!("{home}/.agents/skills")))
            .unwrap(),
        Verdict::Allowed,
        "a child must be able to list the installed skills"
    );
    assert_eq!(
        policy
            .allows(&Action::read_file(&format!("{home}/.agents/skills/")))
            .unwrap(),
        Verdict::Allowed
    );
    assert_eq!(
        policy
            .allows(&Action::read_file(&format!("{home}/.agents")))
            .unwrap(),
        Verdict::Denied,
        "the grant stops below ~/.agents"
    );

    // The point of stopping at `skills/`: the same directory holds the provider
    // API keys, and a readable `config.json` would turn a prompt-injected
    // sentence into a working credential.
    for target in [
        format!("{home}/.agents/config.json"),
        format!("{home}/.agents/memory/note.md"),
        format!("{home}/.agents/agents/explorer.json"),
        format!("{home}/.agents/harness.db"),
    ] {
        assert_eq!(
            policy.allows(&Action::read_file(&target)).unwrap(),
            Verdict::Denied,
            "{target} must stay unreadable"
        );
    }

    // A skill is an input, never something a model writes.
    assert_eq!(
        policy.allows(&Action::write_file(&skill)).unwrap(),
        Verdict::Denied,
        "the skills grant is read-only"
    );
}

#[test]
fn a_skills_grant_with_no_home_directory_adds_no_rules() {
    // `home_dir()` returning "" must not decay into the *relative* pattern
    // `.agents/skills/**`, which any project could satisfy by creating that
    // directory. The same reasoning as `scoped_path_rules("")`.
    assert!(skill_read_rules("").is_empty());
    assert!(skill_read_rules("   ").is_empty());
    assert!(skill_read_rules("/").is_empty());

    // A real home yields the directory and its subtree, both absolute reads, and
    // nothing relative.
    let rules = skill_read_rules("/home/x");
    assert_eq!(rules.len(), 2);
    for rule in &rules {
        assert_eq!(rule.kind, ActionKind::ReadFile);
        assert_eq!(rule.decision, Decision::Allow);
        assert!(rule.pattern.starts_with('/'), "{}", rule.pattern);
    }
    assert_eq!(rules[0].pattern, "/home/x/.agents/skills");
    assert_eq!(rules[1].pattern, "/home/x/.agents/skills/**");

    // A trailing slash is trimmed rather than producing `//`, which no path
    // would ever match textually.
    assert_eq!(
        skill_read_rules("/home/x/")[1].pattern,
        "/home/x/.agents/skills/**"
    );
}
