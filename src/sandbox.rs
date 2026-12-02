use std::io;
use std::path::{Path, PathBuf};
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
			return Ok(Self { command: cmd, sandboxed: true });
		}

		#[cfg(target_os = "linux")]
		{
			if let Some(bwrap) = find_bwrap() {
				let mut cmd = Command::new(bwrap);
				cmd.args(["--die-with-parent", "--new-session", "--unshare-net"])
					.args(["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc"])
					.arg("--bind")
					.arg(&project)
					.arg(&project)
					.arg("--chdir")
					.arg(&project)
					.arg("--")
					.arg(command)
					.args(&args);
				return Ok(Self { command: cmd, sandboxed: true });
			}
		}

		#[allow(unreachable_code)]
		{
			let mut cmd = Command::new(command);
			cmd.args(&args);
			Ok(Self { command: cmd, sandboxed: false })
		}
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

#[cfg(target_os = "macos")]
fn seatbelt_profile(project: &Path) -> String {
	let project = project.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
	format!(
		"(version 1)\n(deny default)\n(allow process*)\n(allow file-read*)\n(allow file-write* (subpath \"{project}\"))\n(deny file-write* (subpath \"{project}/.git\"))\n(deny network*)\n"
	)
}

#[cfg(target_os = "linux")]
fn find_bwrap() -> Option<PathBuf> {
	let path = std::env::var_os("PATH")?;
	std::env::split_paths(&path)
		.map(|dir| dir.join("bwrap"))
		.find(|candidate| candidate.is_file())
}
