use super::*;

#[test]
fn session_grant_precedes_the_ask_it_overrides() {
    // The grant is inserted at the front because rules are first-match-wins;
    // appending it would leave the earlier ask in control.
    let tool = Action::tool("write_file");
    let mut rules = default_session_rules("/repo");
    assert_eq!(
        Policy::new()
            .with_rules(rules.clone())
            .allows(&tool)
            .unwrap(),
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

#[test]
fn a_network_grant_covers_only_the_network() {
    let network = AccessGrant::network();
    assert_eq!(network.mode_label(), "network");
    assert_eq!(network.target_label(), "the network");
    assert!(network.covers(&AccessGrant::network()));

    // It is not a path, so it can neither cover nor be covered by a directory.
    assert!(!network.covers(&AccessGrant::read("/var/tmp/work")));
    assert!(!AccessGrant::write("/var/tmp/work").covers(&network));

    // Older stored grants have no `network` key; they must still load as
    // directory grants.
    let legacy: AccessGrant =
        serde_json::from_str(r#"{"path":"/var/tmp/work","write":true}"#).unwrap();
    assert_eq!(legacy, AccessGrant::write("/var/tmp/work"));
    assert!(!legacy.network);

    let json = serde_json::to_string(&AccessGrant::network()).unwrap();
    assert_eq!(
        serde_json::from_str::<AccessGrant>(&json).unwrap(),
        AccessGrant::network()
    );
}
