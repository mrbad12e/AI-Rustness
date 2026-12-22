//! Command-line arguments and validation; startup remains in `main`.

#[cfg(test)]
#[path = "../test/cli.rs"]
mod tests;

use std::{env, path::PathBuf, process};

use chat::SessionOptions;

#[derive(Default)]
pub(super) struct Cli {
    pub(super) db: Option<PathBuf>,
    pub(super) list: bool,
    /// `--gc-assets` deletes image files no message references, then exits.
    pub(super) gc_assets: bool,
    pub(super) resume: Option<String>,
    /// `--continue` resolves to the newest session started in this directory.
    pub(super) continue_session: bool,
    pub(super) rename: Option<(String, String)>,
    pub(super) delete: Option<String>,
    pub(super) thinking: Option<bool>,
    pub(super) effort: Option<String>,
    pub(super) stream: Option<bool>,
    pub(super) provider: Option<String>,
    pub(super) prompt: Option<String>,
    pub(super) choose: bool,
    /// `--schedules` lists jobs; `--schedule-add <name>` defines one.
    pub(super) schedules: bool,
    pub(super) schedule_add: Option<String>,
    pub(super) schedule_mode: Option<String>,
    pub(super) schedule_every: Option<i64>,
    pub(super) schedule_task: Option<String>,
    /// Path to a JSON permission rule set for `--schedule-add` in `apply` mode.
    pub(super) schedule_rules: Option<PathBuf>,
    pub(super) schedule_enable: Option<String>,
    pub(super) schedule_disable: Option<String>,
    pub(super) schedule_delete: Option<String>,
    /// `--run-schedules` executes whatever is due, then exits. The intended caller
    /// is an external scheduler (cron, systemd timer, launchd).
    pub(super) run_schedules: bool,
    /// `--web` starts the local web dashboard instead of a chat session.
    pub(super) web: bool,
    pub(super) web_port: Option<u16>,
    pub(super) web_allow_remote: bool,
}

pub(super) fn usage() -> &'static str {
    "Usage: my-rust-harness [OPTIONS]

Options:
  -l, --list                  List saved sessions and exit
      --gc-assets             Delete image files no message references, and exit
  -r, --resume <ID>           Resume a session by id prefix or 'latest'
  -c, --continue              Continue the newest session started in this directory
      --rename <ID> <TITLE>   Rename a session and exit
      --delete <ID>           Delete a session (and its messages) and exit
      --effort LEVEL          Reasoning: none, minimal, low, medium, high, xhigh,
                              max, default or off
      --thinking              Enable extended thinking (the default)
      --no-thinking           Disable extended thinking for this session
      --stream                Stream responses (default for new sessions)
      --no-stream             Disable streamed responses
      --provider <NAME>       Use a saved provider for a new session
      --prompt <TEXT>         Send one prompt, save the turn, and exit
      --choose                Show the provider/model menus even if a model is saved
      --db <PATH>             Database path (default: $HOME/.agents/harness.db)
      --schedules             List scheduled jobs and their last runs
      --schedule-add <NAME>   Define a job (reads task, mode, interval from stdin
                              or the flags below) and exit
      --schedule-mode <MODE>  'propose' (default) or 'apply' for --schedule-add
      --schedule-rules <PATH> JSON rule set for an 'apply' job (required by it),
                              e.g. a JSON array of objects with kind (ReadFile,
                              WriteFile, RunCommand, Network), pattern, and allow.
                              Without it, 'apply' is refused: an unattended job must
                              say exactly what it may do.
      --schedule-every <MIN>  Minutes between runs for --schedule-add (default 1440)
      --schedule-task <TEXT>  Task for --schedule-add (default: the dream pass)
      --schedule-enable <NAME> / --schedule-disable <NAME> / --schedule-delete <NAME>
      --run-schedules         Run every due job and exit (for cron/systemd)
      --web                   Start the local web dashboard and exit (Ctrl-C stops)
      --web-port <PORT>       Port for --web (default 8787)
      --web-allow-remote      Bind 0.0.0.0 instead of 127.0.0.1. Remote access sends
                              local files over the network
  -h, --help                  Show this help

Environment:
  HARNESS_WEB_TOKEN           Token required in the Authorization header for
                              every /api request to the dashboard. If unset, no
                              token is checked. A token is recommended on shared
                              machines."
}

pub(super) fn parse_args() -> Result<Cli, String> {
    parse_from(env::args().skip(1))
}

fn parse_from(mut args: impl Iterator<Item = String>) -> Result<Cli, String> {
    let mut cli = Cli::default();

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--db" => {
                cli.db = Some(PathBuf::from(
                    args.next()
                        .ok_or_else(|| "--db requires a path".to_string())?,
                ));
            }
            "--resume" | "-r" => {
                cli.resume =
                    Some(args.next().ok_or_else(|| {
                        "--resume requires an id, prefix, or 'latest'".to_string()
                    })?);
            }
            "--continue" | "-c" => cli.continue_session = true,
            "--list" | "-l" => cli.list = true,
            "--gc-assets" => cli.gc_assets = true,
            "--schedules" => cli.schedules = true,
            "--schedule-enable" => {
                cli.schedule_enable = Some(
                    args.next()
                        .ok_or_else(|| "--schedule-enable requires a name".to_string())?,
                );
            }
            "--schedule-disable" => {
                cli.schedule_disable = Some(
                    args.next()
                        .ok_or_else(|| "--schedule-disable requires a name".to_string())?,
                );
            }
            "--schedule-delete" => {
                cli.schedule_delete = Some(
                    args.next()
                        .ok_or_else(|| "--schedule-delete requires a name".to_string())?,
                );
            }
            "--run-schedules" => cli.run_schedules = true,
            "--web" => cli.web = true,
            "--web-allow-remote" => cli.web_allow_remote = true,
            "--web-port" => {
                cli.web_port = Some(
                    args.next()
                        .ok_or_else(|| "--web-port requires a port number".to_string())?
                        .parse()
                        .map_err(|_| "--web-port must be a number".to_string())?,
                );
            }
            "--schedule-add" => {
                cli.schedule_add = Some(
                    args.next()
                        .ok_or_else(|| "--schedule-add requires a name".to_string())?,
                );
            }
            "--schedule-mode" => {
                cli.schedule_mode =
                    Some(args.next().ok_or_else(|| {
                        "--schedule-mode requires 'propose' or 'apply'".to_string()
                    })?);
            }
            "--schedule-every" => {
                cli.schedule_every = Some(
                    args.next()
                        .ok_or_else(|| "--schedule-every requires minutes".to_string())?
                        .parse()
                        .map_err(|_| "--schedule-every must be a number of minutes".to_string())?,
                );
            }
            "--schedule-rules" => {
                cli.schedule_rules =
                    Some(PathBuf::from(args.next().ok_or_else(|| {
                        "--schedule-rules requires a path".to_string()
                    })?));
            }
            "--schedule-task" => {
                cli.schedule_task = Some(
                    args.next()
                        .ok_or_else(|| "--schedule-task requires text".to_string())?,
                );
            }
            "--effort" => {
                let value = args.next().ok_or("--effort requires a level")?;
                SessionOptions::default().set_effort(&value)?;
                cli.effort = Some(value);
                cli.thinking = None;
            }
            "--thinking" => cli.thinking = Some(true),
            "--no-thinking" => cli.thinking = Some(false),
            "--stream" => cli.stream = Some(true),
            "--no-stream" => cli.stream = Some(false),
            "--choose" => cli.choose = true,
            "--provider" => {
                cli.provider = Some(
                    args.next()
                        .ok_or_else(|| "--provider requires a name".to_string())?,
                );
            }
            "--prompt" => {
                cli.prompt = Some(
                    args.next()
                        .ok_or_else(|| "--prompt requires text".to_string())?,
                );
            }
            "--rename" => {
                let target = args
                    .next()
                    .ok_or_else(|| "--rename requires an id and a title".to_string())?;
                let title = args
                    .next()
                    .ok_or_else(|| "--rename requires an id and a title".to_string())?;
                cli.rename = Some((target, title));
            }
            "--delete" => {
                cli.delete = Some(
                    args.next()
                        .ok_or_else(|| "--delete requires an id".to_string())?,
                );
            }
            "--help" | "-h" => {
                println!("{}", usage());
                process::exit(0);
            }
            _ if arg.starts_with("--db=") => {
                cli.db = Some(PathBuf::from(&arg["--db=".len()..]));
            }
            _ if arg.starts_with("--resume=") => {
                cli.resume = Some(arg["--resume=".len()..].to_string());
            }
            _ if arg.starts_with("--delete=") => {
                cli.delete = Some(arg["--delete=".len()..].to_string());
            }
            _ if arg.starts_with("--provider=") => {
                cli.provider = Some(arg["--provider=".len()..].to_string());
            }
            _ if arg.starts_with("--prompt=") => {
                cli.prompt = Some(arg["--prompt=".len()..].to_string());
            }
            _ if arg.starts_with("--web-port=") => {
                cli.web_port = Some(
                    arg["--web-port=".len()..]
                        .parse()
                        .map_err(|_| "--web-port must be a number".to_string())?,
                );
            }
            other => return Err(format!("unknown argument: {}", other)),
        }
    }

    if cli.resume.is_some() && cli.continue_session {
        return Err("--resume and --continue both name the session to open".to_string());
    }
    let actions = [
        cli.list,
        cli.resume.is_some() || cli.continue_session,
        cli.rename.is_some(),
        cli.delete.is_some(),
        cli.web,
    ]
    .into_iter()
    .filter(|active| *active)
    .count();
    if actions > 1 {
        return Err(
            "choose only one of --list, --resume/--continue, --rename, --delete, --web".to_string(),
        );
    }
    if !cli.web && (cli.web_port.is_some() || cli.web_allow_remote) {
        return Err("--web-port and --web-allow-remote require --web".to_string());
    }
    if (cli.resume.is_some() || cli.continue_session) && (cli.provider.is_some() || cli.choose) {
        return Err(
            "--provider and --choose only apply to new sessions, not --resume/--continue"
                .to_string(),
        );
    }
    if cli.prompt.is_some() && (cli.list || cli.rename.is_some() || cli.delete.is_some() || cli.web)
    {
        return Err(
            "--prompt cannot be combined with --list, --rename, --delete, or --web".to_string(),
        );
    }
    if cli.provider.as_deref().is_some_and(str::is_empty) {
        return Err("--provider must not be empty".to_string());
    }
    if cli
        .prompt
        .as_deref()
        .is_some_and(|text| text.trim().is_empty())
    {
        return Err("--prompt must not be empty".to_string());
    }
    Ok(cli)
}
