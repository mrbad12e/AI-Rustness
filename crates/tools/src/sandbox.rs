use std::io::{self, Read};
#[cfg(target_os = "macos")]
use std::path::Path;
#[cfg(target_os = "linux")]
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Hard cap on a model-authored command. A command that outlives this is killed
/// and reported as timed out instead of blocking the turn forever.
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(300);

/// How long to keep reading after the command itself exits. A background child
/// that inherited stdout can hold the pipe open, so this wait must be bounded
/// (see `run_output`).
const DRAIN_GRACE: Duration = Duration::from_millis(250);

const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// A command configured for sandboxed execution where the platform supports it.
pub struct SandboxedCommand {
    command: Command,
    sandboxed: bool,
    timeout: Duration,
}

impl SandboxedCommand {
    /// Builds a command with the current working directory as the writable project root.
    pub fn new(command: impl AsRef<str>, args: &[impl AsRef<str>]) -> io::Result<Self> {
        let project = std::env::current_dir()?.canonicalize()?;
        let command = command.as_ref();
        let args: Vec<&str> = args.iter().map(AsRef::as_ref).collect();

        #[cfg(target_os = "macos")]
        {
            let mut cmd = Command::new("sandbox-exec");
            cmd.arg("-p")
                .arg(seatbelt_profile(&project))
                .arg(command)
                .args(&args);
            // Own process group so a timeout can kill the whole tree.
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                cmd.process_group(0);
            }
            return Ok(Self {
                command: cmd,
                sandboxed: true,
                timeout: COMMAND_TIMEOUT,
            });
        }

        #[cfg(target_os = "linux")]
        {
            if let Some(bwrap) = find_bwrap() {
                let mut cmd = Command::new(bwrap);
                // Default: let the command see the real /tmp (still read-only via --ro-bind / /).
                // Make it writable so temp files behave like the host and are shared with the file tools.
                cmd.args(["--die-with-parent", "--new-session", "--unshare-net"])
                    .args(["--ro-bind", "/", "/"])
                    .args(["--dev", "/dev"])
                    .args(["--proc", "/proc"])
                    // Make /tmp writable by binding host /tmp through (instead of a private tmpfs).
                    .args(["--bind", "/tmp", "/tmp"])
                    .arg("--bind")
                    .arg(&project)
                    .arg(&project)
                    .arg("--chdir")
                    .arg(&project)
                    .arg("--")
                    .arg(command)
                    .args(&args);
                return Ok(Self {
                    command: cmd,
                    sandboxed: true,
                    timeout: COMMAND_TIMEOUT,
                });
            }
        }

        #[allow(unreachable_code)]
        {
            let mut cmd = Command::new(command);
            cmd.args(&args);
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                cmd.process_group(0);
            }
            Ok(Self {
                command: cmd,
                sandboxed: false,
                timeout: COMMAND_TIMEOUT,
            })
        }
    }

    /// Runs the command, capturing stdout and stderr.
    /// Returns stdout on success, otherwise an error containing stderr.
    pub fn run(&mut self) -> io::Result<String> {
        let output = self.run_output()?;
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();

        if output.status.success() {
            Ok(stdout)
        } else {
            Err(io::Error::new(
                io::ErrorKind::Other,
                format!("command exited with status {}: {}", output.status, stderr),
            ))
        }
    }

    /// Overrides the hard time cap. Mainly for tests, which must not wait for
    /// the production timeout.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Runs the command and returns the raw output without interpreting the exit status.
    /// Useful for tools like grep where a nonzero status can be a normal result.
    ///
    /// The command is bounded by `self.timeout`. Output is read on background
    /// threads rather than with `Command::output()`, because `output()` blocks
    /// until every writer closes the pipe: `sleep 8 & echo launched` returned
    /// only after 8s, even though the shell itself had already exited. Here the
    /// readers get a short grace period after the child exits and then the
    /// output so far is returned.
    pub fn run_output(&mut self) -> io::Result<Output> {
        self.command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = self.command.spawn()?;

        let stdout = Arc::new(Mutex::new(Vec::new()));
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let readers = Arc::new(AtomicUsize::new(0));

        if let Some(pipe) = child.stdout.take() {
            readers.fetch_add(1, Ordering::SeqCst);
            read_in_background(pipe, Arc::clone(&stdout), Arc::clone(&readers));
        }
        if let Some(pipe) = child.stderr.take() {
            readers.fetch_add(1, Ordering::SeqCst);
            read_in_background(pipe, Arc::clone(&stderr), Arc::clone(&readers));
        }

        let deadline = Instant::now() + self.timeout;
        let mut timed_out = false;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break Some(status);
            }
            if Instant::now() >= deadline {
                timed_out = true;
                kill_process_group(&mut child);
                break child.wait().ok();
            }
            thread::sleep(POLL_INTERVAL);
        };

        // A child that backgrounded a process inheriting stdout leaves the
        // reader blocked after the shell exits. Do not wait for it.
        let drain_deadline = Instant::now() + DRAIN_GRACE;
        while readers.load(Ordering::SeqCst) > 0 && Instant::now() < drain_deadline {
            thread::sleep(Duration::from_millis(5));
        }

        let stdout = take_buffer(&stdout);
        let stderr = take_buffer(&stderr);

        if timed_out {
            let mut message = format!(
                "command timed out after {} and was killed",
                describe_timeout(self.timeout)
            );
            let detail = String::from_utf8_lossy(&stderr);
            let detail = detail.trim();
            if !detail.is_empty() {
                message.push_str(": ");
                message.push_str(tail(detail, 2_000));
            }
            return Err(io::Error::new(io::ErrorKind::TimedOut, message));
        }

        let status = status.ok_or_else(|| {
            io::Error::new(io::ErrorKind::Other, "command exited without a status")
        })?;
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    }

    pub fn is_sandboxed(&self) -> bool {
        self.sandboxed
    }

    pub fn command_mut(&mut self) -> &mut Command {
        &mut self.command
    }

    pub fn into_command(self) -> Command {
        self.command
    }
}

fn read_in_background(
    mut pipe: impl Read + Send + 'static,
    buffer: Arc<Mutex<Vec<u8>>>,
    readers: Arc<AtomicUsize>,
) {
    thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    if let Ok(mut buffer) = buffer.lock() {
                        buffer.extend_from_slice(&chunk[..n]);
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        readers.fetch_sub(1, Ordering::SeqCst);
    });
}

fn take_buffer(buffer: &Arc<Mutex<Vec<u8>>>) -> Vec<u8> {
    buffer
        .lock()
        .map(|mut buffer| std::mem::take(&mut *buffer))
        .unwrap_or_default()
}

fn describe_timeout(timeout: Duration) -> String {
    if timeout.as_secs() > 0 {
        format!("{}s", timeout.as_secs())
    } else {
        format!("{}ms", timeout.as_millis())
    }
}

fn tail(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut start = text.len() - max;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// Kills the command's process group so background children do not survive a
/// timeout. On Linux bwrap is a session leader (`--new-session`); the fallback
/// path opts into its own group in `SandboxedCommand::new`.
fn kill_process_group(child: &mut Child) {
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-KILL", &format!("-{}", child.id())])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Convenience: build and run a sandboxed command, capturing its stdout.
pub fn run_command(command: impl AsRef<str>, args: &[impl AsRef<str>]) -> io::Result<String> {
    let mut cmd = SandboxedCommand::new(command, args)?;
    cmd.run()
}

#[cfg(target_os = "macos")]
fn seatbelt_profile(project: &Path) -> String {
    let project = project.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\\\"");
    format!(
        "(version 1)\n(deny default)\n(allow process*)\n(allow file-read*)\n(allow file-write* (subpath \"{}\"))\n(deny file-write* (subpath \"{project}/.git\"))\n(deny network*)\n",
        project.display()
    )
}

#[cfg(target_os = "linux")]
fn find_bwrap() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join("bwrap"))
        .find(|candidate| candidate.is_file())
}