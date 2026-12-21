use super::*;

#[test]
fn cost_verbs_are_named_and_an_unknown_one_is_a_usage_message() {
    // Bare `/cost` is the session, because that is the number wanted while
    // working; `total` is the database, which is what a quota makes urgent.
    assert_eq!(
        Command::parse("/cost"),
        Some(Command::Cost(CostAction::Session))
    );
    for verb in ["session", "here"] {
        assert_eq!(
            Command::parse(&format!("/cost {verb}")),
            Some(Command::Cost(CostAction::Session)),
            "{verb}"
        );
    }
    for verb in ["total", "all", "database", "db"] {
        assert_eq!(
            Command::parse(&format!("/cost {verb}")),
            Some(Command::Cost(CostAction::Total)),
            "{verb}"
        );
    }
    for verb in ["price", "prices", "rates"] {
        assert_eq!(
            Command::parse(&format!("/cost {verb}")),
            Some(Command::Cost(CostAction::Prices)),
            "{verb}"
        );
    }
    // A typo is a usage message naming the real verbs, not a silently narrower
    // report — `/cost totl` must not look like the database total.
    match Command::parse("/cost totl") {
        Some(Command::Cost(CostAction::Unknown(message))) => {
            assert!(message.contains("totl"), "{message}");
            assert!(message.contains("/cost total"), "{message}");
            assert!(message.contains("/cost prices"), "{message}");
        }
        other => panic!("expected a usage message, got {other:?}"),
    }
    // Surrounding whitespace is not a verb of its own.
    assert_eq!(
        Command::parse("/cost   total  "),
        Some(Command::Cost(CostAction::Total))
    );
}

#[test]
fn cost_appears_in_help_and_offers_its_subcommands() {
    assert!(
        COMMANDS.iter().any(|spec| spec.name == "/cost"),
        "/cost is missing from COMMANDS"
    );
    assert!(help_text().contains("/cost"), "/cost is missing from /help");
    let verbs: Vec<&str> = subcommands("/cost").iter().map(|spec| spec.name).collect();
    assert_eq!(verbs, vec!["total", "prices"]);
    // A command with no verb set still returns nothing, so the palette keeps its
    // name-only behaviour.
    assert!(subcommands("/help").is_empty());
}
