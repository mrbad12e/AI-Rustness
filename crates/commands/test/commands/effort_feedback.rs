use super::*;

#[test]
fn effort_confirmation_distinguishes_levels_and_mapping() {
    assert_eq!(
        effort_confirmation(
            "high",
            true,
            Some("effort control unavailable; thinking is on/off only")
        ),
        "Thinking effort set to high. effort control unavailable; thinking is on/off only."
    );
    assert_eq!(
        effort_confirmation("xhigh", true, Some("sent as high: accepts low/high/max")),
        "Thinking effort set to xhigh. sent as high: accepts low/high/max."
    );
    assert_eq!(
        effort_confirmation("high", false, None),
        "Thinking effort set to high. Thinking is OFF."
    );
    assert_eq!(
        effort_confirmation("default", true, None),
        "Thinking effort reset to provider default."
    );
}
