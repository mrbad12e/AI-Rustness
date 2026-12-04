use super::*;

pub(super) fn read_file(path: &str) -> Result<String, String> {
	fs::read_to_string(path).map_err(|e| format!("read_file({}): {}", path, e))
}

pub(super) fn read_lines(path: &str, start: usize, end: Option<usize>) -> Result<String, String> {
	let content = fs::read_to_string(path).map_err(|e| format!("read_lines({}): {}", path, e))?;
	let all: Vec<&str> = content.lines().collect();
	if all.is_empty() {
		return Ok(format!("{}: (empty)", path));
	}

	let total = all.len();
	let start = start.max(1).min(total);
	let end = end.unwrap_or(total).clamp(start, total);

	let mut out = String::new();
	for (offset, line) in all[start - 1..end].iter().enumerate() {
		out.push_str(&format!("{}: {}\n", start + offset, line));
	}
	Ok(out)
}

pub(super) fn str_replace(
	path: &str,
	old_str: &str,
	new_str: &str,
	replace_all: bool,
) -> Result<String, String> {
	let content = fs::read_to_string(path).map_err(|e| format!("str_replace read({}): {}", path, e))?;
	if old_str.is_empty() {
		return Err(format!(
			"str_replace({}): old_str is empty; pass the exact text to replace",
			path
		));
	}

	let matches: Vec<usize> = content
		.match_indices(old_str)
		.map(|(index, _)| index)
		.collect();
	if matches.is_empty() || (!replace_all && matches.len() != 1) {
		return Err(format!(
			"str_replace({}): {}",
			path,
			match_diagnosis(&content, old_str, &matches)
		));
	}

	for &start in &matches {
		let end = start + old_str.len();
		if let Some(tear) = torn_token(&content, old_str, start, end) {
			return Err(format!(
				"str_replace({}): old_str {} on line {}, so replacing it would change only part of it:\n{}: {}\nInclude the complete line (or token) in old_str.",
				path,
				tear.side,
				tear.line,
				tear.line,
				clip_line(tear.text)
			));
		}
	}

	let replaced = if replace_all {
		let mut out = String::with_capacity(content.len() + new_str.len() * matches.len());
		let mut last = 0;
		for &start in &matches {
			out.push_str(&content[last..start]);
			out.push_str(new_str);
			last = start + old_str.len();
		}
		out.push_str(&content[last..]);
		out
	} else {
		let start = matches[0];
		let end = start + old_str.len();
		let mut out = String::with_capacity(content.len() + new_str.len());
		out.push_str(&content[..start]);
		out.push_str(new_str);
		out.push_str(&content[end..]);
		out
	};
	fs::write(path, &replaced).map_err(|e| format!("str_replace write({}): {}", path, e))?;

	Ok(edited_lines(
		path,
		&replaced,
		line_of(&content, matches[0]),
		matches.len(),
	))
}

/// Explains a `str_replace` miss so the model fixes `old_str` instead of
/// guessing a shorter snippet, which is how a torn-token edit starts.
pub(super) fn match_diagnosis(content: &str, old_str: &str, matches: &[usize]) -> String {
	if matches.is_empty() {
		// CRLF first: a snippet with the wrong line endings also looks like a
		// whitespace mismatch once each line is trimmed.
		let hint = crlf_hint(content, old_str)
			.or_else(|| whitespace_hint(content, old_str))
			.or_else(|| near_miss_hint(content, old_str))
			.unwrap_or_else(|| {
				"old_str is not found; re-read the file (it may have changed) and copy the exact text"
					.to_string()
			});
		return format!("old_str does not occur in the file. {}", hint);
	}

	let lines = occurrence_lines(content, matches);
	let mut listed: Vec<String> = lines
		.iter()
		.take(6)
		.map(|line| line.to_string())
		.collect();
	if lines.len() > listed.len() {
		listed.push("…".to_string());
	}
	format!(
		"old_str occurs {} times (lines {}); include more surrounding context so exactly one remains, or set replace_all to true",
		matches.len(),
		listed.join(", ")
	)
}

/// A match that starts or ends inside a word or number would only rewrite
/// part of it, e.g. `let answer = 4` inside `let answer = 42;`.
pub(super) struct Tear<'a> {
	side: &'static str,
	line: usize,
	text: &'a str,
}

pub(super) fn torn_token<'a>(content: &'a str, old_str: &str, start: usize, end: usize) -> Option<Tear<'a>> {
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
	Some(Tear {
		side,
		line,
		text: line_text(content, line),
	})
}

pub(super) fn is_word_char(ch: char) -> bool {
	ch.is_alphanumeric() || ch == '_'
}

pub(super) fn line_of(text: &str, index: usize) -> usize {
	text[..index].matches('\n').count() + 1
}

pub(super) fn line_text(text: &str, line: usize) -> &str {
	text.lines().nth(line - 1).unwrap_or("")
}

/// Line number of each match, scanning the file once.
pub(super) fn occurrence_lines(content: &str, matches: &[usize]) -> Vec<usize> {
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

/// Finds a line that equals `old_str` once surrounding whitespace is ignored,
/// the usual reason a copied snippet misses.
pub(super) fn whitespace_hint(content: &str, old_str: &str) -> Option<String> {
	let wanted: Vec<&str> = old_str.lines().map(str::trim).collect();
	if wanted.is_empty() || wanted.iter().all(|line| line.is_empty()) {
		return None;
	}

	let lines: Vec<&str> = content.lines().collect();
	let last = lines.len().checked_sub(wanted.len())?;
	for start in 0..=last {
		if (0..wanted.len()).all(|offset| lines[start + offset].trim() == wanted[offset]) {
			let number = start + 1;
			return Some(format!(
				"line {} matches apart from surrounding whitespace:\n{}: {}\nCopy that line exactly as read_lines prints it.",
				number,
				number,
				clip_line(lines[start])
			));
		}
	}
	None
}

/// Reports how much of `old_str` matches before it diverges. A model that
/// accidentally joins two separate parts of a file (for example a struct and
/// the `impl` that follows another item) otherwise only learns "not found" and
/// may fall back to rewriting the file with a shell script.
pub(super) fn near_miss_hint(content: &str, old_str: &str) -> Option<String> {
	let wanted: Vec<&str> = old_str.lines().collect();
	if wanted.len() < 3 || wanted[0].is_empty() {
		return None;
	}

	let lines: Vec<&str> = content.lines().collect();
	let mut best = (0usize, 0usize);
	for start in 0..lines.len() {
		if lines[start] != wanted[0] {
			continue;
		}
		let mut matched = 1;
		while matched < wanted.len()
			&& start + matched < lines.len()
			&& lines[start + matched] == wanted[matched]
		{
			matched += 1;
		}
		if matched > best.0 {
			best = (matched, start);
			if matched == wanted.len() {
				break;
			}
		}
	}

	if best.0 < 3 || best.0 == wanted.len() {
		return None;
	}
	let old_line = best.0 + 1;
	let file_line = best.1 + best.0 + 1;
	let actual = lines.get(best.1 + best.0).map_or_else(
		|| "end of file".to_string(),
		|line| format!("`{}` at line {}", clip_line(line), file_line),
	);
	Some(format!(
		"The first {} lines match from line {}, but old_str line {} is `{}` while the file has {}; the snippet may skip text between the parts you copied",
		best.0,
		best.1 + 1,
		old_line,
		clip_line(wanted[best.0]),
		actual
	))
}

/// Snippets pasted with the wrong line endings cannot match a CRLF file.
pub(super) fn crlf_hint(content: &str, old_str: &str) -> Option<String> {
	if !content.contains("\r\n") || old_str.contains('\r') {
		return None;
	}
	let converted = old_str.replace('\n', "\r\n");
	if content.matches(&converted).count() == 1 {
		return Some(
			"the file uses CRLF line endings; old_str uses LF. Read it again and keep its line endings."
				.to_string(),
		);
	}
	None
}

/// Reports where the edit landed plus the edited lines, so editing the wrong
/// occurrence shows up in the result instead of passing silently.
pub(super) fn edited_lines(path: &str, content: &str, line: usize, count: usize) -> String {
	let mut out = format!(
		"Replaced {} occurrence(s) in {} at line {}",
		count, path, line
	);
	for (offset, text) in content.lines().skip(line - 1).take(3).enumerate() {
		out.push_str(&format!("\n{}: {}", line + offset, clip_line(text)));
	}
	out
}

pub(super) fn clip_line(line: &str) -> String {
	const MAX: usize = 200;
	if line.chars().count() <= MAX {
		return line.to_string();
	}
	line.chars().take(MAX).chain(['…']).collect()
}

pub(super) fn write_file(path: &str, content: &str) -> Result<String, String> {
	fs::write(path, content).map_err(|e| format!("write_file({}): {}", path, e))?;
	Ok(format!("Wrote {} bytes to {}", content.len(), path))
}

