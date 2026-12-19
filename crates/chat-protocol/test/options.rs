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
