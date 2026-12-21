//! Finding `@...` tokens in a prompt, both in a finished message and around the
//! cursor while the user is still typing.

/// Sentence punctuation commonly typed right after a mention.
const TRAILING_PUNCTUATION: &[char] = &['.', ',', ';', ':', '!', '?', ')', ']', '}'];

/// One mention found in a finished message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mention {
    /// Raw token as typed, e.g. `@src/main.rs` or `@"notes file.md"`.
    pub raw: String,
    /// Path or agent name without the `@`, quotes, or trailing punctuation.
    pub target: String,
}

/// The `@` token the cursor is currently inside, used to drive the palette.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionQuery {
    /// Character index of the `@`, so the caller can replace the token in place.
    pub start: usize,
    /// The text typed after the `@` and before the cursor (quotes stripped).
    pub target: String,
    /// Whether the token was opened with a quote, so completion can keep it.
    pub quoted: bool,
}

/// Finds `@...` tokens in a finished message.
///
/// A mention may start the line or follow whitespace or an opening bracket, so
/// `dev@example.com` and `a@b` are never treated as mentions.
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

/// Finds the `@` token the cursor sits inside, if any.
///
/// `cursor` is a character index. The token is the run of non-whitespace
/// characters ending at the cursor whose first character is an eligible `@`, so
/// typing `see @src/ma` reports `src/ma` and `see dev@example.com` reports
/// nothing.
pub fn mention_at(text: &str, cursor: usize) -> Option<MentionQuery> {
    let chars: Vec<char> = text.chars().collect();
    let cursor = cursor.min(chars.len());

    // Walk back over the token being typed. Whitespace ends it, so a mention
    // gives way to ordinary prose as soon as the user types a space.
    let mut start = cursor;
    while start > 0 && !chars[start - 1].is_whitespace() {
        start -= 1;
    }
    let token: String = chars[start..cursor].iter().collect();

    if let Some(offset) = token.find('@') {
        let at = start + offset;
        return eligible_query(&chars, at, cursor);
    }

    // A quoted path may contain spaces, so the token walk stops at the space
    // instead of reaching the `@`. Look for the opening `@"` behind the cursor;
    // a closing quote without an `@` before it asks for no suggestion.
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

/// Builds the query for the `@` at `at`, or `None` when that `@` cannot open a
/// mention in this position.
fn eligible_query(chars: &[char], at: usize, cursor: usize) -> Option<MentionQuery> {
    // The `@` must open a mention: at the start of the message or after
    // whitespace/brackets, matching `parse_mentions`. A quote directly after the
    // `@` is the quoted-path form.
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

/// Whether `previous` allows a mention to start right after it.
pub(crate) fn can_start_mention(previous: Option<char>) -> bool {
    match previous {
        None => true,
        Some(ch) => ch.is_whitespace() || matches!(ch, '(' | '[' | '{' | '<'),
    }
}

/// Strips trailing sentence punctuation from a resolved target.
pub(crate) fn trim_punctuation(target: &str) -> &str {
    target.trim_end_matches(TRAILING_PUNCTUATION)
}
