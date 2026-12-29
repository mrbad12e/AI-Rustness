use super::*;

use std::path::PathBuf;

/// One directory entry, as `list_dir` reports it.
struct EntryRow {
    path: String,
    is_dir: bool,
    size: u64,
}

impl EntryRow {
    fn line(&self) -> String {
        if self.is_dir {
            format!("d  {}/\n", self.path)
        } else {
            format!("f  {} ({} bytes)\n", self.path, self.size)
        }
    }
}

/// What `list_dir` walked: the rows it found, capped by the caller's limit.
struct Listing {
    root: PathBuf,
    recursive: bool,
    max_depth: usize,
    include_hidden: bool,
    max_results: usize,
    rows: Vec<EntryRow>,
    truncated: bool,
}

impl Listing {
    fn collect(&mut self) -> Result<(), String> {
        self.walk(&self.root.clone(), 1)?;
        Ok(())
    }

    fn walk(&mut self, dir: &Path, depth: usize) -> Result<(), String> {
        let mut entries: Vec<fs::DirEntry> = fs::read_dir(dir)
            .map_err(|e| format!("list_dir({}): {}", dir.display(), e))?
            .collect::<Result<_, _>>()
            .map_err(|e| format!("list_dir({}): {}", dir.display(), e))?;
        entries.sort_by_key(|entry| entry.file_name());

        for entry in &entries {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !self.include_hidden && name.starts_with('.') {
                continue;
            }
            if self.rows.len() >= self.max_results {
                self.truncated = true;
                return Ok(());
            }

            let path = entry.path();
            let relative = path
                .strip_prefix(&self.root)
                .unwrap_or(&path)
                .display()
                .to_string();
            let file_type = entry
                .file_type()
                .map_err(|e| format!("list_dir({}): {}", path.display(), e))?;

            if file_type.is_dir() {
                self.rows.push(EntryRow {
                    path: relative,
                    is_dir: true,
                    size: 0,
                });
                if self.recursive && depth < self.max_depth {
                    self.walk(&path, depth + 1)?;
                }
            } else {
                let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                self.rows.push(EntryRow {
                    path: relative,
                    is_dir: false,
                    size,
                });
            }
        }
        Ok(())
    }

    fn render(&self) -> String {
        if self.rows.is_empty() {
            return "(empty)".to_string();
        }
        let mut out: String = self.rows.iter().map(EntryRow::line).collect();
        if self.truncated {
            out.push_str(&format!(
                "... more entries exist; showing the first {}\n",
                self.max_results
            ));
        }
        out
    }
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

    let mut listing = Listing {
        root: root.to_path_buf(),
        recursive,
        max_depth,
        include_hidden,
        max_results,
        rows: Vec::new(),
        truncated: false,
    };
    listing.collect()?;
    Ok(listing.render())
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

/// One `grep` invocation, `rg` preferred and `grep` as the fallback.
///
/// Both are built from the same request, so the flags cannot drift between the two
/// programs; `rg` exiting 127 (absent) or failing to spawn both mean the fallback runs.
struct Search {
    pattern: String,
    path: String,
    glob_filter: Option<String>,
    ignore_case: bool,
    fixed_strings: bool,
    max_results: usize,
}

impl Search {
    fn run(self) -> Result<String, String> {
        match run_output("rg", &self.rg_args()) {
            Ok(output) if output.status.code() == Some(127) => self.run_grep(),
            Ok(output) => Matches::new(&output).render(self.max_results),
            Err(e) if e.kind() == io::ErrorKind::NotFound => self.run_grep(),
            Err(e) => Err(format!("grep: failed to run rg: {}", e)),
        }
    }

    fn run_grep(&self) -> Result<String, String> {
        match run_output("grep", &self.grep_args()) {
            Ok(output) => Matches::new(&output).render(self.max_results),
            Err(e) => Err(format!(
                "grep: neither rg nor grep could be executed: {}",
                e
            )),
        }
    }

    fn rg_args(&self) -> Vec<String> {
        let mut args = vec![
            "--line-number".to_string(),
            "--no-heading".to_string(),
            "--color".to_string(),
            "never".to_string(),
            "--with-filename".to_string(),
        ];
        if self.ignore_case {
            args.push("--ignore-case".to_string());
        }
        if self.fixed_strings {
            args.push("--fixed-strings".to_string());
        }
        if let Some(glob_filter) = &self.glob_filter {
            args.push("--glob".to_string());
            args.push(glob_filter.clone());
        }
        self.tail(&mut args);
        args
    }

    fn grep_args(&self) -> Vec<String> {
        let mut args = vec![
            "-r".to_string(),
            "-n".to_string(),
            "-I".to_string(),
            "--color=never".to_string(),
        ];
        if self.ignore_case {
            args.push("-i".to_string());
        }
        if self.fixed_strings {
            args.push("-F".to_string());
        }
        if let Some(glob_filter) = &self.glob_filter {
            args.push(format!("--include={glob_filter}"));
        }
        self.tail(&mut args);
        args
    }

    fn tail(&self, args: &mut Vec<String>) {
        args.push("--".to_string());
        args.push(self.pattern.clone());
        args.push(self.path.clone());
    }
}

pub(super) fn grep(
    pattern: &str,
    path: &str,
    glob_filter: Option<&str>,
    ignore_case: bool,
    fixed_strings: bool,
    max_results: usize,
) -> Result<String, String> {
    Search {
        pattern: pattern.to_string(),
        path: path.to_string(),
        glob_filter: glob_filter.map(str::to_string),
        ignore_case,
        fixed_strings,
        max_results,
    }
    .run()
}

pub(super) fn run_output(program: &str, args: &[String]) -> io::Result<Output> {
    let grants = sandbox::current_grants();
    let mut command = SandboxedCommand::new_with_grants(
        program,
        args,
        sandbox::ResourceLimits::from_env(),
        grants.installed,
    )?;
    command.run_output()
}

/// A search program's output, rendered for the model.
///
/// `grep`'s exit status is the result, not an error: 1 means no matches, which is an
/// answer.
struct Matches {
    status_code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Matches {
    fn new(output: &Output) -> Self {
        Self {
            status_code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
        }
    }

    fn render(self, max_results: usize) -> Result<String, String> {
        match self.status_code {
            Some(0) => {
                // Keep one extra match so truncation is accurate without building a
                // clipped string for every match in a large result.
                let mut lines: Vec<String> = self
                    .stdout
                    .lines()
                    .take(max_results + 1)
                    .map(clip_match_line)
                    .collect();
                let truncated = lines.len() > max_results;
                lines.truncate(max_results);
                let mut result = lines.join("\n");
                if !result.is_empty() {
                    result.push('\n');
                }
                if truncated {
                    result.push_str(&format!(
						"... showing the first {max_results} matching lines; raise max_results for more\n"
					));
                }
                Ok(result)
            }
            Some(1) => Ok("No matches found.".to_string()),
            code => Err(format!(
                "grep failed (exit {code:?}): {}",
                self.stderr.trim()
            )),
        }
    }
}

/// Clips one over-long match line. Path prefix and match text share the line, so this
/// is a flat limit rather than a column-aware one.
pub(super) fn clip_match_line(line: &str) -> String {
    if line.chars().count() <= GREP_LINE_MAX_CHARS {
        return line.to_string();
    }
    let mut text: String = line.chars().take(GREP_LINE_MAX_CHARS).collect();
    text.push('…');
    text
}
