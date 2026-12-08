use super::*;

#[test]
fn help_text_lists_every_command() {
    let help = help_text();
    for spec in COMMANDS {
        assert!(help.contains(spec.name), "{} missing from {}", spec.name, help);
    }
    assert!(help.contains("/init"));
    assert!(help.contains("/stream [on|off]"));
    assert!(help.starts_with("Commands:\n  "));
    assert_eq!(help.lines().count(), COMMANDS.len() + 1);
    assert!(help.lines().any(|line| {
        line.contains("/agents [<name>|add|remove|show|edit]")
            && line.contains("manage and switch assistant agents")
    }));
}


#[test]
fn new_commands_appear_in_help_and_the_palette() {
    // `COMMANDS` feeds both `/help` and the TUI palette, so a spec that is missing
    // means a command nobody can discover.
    for name in ["/memory", "/dream", "/mouse", "/loop", "/thinking"] {
        assert!(
            COMMANDS.iter().any(|spec| spec.name == name),
            "{name} is missing from COMMANDS"
        );
        assert!(help_text().contains(name), "{name} is missing from /help");
    }
}


