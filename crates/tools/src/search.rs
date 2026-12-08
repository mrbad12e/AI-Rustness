use super::*;

pub(super) struct EntryRow {
	path: String,
	is_dir: bool,
	size: u64,
}

pub(super) fn list_dir(
	path: &str,
	recursive: bool,
	max_depth: usize,
	include_hidden: bool,
	max_results: usize,
) -> Result<String, String> {
	let root = Path::new(path);
	let meta = fs::metadata(root).map_err(|e| format!("list_dir({}): {}", path, e))?;
	if !meta.is_dir() {
		return Err(format!("list_dir({}): not a directory", path));
	}

	let mut rows = Vec::new();
	walk_dir(
		root,
		root,
		recursive,
		1,
		max_depth,
		include_hidden,
		max_results,
		&mut rows,
	)?;
	rows.sort_by(|a, b| a.path.cmp(&b.path));

	if rows.is_empty() {
		return Ok(format!("{}: (empty)", path));
	}

	let mut out = String::new();
	for row in &rows {
		if row.is_dir {
			out.push_str(&format!("d  {}/\n", row.path));
		} else {
			out.push_str(&format!("f  {} ({} bytes)\n", row.path, row.size));
		}
	}
	if rows.len() >= max_results {
		out.push_str(&format!("... truncated at {} entries\n", max_results));
	}
	Ok(out)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn walk_dir(
	root: &Path,
	dir: &Path,
	recursive: bool,
	depth: usize,
	max_depth: usize,
	include_hidden: bool,
	max_results: usize,
	rows: &mut Vec<EntryRow>,
) -> Result<(), String> {
	let mut entries: Vec<fs::DirEntry> = fs::read_dir(dir)
		.map_err(|e| format!("list_dir({}): {}", dir.display(), e))?
		.filter_map(|entry| entry.ok())
		.collect();
	entries.sort_by_key(|entry| entry.file_name());

	for entry in entries {
		if rows.len() >= max_results {
			return Ok(());
		}
		let name = entry.file_name();
		let name = name.to_string_lossy();
		if !include_hidden && name.starts_with('.') {
			continue;
		}

		let path = entry.path();
		let relative = path
			.strip_prefix(root)
			.unwrap_or(&path)
			.display()
			.to_string();
		let file_type = entry
			.file_type()
			.map_err(|e| format!("list_dir({}): {}", path.display(), e))?;

		if file_type.is_dir() {
			rows.push(EntryRow {
				path: relative,
				is_dir: true,
				size: 0,
			});
			if recursive && depth < max_depth {
				walk_dir(
					root,
					&path,
					recursive,
					depth + 1,
					max_depth,
					include_hidden,
					max_results,
					rows,
				)?;
			}
		} else {
			let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
			rows.push(EntryRow {
				path: relative,
				is_dir: false,
				size,
			});
		}
	}
	Ok(())
}

pub(super) fn find_files(pattern: &str, base: &str, max_results: usize) -> Result<String, String> {
	let combined = if Path::new(pattern).is_absolute() || base.is_empty() || base == "." {
		pattern.to_string()
	} else {
		format!("{}/{}", base.trim_end_matches('/'), pattern)
	};

	let entries = glob::glob(&combined)
		.map_err(|e| format!("find_files({}): invalid pattern: {}", combined, e))?;

	let mut paths = Vec::new();
	for entry in entries {
		if paths.len() >= max_results {
			break;
		}
		match entry {
			Ok(path) => {
				let display = path.display().to_string();
				if path.is_dir() {
					paths.push(format!("d  {}/", display));
				} else {
					paths.push(format!("f  {}", display));
				}
			}
			Err(e) => return Err(format!("find_files({}): {}", combined, e)),
		}
	}

	if paths.is_empty() {
		return Ok(format!("No files matched {}", combined));
	}

	paths.sort();
	let mut out = paths.join("\n");
	out.push('\n');
	if paths.len() >= max_results {
		out.push_str(&format!("... truncated at {} results\n", max_results));
	}
	Ok(out)
}

pub(super) fn grep(
	pattern: &str,
	path: &str,
	glob_filter: Option<&str>,
	ignore_case: bool,
	fixed_strings: bool,
	max_results: usize,
) -> Result<String, String> {
	let mut args = vec![
		"--line-number".to_string(),
		"--no-heading".to_string(),
		"--color".to_string(),
		"never".to_string(),
		"--with-filename".to_string(),
	];
	if ignore_case {
		args.push("--ignore-case".to_string());
	}
	if fixed_strings {
		args.push("--fixed-strings".to_string());
	}
	if let Some(glob_filter) = glob_filter {
		args.push("--glob".to_string());
		args.push(glob_filter.to_string());
	}
	args.push("--".to_string());
	args.push(pattern.to_string());
	args.push(path.to_string());

	match run_output("rg", &args) {
		Ok(output) if output.status.code() == Some(127) => {
			grep_with_grep(pattern, path, glob_filter, ignore_case, fixed_strings, max_results)
		}
		Ok(output) => format_search_output(&output, max_results),
		Err(e) if e.kind() == io::ErrorKind::NotFound => {
			grep_with_grep(pattern, path, glob_filter, ignore_case, fixed_strings, max_results)
		}
		Err(e) => Err(format!("grep: failed to run rg: {}", e)),
	}
}

pub(super) fn grep_with_grep(
	pattern: &str,
	path: &str,
	glob_filter: Option<&str>,
	ignore_case: bool,
	fixed_strings: bool,
	max_results: usize,
) -> Result<String, String> {
	let mut args = vec![
		"-r".to_string(),
		"-n".to_string(),
		"-I".to_string(),
		"--color=never".to_string(),
	];
	if ignore_case {
		args.push("-i".to_string());
	}
	if fixed_strings {
		args.push("-F".to_string());
	}
	if let Some(glob_filter) = glob_filter {
		args.push(format!("--include={}", glob_filter));
	}
	args.push("--".to_string());
	args.push(pattern.to_string());
	args.push(path.to_string());

	match run_output("grep", &args) {
		Ok(output) => format_search_output(&output, max_results),
		Err(e) => Err(format!(
			"grep: neither rg nor grep could be executed: {}",
			e
		)),
	}
}

pub(super) fn run_output(program: &str, args: &[String]) -> io::Result<Output> {
	let mut command = SandboxedCommand::new(program, args)?;
	command.run_output()
}

/// Clips one over-long match line. Path prefix and match text share the line,
/// so this is a flat limit rather than a column-aware one.
pub(super) fn clip_match_line(line: &str) -> String {
	if line.chars().count() <= GREP_LINE_MAX_CHARS {
		return line.to_string();
	}
	let mut text: String = line.chars().take(GREP_LINE_MAX_CHARS).collect();
	text.push('…');
	text
}

pub(super) fn format_search_output(output: &Output, max_results: usize) -> Result<String, String> {
	let stdout = String::from_utf8_lossy(&output.stdout);
	let stderr = String::from_utf8_lossy(&output.stderr);

	match output.status.code() {
		Some(0) => {
			// Count every match before truncating, so the footer can say how
			// much was withheld instead of only that something was.
			let mut lines: Vec<String> = stdout.lines().map(clip_match_line).collect();
			let total = lines.len();
			let truncated = total > max_results;
			if truncated {
				lines.truncate(max_results);
			}
			let mut result = lines.join("\n");
			if !result.is_empty() {
				result.push('\n');
			}
			if truncated {
				result.push_str(&format!(
					"... showing {} of {} matching lines; raise max_results for more\n",
					max_results, total
				));
			}
			Ok(result)
		}
		Some(1) => Ok("No matches found.".to_string()),
		code => Err(format!(
			"grep failed (exit {:?}): {}",
			code,
			stderr.trim()
		)),
	}
}

