use std::io;
#[cfg(target_os = "macos")]
use std::path::Path;
#[cfg(target_os = "linux")]
use std::path::PathBuf;
use std::process::Command;

/// A command configured for sandboxed execution where the platform supports it.
pub struct SandboxedCommand {
    command: Command,
    sandboxed: bool,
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
            return Ok(Self {
                command: cmd,
                sandboxed: true,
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
                });
            }
        }

        #[allow(unreachable_code)]
        {
            let mut cmd = Command::new(command);
            cmd.args(&args);
            Ok(Self {
                command: cmd,
                sandboxed: false,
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

    /// Runs the command and returns the raw output without interpreting the exit status.
    /// Useful for tools like grep where a nonzero status can be a normal result.
    pub fn run_output(&mut self) -> io::Result<std::process::Output> {
        self.command.output()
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