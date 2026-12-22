/// A pattern that names a program, not a whole command line.
///
/// A path to an executable is still a program pattern. Keeping that path is
/// important for project-local runtimes such as `.venv/bin/python`: reducing it
/// to `python` would make an approval for the project runtime indistinguishable
/// from an approval for a system executable with the same basename.
pub(super) fn is_program_pattern(pattern: &str) -> bool {
    !pattern.is_empty()
        && !pattern
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, ';' | '|' | '&' | '<' | '>' | '(' | ')'))
}

/// A pattern that describes a whole command line.
pub(super) fn is_command_pattern(pattern: &str) -> bool {
    !is_program_pattern(pattern)
}

/// Programs that read stdin and write stdout. Downstream of a pipe they trim
/// another program's output; they are in the deny list because using them on a
/// *file* duplicates `read_file`/`read_lines`/`grep`.
pub(super) fn is_output_filter(program: &str) -> bool {
    matches!(
        program.rsplit('/').next().unwrap_or(program),
        "head" | "tail" | "wc" | "sort" | "uniq" | "cut" | "tr" | "nl" | "grep"
    )
}

/// A shell command string, read the way the policy needs it.
///
/// The split is a heuristic that backs a nudge, not a shell parser. It handles
/// the common `a && b`, `a | b`, `a; b`, `sudo`, `env`, `xargs` and `sh -c`
/// forms. Obfuscation (`eval`, encoded strings, aliases) can still bypass it;
/// the sandbox remains the real boundary.
#[derive(Debug, Clone)]
pub struct CommandLine {
    text: String,
}

impl CommandLine {
    /// Reads `text`, stripping heredoc bodies first.
    pub fn parse(text: &str) -> Self {
        Self {
            text: strip_heredocs(text),
        }
    }

    /// The command as written (after heredoc stripping).
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The programs it invokes, each tagged with whether it sits downstream of a
    /// pipe.
    ///
    /// [`Command::parse`] is the policy-facing reading of the same string.
    pub fn programs(&self) -> Vec<(String, bool)> {
        let mut sites = Vec::new();
        for (segment, piped) in self.segments() {
            let mut programs = Vec::new();
            collect_programs(&segment, &mut programs, 0);
            sites.extend(programs.into_iter().map(|program| (program, piped)));
        }
        sites
    }

    /// The program names alone.
    pub fn program_names(&self) -> Vec<String> {
        self.programs()
            .into_iter()
            .map(|(program, _)| program)
            .collect()
    }

    /// Splits the command into segments at `;`, `|`, `&`, newline, `(`, `)`.
    fn segments(&self) -> Vec<(String, bool)> {
        let mut segments = Vec::new();
        let mut current = String::new();
        let mut quote: Option<char> = None;
        let mut escaped = false;
        let mut piped = false;

        for ch in self.text.chars() {
            if escaped {
                current.push(ch);
                escaped = false;
                continue;
            }
            if ch == '\\' && quote != Some('\'') {
                current.push(ch);
                escaped = true;
                continue;
            }
            if let Some(active) = quote {
                current.push(ch);
                if ch == active {
                    quote = None;
                }
                continue;
            }
            if ch == '\'' || ch == '"' {
                quote = Some(ch);
                current.push(ch);
                continue;
            }
            if matches!(ch, ';' | '|' | '&' | '\n' | '(' | ')') {
                if !current.trim().is_empty() {
                    segments.push((std::mem::take(&mut current), piped));
                }
                piped = ch == '|';
                continue;
            }
            current.push(ch);
        }
        if !current.trim().is_empty() {
            segments.push((current, piped));
        }
        segments
    }
}

/// Splits a shell command into the program names it invokes.
pub fn parse_programs(command: &str) -> Vec<String> {
    CommandLine::parse(command).program_names()
}

/// Removes `<<'EOF' … EOF` bodies, keeping the line that opens them.
fn strip_heredocs(command: &str) -> String {
    let mut out = String::with_capacity(command.len());
    let mut lines = command.split('\n');
    while let Some(line) = lines.next() {
        out.push_str(line);
        out.push('\n');
        let Some(delimiter) = heredoc_delimiter(line) else {
            continue;
        };
        for body in lines.by_ref() {
            if body.trim() == delimiter {
                break;
            }
        }
    }
    out
}

/// The closing delimiter of a heredoc opened on `line`, if there is one.
fn heredoc_delimiter(line: &str) -> Option<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut index = 0;
    let mut quote: Option<char> = None;

    while index < chars.len() {
        let ch = chars[index];
        if let Some(active) = quote {
            if ch == active {
                quote = None;
            }
            index += 1;
            continue;
        }
        if ch == '\'' || ch == '"' {
            quote = Some(ch);
            index += 1;
            continue;
        }
        if ch != '<' || chars.get(index + 1) != Some(&'<') {
            index += 1;
            continue;
        }

        let mut next = index + 2;
        // `<<<` is a here-string, not a heredoc.
        if chars.get(next) == Some(&'<') {
            index = next + 1;
            continue;
        }
        // `<<-` allows a tab-indented terminator.
        if chars.get(next) == Some(&'-') {
            next += 1;
        }
        while chars.get(next).is_some_and(|ch| ch.is_whitespace()) {
            next += 1;
        }
        let closing = match chars.get(next) {
            Some(&ch) if ch == '\'' || ch == '"' => {
                next += 1;
                Some(ch)
            }
            _ => None,
        };
        let mut delimiter = String::new();
        while let Some(&ch) = chars.get(next) {
            if let Some(active) = closing {
                if ch == active {
                    break;
                }
            } else if ch.is_whitespace() || matches!(ch, ';' | '|' | '&' | ')' | '>') {
                break;
            }
            delimiter.push(ch);
            next += 1;
        }
        if !delimiter.is_empty() {
            return Some(delimiter);
        }
        index = next;
    }
    None
}

fn collect_programs(segment: &str, out: &mut Vec<String>, depth: usize) {
    if depth > 4 {
        return;
    }
    let words = shell_words(segment);
    let mut index = 0;

    // Skip leading shell keywords and their syntax. Without this, `for`, `do`,
    // and `done` are reported as programs and each one contributes its own ask.
    loop {
        while index < words.len() && looks_like_assignment(&words[index]) {
            index += 1;
        }
        let Some(word) = words.get(index) else {
            return;
        };
        match basename(word).as_str() {
            "for" | "select" | "case" | "function" | "in" | "done" | "fi" | "esac" | "}" => return,
            "if" | "while" | "until" | "elif" | "then" | "else" | "do" | "!" | "{" => {
                index += 1;
            }
            _ => break,
        }
    }

    // Skip wrappers (`sudo`, `env`, `timeout`, ...) and their options.
    while index < words.len() {
        let wrapper = basename(&words[index]);
        if !matches!(
            wrapper.as_str(),
            "sudo"
                | "env"
                | "command"
                | "exec"
                | "time"
                | "nohup"
                | "nice"
                | "stdbuf"
                | "timeout"
                | "builtin"
        ) {
            break;
        }
        index += 1;
        while index < words.len() && words[index].starts_with('-') {
            index += 1;
        }
        if wrapper == "timeout" && index < words.len() {
            index += 1;
        }
        while index < words.len() && looks_like_assignment(&words[index]) {
            index += 1;
        }
    }

    let Some(word) = words.get(index) else {
        return;
    };
    // Keep the executable's spelling, including a directory. A project-local
    // runtime such as `.venv/bin/python` must remain distinguishable from a
    // system `python`; program rules can still match its basename below.
    let program = word.clone();
    let name = basename(&program);
    if name.is_empty() {
        return;
    }

    // A bare number is a redirect target (`2>&1`), not a program.
    if name.chars().all(|ch| ch.is_ascii_digit()) {
        return;
    }

    if super::action::is_interpreter(&name) {
        out.push(program);
        if let Some(position) = words.iter().position(|word| word == "-c") {
            if let Some(script) = words.get(position + 1) {
                for (inner, _) in CommandLine::parse(script).segments() {
                    collect_programs(&inner, out, depth + 1);
                }
            }
        }
        return;
    }

    if name == "xargs" {
        let mut next = index + 1;
        while next < words.len() && words[next].starts_with('-') {
            if matches!(
                words[next].as_str(),
                "-n" | "-I" | "-P" | "-d" | "-L" | "-s" | "--max-args" | "--replace"
            ) {
                next += 1;
            }
            next += 1;
        }
        if let Some(word) = words.get(next) {
            out.push(word.clone());
        }
        return;
    }

    out.push(program);
}

fn shell_words(segment: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;

    for ch in segment.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' && quote != Some('\'') {
            escaped = true;
            continue;
        }
        if let Some(active) = quote {
            if ch == active {
                quote = None;
            } else {
                current.push(ch);
            }
            continue;
        }
        if ch == '\'' || ch == '"' {
            quote = Some(ch);
            continue;
        }
        if ch.is_whitespace() {
            if !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
            continue;
        }
        current.push(ch);
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

fn basename(word: &str) -> String {
    word.rsplit('/').next().unwrap_or(word).to_string()
}

fn looks_like_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}
