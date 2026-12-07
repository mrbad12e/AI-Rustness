use std::io::{self, Write};

pub fn prompt(label: &str) -> io::Result<String> {
    Ok(prompt_or_eof(label)?.unwrap_or_default())
}

/// Like [`prompt`], but distinguishes end-of-input from an empty line.
///
/// A scripted session (`printf '...' | my-rust-harness --choose`) must stop when
/// stdin closes. Returning an empty string for EOF made the chat loop treat it
/// as a blank prompt and print `You:` forever.
pub fn prompt_or_eof(label: &str) -> io::Result<Option<String>> {
    print!("{}", label);
    io::stdout().flush()?;

    let mut input = String::new();
    if io::stdin().read_line(&mut input)? == 0 {
        return Ok(None);
    }
    Ok(Some(input.trim().to_string()))
}

/// Prompt for a secret with terminal echo disabled, restoring echo even on
/// error or EOF via a `Drop` guard. If `stty` is missing or stdin is not a
/// TTY, falls back to reading plainly rather than failing the command.
/// Returns `None` on EOF.
pub fn prompt_secret(label: &str) -> io::Result<Option<String>> {
    let echo = EchoGuard::new();
    print!("{}", label);
    io::stdout().flush()?;

    let mut input = String::new();
    if io::stdin().read_line(&mut input)? == 0 {
        return Ok(None);
    }
    drop(echo); // restore echo before returning
    Ok(Some(input.trim().to_string()))
}

/// Attempts `stty -echo` on construction and restores echo (`stty echo`) on
/// drop. If `stty` is unavailable or the initial `-echo` fails, the guard is
/// inactive and input is read plainly — masking is a best-effort UX, never a
/// reason to fail the command.
struct EchoGuard {
    active: bool,
}

impl EchoGuard {
    fn new() -> Self {
        let active = std::process::Command::new("stty")
            .arg("-echo")
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        Self { active }
    }
}

impl Drop for EchoGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = std::process::Command::new("stty").arg("echo").status();
        }
    }
}
