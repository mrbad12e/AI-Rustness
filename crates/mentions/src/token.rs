//! Parse completed `@` mentions and find the mention under the cursor.

const TRAILING_PUNCTUATION: &[char] = &['.', ',', ';', ':', '!', '?', ')', ']', '}'];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mention {
    /// As typed, e.g. `@src/main.rs` or `@"notes file.md"`.
    pub raw: String,
    /// Without the `@`, quotes, or trailing punctuation.
    pub target: String,
}

/// The token the cursor is inside, used to drive the palette.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionQuery {
    /// Character index of the `@`, so the caller can replace the token in place.
    pub start: usize,
    /// Text typed after the `@`, quotes stripped.
    pub target: String,
    /// Opened with a quote, so completion can keep it.
    pub quoted: bool,
}

/// Finds `@...` tokens in a finished message. A mention must start the line or
/// follow whitespace or a bracket, so `dev@example.com` is never one.
pub fn parse_mentions(text: &str) -> Vec<Mention> {
    let mut mentions = Vec::new();
    let mut offset = 0;

    while let Some(found) = text[offset..].find('@') {
        let at = offset + found;
        let previous = text[..at].chars().next_back();
        offset = at + 1;
        if !can_start_mention(previous) {
            continue;
        }

        let rest = &text[offset..];
        if let Some(quoted) = rest.strip_prefix('"') {
            if let Some(end) = quoted.find('"') {
                let target = quoted[..end].trim();
                if !target.is_empty() {
                    mentions.push(Mention {
                        raw: format!("@\"{}\"", target),
                        target: target.to_string(),
                    });
                }
                offset += 1 + end + 1;
                continue;
            }
        }

        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let target = rest[..end].trim_end_matches(TRAILING_PUNCTUATION);
        if !target.is_empty() {
            mentions.push(Mention {
                raw: format!("@{}", &rest[..end]),
                target: target.to_string(),
            });
        }
        offset += end;
    }

    mentions
}

/// Find the eligible `@` token ending at the character-index cursor.
pub fn mention_at(text: &str, cursor: usize) -> Option<MentionQuery> {
    let chars: Vec<char> = text.chars().collect();
    let cursor = cursor.min(chars.len());

    // Whitespace ends the token, so a mention gives way to prose at a space.
    let mut start = cursor;
    while start > 0 && !chars[start - 1].is_whitespace() {
        start -= 1;
    }
    let token: String = chars[start..cursor].iter().collect();

    if let Some(offset) = token.find('@') {
        let at = start + offset;
        return eligible_query(&chars, at, cursor);
    }

    // Quoted paths can contain spaces; search back for their opening `@"`.
    let mut at = cursor;
    while at > 0 {
        at -= 1;
        if chars[at] == '\n' {
            return None;
        }
        if chars[at] == '"' {
            return if at > 0 && chars[at - 1] == '@' {
                eligible_query(&chars, at - 1, cursor)
            } else {
                None
            };
        }
    }
    None
}

/// Builds the query for the `@` at `at`, or `None` if it cannot open one here.
fn eligible_query(chars: &[char], at: usize, cursor: usize) -> Option<MentionQuery> {
    // Match `parse_mentions`: `@` must follow whitespace, a bracket, or start.
    let previous = at.checked_sub(1).map(|index| chars[index]);
    if !can_start_mention(previous) {
        return None;
    }

    let typed: String = chars[at + 1..cursor].iter().collect();
    let (target, quoted) = match typed.strip_prefix('"') {
        Some(rest) => (rest.to_string(), true),
        None => (typed, false),
    };
    Some(MentionQuery {
        start: at,
        target,
        quoted,
    })
}

/// Whether a mention may start right after `previous`.
pub(crate) fn can_start_mention(previous: Option<char>) -> bool {
    match previous {
        None => true,
        Some(ch) => ch.is_whitespace() || matches!(ch, '(' | '[' | '{' | '<'),
    }
}

pub(crate) fn trim_punctuation(target: &str) -> &str {
    target.trim_end_matches(TRAILING_PUNCTUATION)
}
