use super::*;

/// Whether a command hint describes a required argument (as opposed to the
/// optional `[on|off]` or `[<name>|add]` forms).
///
/// A hint can put optional arguments before the required one — `/loop
/// [<iterations>] <task>` — so every word is inspected, not only the first.
pub(super) fn requires_argument(arguments: &str) -> bool {
    arguments
        .split_whitespace()
        .any(|part| part.starts_with('<'))
}

/// Scores a case-insensitive subsequence match, or `None` when the needle does
/// not fit. Exact and prefix matches dominate; consecutive characters and an
/// early first match improve the rest.
pub(super) fn fuzzy_score(haystack: &str, needle: &str) -> Option<i32> {
    if needle.is_empty() {
        return Some(0);
    }
    let hay: Vec<char> = haystack.to_ascii_lowercase().chars().collect();
    let needle: Vec<char> = needle.to_ascii_lowercase().chars().collect();
    let mut positions = Vec::with_capacity(needle.len());
    let mut from = 0;
    for ch in &needle {
        let pos = from + hay.get(from..)?.iter().position(|c| c == ch)?;
        positions.push(pos);
        from = pos + 1;
    }

    let mut score = 0;
    let mut previous = None;
    for (index, pos) in positions.iter().enumerate() {
        score += if *pos == index { 8 } else { 2 };
        if let Some(previous) = previous {
            if *pos == previous + 1 {
                score += 6;
            } else {
                score -= (*pos - previous - 1) as i32;
            }
        }
        previous = Some(*pos);
    }
    if hay.starts_with(&needle) {
        score += 40;
    }
    if hay == needle {
        score += 100;
    }
    score -= positions.first().copied().unwrap_or(0) as i32;
    Some(score)
}

/// Default permission rules offered during agent creation. The user toggles
/// each rule between allow and deny; rules left at their default are saved as
/// presented.
///
/// This is the *agent* allowlist, not [`permissions::default_session_rules`]:
/// an agent is an explicit persona, so it starts with a narrow set. Unlisted
/// commands ask (the final catch-all) rather than being denied outright, so a
/// newly created agent can still run a build after the user approves it.
///
/// An **empty** list means allow-all in this harness — `policy_for_session`
/// returns `Policy::allow_all()` for a session with no stored rules — which is
/// what the form's "allow all" choice stores. It does not mean deny-by-default.
pub(super) fn default_permissions() -> Vec<Rule> {
    vec![
        Rule::allow_read("src/**"),
        Rule::allow_read("*.md"),
        Rule::allow_read("*.toml"),
        Rule::allow_write("src/**"),
        Rule::allow_command("git"),
        Rule::ask_command("*"),
        Rule::allow_read("todo:todos"),
        Rule::allow_write("todo:todos"),
    ]
}
