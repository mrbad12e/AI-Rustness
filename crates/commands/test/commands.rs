//! Unit tests for `commands`.

use super::*;

#[test]
fn parses_known_commands_and_toggle_values() {
    assert_eq!(
        Command::parse("/thinking"),
        Some(Command::Thinking(ThinkingArg::Toggle))
    );
    for value in ["on", "true", "1"] {
        assert_eq!(
            Command::parse(&format!("/thinking {}", value)),
            Some(Command::Thinking(ThinkingArg::On))
        );
    }
    for value in ["off", "false", "0"] {
        assert_eq!(
            Command::parse(&format!("/thinking {}", value)),
            Some(Command::Thinking(ThinkingArg::Off))
        );
    }
    assert_eq!(
        Command::parse("/thinking maybe"),
        Some(Command::Thinking(ThinkingArg::Invalid("maybe".to_string())))
    );
    assert_eq!(Command::parse("/history"), Some(Command::History));
    assert_eq!(Command::parse("/sessions"), Some(Command::Sessions));
    assert_eq!(Command::parse("/help"), Some(Command::Help));
    assert_eq!(
        Command::parse("/stream"),
        Some(Command::Stream(ThinkingArg::Toggle))
    );
    assert_eq!(
        Command::parse("/stream on"),
        Some(Command::Stream(ThinkingArg::On))
    );
    assert_eq!(
        Command::parse("/stream maybe"),
        Some(Command::Stream(ThinkingArg::Invalid("maybe".to_string())))
    );
    assert_eq!(
        Command::parse("/nope"),
        Some(Command::Unknown("/nope".to_string()))
    );
    assert_eq!(Command::parse("hello"), None);
}

#[test]
fn identifies_commands_and_exit() {
    assert!(is_command("/history"));
    assert!(!is_command("history"));
    for input in ["exit", "EXIT", "/exit", "/ExIt"] {
        assert!(is_exit(input), "{input} should exit");
    }
    assert!(!is_exit("/exit now"));
}
