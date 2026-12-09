use super::*;

/// Whether a command hint describes a required argument.
pub(super) fn requires_argument(arguments: &str) -> bool {
    arguments
        .split_whitespace()
        .any(|part| part.starts_with('<'))
}

/// Scores a case-insensitive subsequence match, or `None` when it does not fit.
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

/// The agent allowlist offered during agent creation. An empty list means
/// allow-all, not deny-by-default.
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
