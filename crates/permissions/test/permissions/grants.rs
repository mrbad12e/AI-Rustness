use super::*;

#[test]
fn session_grant_precedes_the_ask_it_overrides() {
    // The grant is inserted at the front because rules are first-match-wins;
    // appending it would leave the earlier ask in control.
    let tool = Action::tool("write_file");
    let mut rules = default_session_rules("/repo");
    assert_eq!(
        Policy::new().with_rules(rules.clone()).allows(&tool).unwrap(),
        Verdict::Ask
    );
    rules.insert(0, Rule::allow_action(&tool));
    assert_eq!(
        Policy::new().with_rules(rules).allows(&tool).unwrap(),
        Verdict::Allowed
    );

    let mut rules = default_session_rules("/repo");
    assert_eq!(
        Policy::new()
            .with_rules(rules.clone())
            .allows_bash("rm -rf target")
            .unwrap()
            .verdict,
        Verdict::Ask
    );
    rules.insert(0, Rule::allow_action(&Action::run_command("rm")));
    assert_eq!(
        Policy::new()
            .with_rules(rules)
            .allows_bash("rm -rf target")
            .unwrap()
            .verdict,
        Verdict::Allowed
    );
}


#[test]
fn access_grants_cover_nested_paths_and_keep_their_mode() {
	let parent = AccessGrant::write("/var/tmp/work");
	assert!(parent.covers(&AccessGrant::read("/var/tmp/work")));
	assert!(parent.covers(&AccessGrant::write("/var/tmp/work/sub")));
	assert!(parent.covers(&AccessGrant::read("/var/tmp/work/sub/deep")));

	// A read grant cannot satisfy a write request, and a sibling is not covered.
	let read = AccessGrant::read("/var/tmp/work");
	assert!(!read.covers(&AccessGrant::write("/var/tmp/work/sub")));
	assert!(!parent.covers(&AccessGrant::write("/var/tmp/workshop")));
	assert!(!parent.covers(&AccessGrant::write("/var/tmp")));

	// Grants serialize into the session row and read back unchanged.
	let grants = vec![read, AccessGrant::write("/var/tmp/out")];
	let json = serde_json::to_string(&grants).unwrap();
	assert_eq!(
		serde_json::from_str::<Vec<AccessGrant>>(&json).unwrap(),
		grants
	);
}

