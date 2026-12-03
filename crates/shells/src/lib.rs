//! Background shells started from the chat TUI with `Ctrl-B`.
//!
//! Each shell runs `bash -c <command>` in the harness's working directory with
//! stdin closed, so it cannot steal keys from the terminal, and keeps the last
//! [`OUTPUT_LINES`] lines of its stdout and stderr. There is no async runtime
//! here: statuses are polled with `try_wait`, and one reader thread per stream
//! appends lines to a shared buffer.
//!
//! These are the user's own commands, so unlike the model's `bash` tool they
//! are not wrapped by `crates/tools/src/sandbox.rs`.

use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;

/// Output kept per shell; a long build would otherwise grow without bound.
pub const OUTPUT_LINES: usize = 200;

/// Shells kept in the list; the oldest finished one is dropped past this.
const MAX_SHELLS: usize = 16;

/// What a background shell is doing right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Running,
    /// Finished on its own. The exit code is missing when a signal ended it.
    Done(Option<i32>),
    /// Ended because the user pressed `Ctrl-D` on it.
    Killed,
}

impl State {
    /// Short label shown in the shells panel, e.g. `running` or `exit 0`.
    pub fn label(self) -> String {
        match self {
            State::Running => "running".to_string(),
            State::Done(Some(code)) => format!("exit {}", code),
            State::Done(None) => "no exit code".to_string(),
            State::Killed => "killed".to_string(),
        }
    }
}

/// One background shell. Accessors keep the child process private.
pub struct Shell {
    id: u32,
    command: String,
    child: Child,
    output: Arc<Mutex<Vec<String>>>,
    state: State,
}

impl Shell {
    pub fn id(&self) -> u32 {
        self.id
    }

    pub fn command(&self) -> &str {
        &self.command
    }

    pub fn state(&self) -> State {
        self.state
    }

    /// The most recent output line, if the shell printed anything yet.
    pub fn last_line(&self) -> Option<String> {
        self.output
            .lock()
            .ok()
            .and_then(|output| output.last().cloned())
    }

    /// The bounded stdout/stderr tail, oldest line first.
    pub fn output(&self) -> Vec<String> {
        self.output
            .lock()
            .map(|output| output.clone())
            .unwrap_or_default()
    }
}

/// The shells started during this run, in start order.
#[derive(Default)]
pub struct Shells {
    next_id: u32,
    shells: Vec<Shell>,
}

impl Shells {
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts `bash -c <command>` and returns its id. Reader threads keep a
    /// combined stdout/stderr tail, since the panel shows one merged stream.
    pub fn start(&mut self, command: &str) -> Result<u32, String> {
        let mut child = Command::new("bash")
            .arg("-c")
            .arg(command)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("Could not start `{}`: {}", command, error))?;

        let output = Arc::new(Mutex::new(Vec::new()));
        if let Some(stdout) = child.stdout.take() {
            capture(stdout, Arc::clone(&output));
        }
        if let Some(stderr) = child.stderr.take() {
            capture(stderr, Arc::clone(&output));
        }

        self.next_id += 1;
        let id = self.next_id;
        self.shells.push(Shell {
            id,
            command: command.to_string(),
            child,
            output,
            state: State::Running,
        });
        self.trim();
        Ok(id)
    }

    /// Reaps finished shells. Cheap enough to call once per frame.
    pub fn poll(&mut self) {
        for shell in &mut self.shells {
            if shell.state == State::Running
                && let Ok(Some(status)) = shell.child.try_wait()
            {
                shell.state = State::Done(status.code());
            }
        }
    }

    pub fn shells(&self) -> &[Shell] {
        &self.shells
    }

    pub fn is_empty(&self) -> bool {
        self.shells.is_empty()
    }

    /// How many shells are still running.
    pub fn running(&self) -> usize {
        self.shells
            .iter()
            .filter(|shell| shell.state == State::Running)
            .count()
    }

    pub fn get(&self, id: u32) -> Option<&Shell> {
        self.shells.iter().find(|shell| shell.id == id)
    }

    /// Stops one shell. `SIGKILL` is the only signal `std` can send, and the
    /// reader threads then hit end of file on their own.
    pub fn kill(&mut self, id: u32) {
        if let Some(shell) = self.shells.iter_mut().find(|shell| shell.id == id)
            && shell.state == State::Running
        {
            let _ = shell.child.kill();
            let _ = shell.child.wait();
            shell.state = State::Killed;
        }
    }

    /// Kills every running shell, so background work does not outlive the TUI.
    pub fn kill_all(&mut self) {
        let ids: Vec<u32> = self
            .shells
            .iter()
            .filter(|shell| shell.state == State::Running)
            .map(Shell::id)
            .collect();
        for id in ids {
            self.kill(id);
        }
    }

    /// Keeps the panel bounded by dropping the oldest finished shell.
    fn trim(&mut self) {
        while self.shells.len() > MAX_SHELLS {
            let Some(index) = self
                .shells
                .iter()
                .position(|shell| shell.state != State::Running)
            else {
                return;
            };
            self.shells.remove(index);
        }
    }
}

impl Drop for Shells {
    fn drop(&mut self) {
        self.kill_all();
    }
}

/// Appends every line the child writes to the shared tail. Very long single
/// lines are kept as-is; only the number of lines is bounded.
#[cfg(test)]
#[path = "../test/shells.rs"]
mod tests;

fn capture(stream: impl Read + Send + 'static, output: Arc<Mutex<Vec<String>>>) {
    thread::spawn(move || {
        let reader = BufReader::new(stream);
        for line in reader.lines() {
            let Ok(line) = line else { break };
            let Ok(mut lines) = output.lock() else { break };
            if lines.len() >= OUTPUT_LINES {
                lines.remove(0);
            }
            lines.push(line);
        }
    });
}
