use super::*;

#[test]
fn canonical_effort_levels_parse_and_round_trip() {
    for level in ThinkingEffort::ALL {
        assert_eq!(ThinkingEffort::parse(level.as_str()), Some(level));
        assert_eq!(level.to_string(), level.as_str());
        assert_eq!(
            level.rank(),
            ThinkingEffort::ALL
                .iter()
                .position(|candidate| *candidate == level)
                .unwrap()
        );
        let json = serde_json::to_string(&level).unwrap();
        assert_eq!(
            serde_json::from_str::<ThinkingEffort>(&json).unwrap(),
            level
        );
    }
    assert_eq!(
        ThinkingEffort::parse("  XHIGH "),
        Some(ThinkingEffort::Xhigh)
    );
    assert_eq!(ThinkingEffort::parse("ultra"), None);
}

#[test]
fn effort_mutations_keep_the_level_and_switch_independent() {
    let mut options = SessionOptions::default();
    options.set_effort("high").unwrap();
    assert!(options.thinking);
    assert_eq!(options.effective_effort(), Some(ThinkingEffort::High));

    options.thinking = false;
    assert!(!options.thinking);
    assert_eq!(options.effort, Some(ThinkingEffort::High));
    assert_eq!(options.effective_effort(), None);
    options.thinking = true;
    assert_eq!(options.effective_effort(), Some(ThinkingEffort::High));

    options.set_effort("max").unwrap();
    assert!(options.thinking);
    assert_eq!(options.effective_effort(), Some(ThinkingEffort::Max));

    options.set_effort("default").unwrap();
    assert!(options.thinking);
    assert_eq!(options.effort, None);

    options.set_effort("off").unwrap();
    assert!(!options.thinking);
    assert_eq!(options.effort, None);
}

#[test]
fn explicit_none_level_maps_to_off_without_dropping_thinking_switch() {
    let mut options = SessionOptions::default();
    options.set_effort("none").unwrap();
    assert!(options.thinking);
    assert_eq!(options.effective_effort(), Some(ThinkingEffort::None));
}

/// The table every dialect builds on: a level is never rounded onto one the
/// wire does not accept, a tie goes down, and a level that would be changed
/// says so instead of being silently rewritten.
#[test]
fn effort_support_rounds_onto_its_own_set() {
    use ThinkingEffort::{High, Low, Max, Medium, Xhigh};
    // DeepSeek's documented vocabulary, as the adapter declares it.
    let deepseek = EffortSupport::of(&[Low, High, Max]);
    assert_eq!(deepseek.round(Low), Some(Low));
    assert_eq!(deepseek.round(Max), Some(Max));
    assert_eq!(deepseek.round(Xhigh), Some(High));
    // A tie between low and high goes down: the cheaper mistake.
    assert_eq!(deepseek.round(Medium), Some(Low));
    assert_eq!(
        deepseek.note(Medium).as_deref(),
        Some("sent as low: accepts low/high/max")
    );
    assert_eq!(deepseek.note(High), None);
    // Every canonical level lands on an accepted one.
    for level in ThinkingEffort::ALL {
        let sent = deepseek.round(level).unwrap();
        assert!(deepseek.levels().contains(&sent), "{level} -> {sent}");
    }
    // A switch-only endpoint has nothing to round onto, and says so explicitly.
    assert_eq!(EffortSupport::SWITCH_ONLY.round(High), None);
    assert_eq!(
        EffortSupport::SWITCH_ONLY.note(High).as_deref(),
        Some("effort control unavailable; thinking is on/off only")
    );
    assert_eq!(EffortSupport::NONE.round(High), None);
    assert_eq!(
        EffortSupport::NONE.note(High).as_deref(),
        Some("reasoning effort is unsupported by this model")
    );
    // The full table changes nothing, so a native endpoint gets no note.
    for level in ThinkingEffort::ALL {
        assert_eq!(EffortSupport::EVERY.round(level), Some(level));
        assert_eq!(EffortSupport::EVERY.note(level), None);
    }
}
