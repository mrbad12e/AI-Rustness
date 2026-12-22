use super::*;

/// Refuses to read a file larger than [`MAX_READ_FILE_BYTES`]. The entire file
/// is loaded into memory before the output is clipped, so a multi-hundred-MB
/// file would spike RSS and risk an OOM kill — often of the user's editor. The
/// model is told to use `bash` (`head`/`tail`) or `grep` instead. Do not suggest
/// `sed`: the default profile denies it precisely because a built-in replaces it.
fn check_file_size(path: &str, tool: &str) -> Result<(), String> {
    let meta = fs::metadata(path).map_err(|e| format!("{}({}): {}", tool, path, e))?;
    if meta.len() > MAX_READ_FILE_BYTES {
        return Err(format!(
            "{}({}): file is too large ({} bytes; max {} bytes). \
			 Use bash with head or tail to read a portion, or grep to search for specific content.",
            tool,
            path,
            meta.len(),
            MAX_READ_FILE_BYTES
        ));
    }
    Ok(())
}

pub(super) fn read_file(path: &str, start: usize, end: Option<usize>) -> Result<String, String> {
    check_file_size(path, "read_file")?;
    let content = fs::read_to_string(path).map_err(|e| format!("read_file({}): {}", path, e))?;
    let total = content.split_inclusive('\n').count();
    let total = if total == 0 && !content.is_empty() { 1 } else { total };
    if total == 0 {
        return Ok(format!("{}: (empty)", path));
    }

    let start = start.max(1);
    if start > total {
        return Ok(format!(
            "{}: start {} is past the end of the file ({} lines)",
            path, start, total
        ));
    }
    let end = end.unwrap_or(total).clamp(start, total);
    Ok(Rendered::plain(path, &content, start, end, total).into_string())
}

pub(super) fn read_file_lines(
    path: &str,
    start: usize,
    end: Option<usize>,
) -> Result<String, String> {
    check_file_size(path, "read_lines")?;
    let content = fs::read_to_string(path).map_err(|e| format!("read_lines({}): {}", path, e))?;
    let total = content.lines().count();
    if total == 0 {
        return Ok(format!("{}: (empty)", path));
    }

    let start = start.max(1);
    // Clamping a too-large `start` down to the last line would silently return
    // the wrong part of the file; naming the miss lets the model correct it.
    if start > total {
        return Ok(format!(
            "{}: start {} is past the end of the file ({} lines)",
            path, start, total
        ));
    }
    let end = end.unwrap_or(total).clamp(start, total);
    Ok(Rendered::numbered(&content, start, end, total).into_string())
}

/// A read result: the lines that fit the budget, plus the footer that explains
/// what was left out.
///
/// Both forms keep every returned line *complete*, so the model can copy a
/// snippet into `str_replace` without stripping a partial line first. The whole
/// file comes back whenever it fits, so a 30 kB file is never paged; only a file
/// past [`READ_MAX_CHARS`] is, and then the footer names the total and the
/// `read_lines` start that continues it. A single line larger than the whole
/// envelope is shown clipped with a note pointing at `grep`, since no `start`
/// can make it fit a tool result.
struct Rendered {
    text: String,
    footer: Option<String>,
}

impl Rendered {
    fn into_string(self) -> String {
        match self.footer {
            Some(footer) => format!("{}{footer}", self.text),
            None => self.text,
        }
    }

    /// `read_file`'s plain-text form, unnumbered because the body is what the
    /// model copies into `str_replace`.
    fn plain(path: &str, content: &str, start: usize, end: usize, total: usize) -> Self {
        let mut rendered = Self {
            text: String::new(),
            footer: None,
        };
        let mut chars = 0usize;
        let mut last = start - 1;
        let mut clipped = false;
        // `split_inclusive` keeps each line's own terminator, so a CRLF file comes
        // back with CRLF intact. `lines()` would strip the `\r`, and the model
        // would then copy an LF snippet that `str_replace` cannot match.
        for (offset, line) in content
            .split_inclusive('\n')
            .enumerate()
            .skip(start - 1)
            .take(end - start + 1)
        {
            let number = start + offset;
            let line_chars = line.chars().count();
            let room = READ_MAX_CHARS.saturating_sub(chars);
            if line_chars > room {
                // Only the first line of the range can be too large to render at
                // all; show the prefix so a minified file still gives the model
                // something to work with.
                if last < start && room > 2 {
                    rendered.text.extend(line.chars().take(room - 2));
                    rendered.text.push('…');
                    rendered.text.push('\n');
                    last = number;
                    clipped = true;
                }
                break;
            }
            rendered.text.push_str(line);
            chars += line_chars;
            last = number;
        }

        if last < end || clipped {
            let mut footer = format!(
                "\n[read_file: {} has {} lines; showing lines {}-{}",
                path, total, start, last
            );
            if clipped {
                footer.push_str(&format!(" (line {last} is clipped)"));
            }
            if last < end {
                footer.push_str(&format!(
                    "; call read_lines with start={} for the rest",
                    last + 1
                ));
            } else if clipped {
                footer.push_str(
					"; this line alone exceeds the read budget; search for a distinctive substring with grep",
				);
            }
            footer.push(']');
            rendered.footer = Some(footer);
        }
        rendered
    }

    /// `read_lines`'s `N: text` form.
    fn numbered(content: &str, start: usize, end: usize, total: usize) -> Self {
        let mut rendered = Self {
            text: String::new(),
            footer: None,
        };
        let mut chars = 0usize;
        let mut last = start - 1;
        let mut clipped = false;
        for (offset, line) in content
            .lines()
            .skip(start - 1)
            .take(end - start + 1)
            .enumerate()
        {
            let number = start + offset;
            let prefix = format!("{}: ", number);
            let prefix_chars = prefix.chars().count();
            let cost = prefix_chars + line.chars().count() + 1;
            if chars + cost > READ_MAX_CHARS {
                // A first line bigger than the whole budget still gets a prefix, so
                // the model learns why the range is otherwise empty.
                let room = READ_MAX_CHARS.saturating_sub(chars + prefix_chars + 2);
                if offset == 0 && room > 0 {
                    rendered.text.push_str(&prefix);
                    rendered.text.extend(line.chars().take(room));
                    rendered.text.push('…');
                    rendered.text.push('\n');
                    last = number;
                    clipped = true;
                }
                break;
            }
            rendered.text.push_str(&prefix);
            rendered.text.push_str(line);
            rendered.text.push('\n');
            chars += cost;
            last = number;
        }

        if last < end || clipped {
            let mut footer =
                format!("\n[read_lines: showing lines {start}-{last} of {total} lines");
            if clipped {
                footer.push_str(&format!(
					"; line {last} is longer than the read budget; search for a distinctive substring with grep"
				));
            } else {
                footer.push_str(&format!(
                    "; call again with start={} for the rest",
                    last + 1
                ));
            }
            footer.push(']');
            rendered.footer = Some(footer);
        }
        rendered
    }
}

pub(super) fn str_replace(
    path: &str,
    old_str: &str,
    new_str: &str,
    replace_all: bool,
) -> Result<String, String> {
    check_file_size(path, "str_replace")?;
    let content =
        fs::read_to_string(path).map_err(|e| format!("str_replace read({}): {}", path, e))?;
    if old_str.is_empty() {
        return Err(format!(
            "str_replace({}): old_str is empty; pass the exact text to replace",
            path
        ));
    }

    let edit = Edit::plan(&content, old_str, new_str, replace_all)
        .map_err(|diagnosis| format!("str_replace({path}): {diagnosis}"))?;

    fs::write(path, &edit.replaced).map_err(|e| format!("str_replace write({}): {}", path, e))?;
    Ok(edit.report(path, &content))
}

/// One `str_replace`, planned against the file it came from.
///
/// Planning is where every refusal happens — an ambiguous snippet, a snippet
/// that would tear a token — so the write only ever sees an edit that was
/// accepted.
struct Edit {
    replaced: String,
    /// Byte offset of the first match in the original text.
    first: usize,
    count: usize,
}

impl Edit {
    fn plan(
        content: &str,
        old_str: &str,
        new_str: &str,
        replace_all: bool,
    ) -> Result<Self, String> {
        let matches: Vec<usize> = content
            .match_indices(old_str)
            .map(|(index, _)| index)
            .collect();
        if matches.is_empty() || (!replace_all && matches.len() != 1) {
            return Err(Edit::diagnose(content, old_str, &matches));
        }

        for &start in &matches {
            let end = start + old_str.len();
            if let Some(tear) = Tear::at(content, old_str, start, end) {
                return Err(format!(
                    "old_str {} on line {}, so replacing it would change only part of it:\n{}: {}\nInclude the complete line (or token) in old_str.",
                    tear.side,
                    tear.line,
                    tear.line,
                    tear.text.clipped()
                ));
            }
        }

        let mut replaced = String::with_capacity(content.len() + new_str.len() * matches.len());
        let mut last = 0;
        for &start in &matches {
            replaced.push_str(&content[last..start]);
            replaced.push_str(new_str);
            last = start + old_str.len();
        }
        replaced.push_str(&content[last..]);

        Ok(Self {
            replaced,
            first: matches[0],
            count: matches.len(),
        })
    }

    /// Explains a miss so the model fixes `old_str` instead of guessing a shorter
    /// snippet, which is how a torn-token edit starts.
    fn diagnose(content: &str, old_str: &str, matches: &[usize]) -> String {
        if matches.is_empty() {
            // CRLF first: a snippet with the wrong line endings also looks like a
            // whitespace mismatch once each line is trimmed.
            let hint = Crlf(content, old_str)
				.explain()
				.or_else(|| Whitespace::new(content, old_str).explain())
				.or_else(|| NearMiss::new(content, old_str).explain())
				.unwrap_or_else(|| {
					"old_str is not found; re-read the file (it may have changed) and copy the exact text"
						.to_string()
				});
            return format!("old_str does not occur in the file. {hint}");
        }

        let lines = occurrence_lines(content, matches);
        let mut listed: Vec<String> = lines.iter().take(6).map(|line| line.to_string()).collect();
        if lines.len() > listed.len() {
            listed.push("…".to_string());
        }
        format!(
            "old_str occurs {} times (lines {}); include more surrounding context so exactly one remains, or set replace_all to true",
            matches.len(),
            listed.join(", ")
        )
    }

    /// Reports where the edit landed plus the edited lines, so editing the wrong
    /// occurrence shows up in the result instead of passing silently.
    fn report(self, path: &str, content: &str) -> String {
        let line = line_of(content, self.first);
        let mut out = format!(
            "Replaced {} occurrence(s) in {} at line {}",
            self.count, path, line
        );
        for (offset, text) in self.replaced.lines().skip(line - 1).take(3).enumerate() {
            out.push_str(&format!("\n{}: {}", line + offset, text.clipped()));
        }
        out
    }
}

/// A match that starts or ends inside a word or number would only rewrite part
/// of it, e.g. `let answer = 4` inside `let answer = 42;`.
struct Tear<'a> {
    side: &'static str,
    line: usize,
    text: &'a str,
}

impl<'a> Tear<'a> {
    fn at(content: &'a str, old_str: &str, start: usize, end: usize) -> Option<Self> {
        let before = content[..start].chars().next_back();
        let after = content[end..].chars().next();
        let first = old_str.chars().next()?;
        let last = old_str.chars().next_back()?;

        let side = if before.is_some_and(is_word_char) && is_word_char(first) {
            "starts inside a word or number"
        } else if after.is_some_and(is_word_char) && is_word_char(last) {
            "ends inside a word or number"
        } else {
            return None;
        };

        let line = line_of(content, start);
        Some(Self {
            side,
            line,
            text: line_text(content, line),
        })
    }
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn line_of(text: &str, index: usize) -> usize {
    text[..index].matches('\n').count() + 1
}

fn line_text(text: &str, line: usize) -> &str {
    text.lines().nth(line - 1).unwrap_or("")
}

/// Line number of each match, scanning the file once.
fn occurrence_lines(content: &str, matches: &[usize]) -> Vec<usize> {
    let mut lines = Vec::with_capacity(matches.len());
    let mut line = 1;
    let mut scan = 0;
    for &index in matches {
        line += content[scan..index].matches('\n').count();
        scan = index;
        lines.push(line);
    }
    lines
}

/// Snippets pasted with the wrong line endings cannot match a CRLF file.
struct Crlf<'a>(&'a str, &'a str);

impl Crlf<'_> {
    /// `None` unless the file is CRLF, the snippet is LF, and converting it
    /// produces exactly one match.
    fn explain(&self) -> Option<String> {
        let (content, old_str) = (self.0, self.1);
        if !content.contains("\r\n") || old_str.contains('\r') {
            return None;
        }
        let converted = old_str.replace('\n', "\r\n");
        (content.matches(&converted).count() == 1).then(|| {
			"the file uses CRLF line endings; old_str uses LF. Read it again and keep its line endings."
				.to_string()
		})
    }
}

/// A snippet whose lines match once surrounding whitespace is ignored — the
/// usual reason a copied snippet misses.
struct Whitespace<'a> {
    content: &'a str,
    wanted: Vec<&'a str>,
}

impl<'a> Whitespace<'a> {
    fn new(content: &'a str, old_str: &'a str) -> Self {
        Self {
            content,
            wanted: old_str.lines().map(str::trim).collect(),
        }
    }

    fn explain(&self) -> Option<String> {
        if self.wanted.is_empty() || self.wanted.iter().all(|line| line.is_empty()) {
            return None;
        }
        let lines: Vec<&str> = self.content.lines().collect();
        let last = lines.len().checked_sub(self.wanted.len())?;
        for start in 0..=last {
            if (0..self.wanted.len())
                .all(|offset| lines[start + offset].trim() == self.wanted[offset])
            {
                let number = start + 1;
                return Some(format!(
                    "line {number} matches apart from surrounding whitespace:\n{number}: {}\nCopy that line exactly as read_lines prints it.",
                    lines[start].clipped()
                ));
            }
        }
        None
    }
}

/// Reports how much of `old_str` matches before it diverges. A model that
/// accidentally joins two separate parts of a file (a struct and the `impl` that
/// follows another item) otherwise only learns "not found" and may fall back to
/// rewriting the file with a shell script.
struct NearMiss<'a> {
    content: &'a str,
    wanted: Vec<&'a str>,
}

impl<'a> NearMiss<'a> {
    fn new(content: &'a str, old_str: &'a str) -> Self {
        Self {
            content,
            wanted: old_str.lines().collect(),
        }
    }

    fn explain(&self) -> Option<String> {
        if self.wanted.len() < 3 || self.wanted[0].is_empty() {
            return None;
        }
        let lines: Vec<&str> = self.content.lines().collect();
        let mut best = (0usize, 0usize);
        for start in 0..lines.len() {
            if lines[start] != self.wanted[0] {
                continue;
            }
            let mut matched = 1;
            while matched < self.wanted.len()
                && start + matched < lines.len()
                && lines[start + matched] == self.wanted[matched]
            {
                matched += 1;
            }
            if matched > best.0 {
                best = (matched, start);
                if matched == self.wanted.len() {
                    break;
                }
            }
        }

        if best.0 < 3 || best.0 == self.wanted.len() {
            return None;
        }
        let old_line = best.0 + 1;
        let file_line = best.1 + best.0 + 1;
        let actual = lines.get(best.1 + best.0).map_or_else(
            || "end of file".to_string(),
            |line| format!("`{}` at line {}", line.clipped(), file_line),
        );
        Some(format!(
            "The first {} lines match from line {}, but old_str line {} is `{}` while the file has {}; the snippet may skip text between the parts you copied",
            best.0,
            best.1 + 1,
            old_line,
            self.wanted[best.0].clipped(),
            actual
        ))
    }
}

pub(super) fn write_file(path: &str, content: &str, create_new: bool) -> Result<String, String> {
    use std::io::Write;
    let result = if create_new {
        fs::File::create_new(path).and_then(|mut file| file.write_all(content.as_bytes()))
    } else {
        fs::write(path, content)
    };
    result.map_err(|e| format!("write_file({}): {}", path, e))?;
    Ok(format!("Wrote {} bytes to {}", content.len(), path))
}

/// Clips one line for a message the model reads, keeping the reason for a miss
/// readable instead of a wall of generated code.
trait ClipLine {
    fn clipped(&self) -> String;
}

impl ClipLine for str {
    fn clipped(&self) -> String {
        const MAX: usize = 200;
        if self.chars().count() <= MAX {
            return self.to_string();
        }
        self.chars().take(MAX).chain(['…']).collect()
    }
}
