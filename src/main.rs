mod chat;
mod config;
mod models;
mod prompt;
mod sandbox;
mod store;
mod tools;

use std::env;
use std::error::Error;
use std::path::PathBuf;
use std::process;

use crate::chat::{history_from_stored, initial_history, run_chat};
use crate::config::{load_config, save_provider_config};
use crate::models::fetch_models;
use crate::prompt::prompt;
use crate::store::{NewSession, Store};

#[derive(Default)]
struct Cli {
    db: Option<PathBuf>,
    list: bool,
    resume: Option<String>,
    rename: Option<(String, String)>,
    delete: Option<String>,
    thinking: Option<bool>,
}

fn usage() -> &'static str {
    "Usage: my-rust-harness [OPTIONS]

Options:
  -l, --list                  List saved sessions and exit
  -r, --resume <ID>           Resume a session by id prefix or 'latest'
      --rename <ID> <TITLE>   Rename a session and exit
      --delete <ID>           Delete a session (and its messages) and exit
      --thinking              Enable extended thinking for this session
      --no-thinking           Disable extended thinking for this session
      --db <PATH>             Database path (default: $HOME/.agents/harness.db)
  -h, --help                  Show this help"
}

fn parse_args() -> Result<Cli, String> {
    let mut cli = Cli::default();
    let mut args = env::args().skip(1);

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--db" => {
                cli.db = Some(PathBuf::from(
                    args.next()
                        .ok_or_else(|| "--db requires a path".to_string())?,
                ));
            }
            "--resume" | "-r" => {
                cli.resume = Some(
                    args.next()
                        .ok_or_else(|| "--resume requires an id, prefix, or 'latest'".to_string())?,
                );
            }
            "--list" | "-l" => cli.list = true,
            "--thinking" => cli.thinking = Some(true),
            "--no-thinking" => cli.thinking = Some(false),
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
            other => return Err(format!("unknown argument: {}", other)),
        }
    }

    let actions = [
        cli.list,
        cli.resume.is_some(),
        cli.rename.is_some(),
        cli.delete.is_some(),
    ]
    .into_iter()
    .filter(|active| *active)
    .count();
    if actions > 1 {
        return Err("choose only one of --list, --resume, --rename, --delete".to_string());
    }
    Ok(cli)
}

fn database_path(cli: &Cli) -> Result<PathBuf, Box<dyn Error>> {
    if let Some(path) = &cli.db {
        if path.as_os_str().is_empty() {
            return Err("--db path must not be empty".into());
        }
        return Ok(path.clone());
    }
    if let Ok(path) = env::var("MY_RUST_HARNESS_DB") {
        if !path.is_empty() {
            return Ok(PathBuf::from(path));
        }
    }
    let home = env::var("HOME")?;
    Ok(PathBuf::from(home).join(".agents").join("harness.db"))
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut clipped: String = text.chars().take(max.saturating_sub(1)).collect();
    clipped.push('…');
    clipped
}

/// UUIDv7's first 8 hex chars only cover ~65 seconds, so show enough of the
/// timestamp plus version/random bits to keep ids distinct in `--list`.
fn short_session_id(id: &str) -> &str {
    id.get(..16).unwrap_or(id)
}

fn print_sessions(store: &Store) -> Result<(), Box<dyn Error>> {
    let sessions = store.list_sessions(50)?;
    if sessions.is_empty() {
        println!("No saved sessions.");
        return Ok(());
    }

    println!(
        "{:<16}  {:<24}  {:>4}  {:<30}  {}",
        "ID", "UPDATED", "MSGS", "MODEL", "TITLE"
    );
    for session in sessions {
        let short_id = short_session_id(&session.id);
        println!(
            "{:<16}  {:<24}  {:>4}  {:<30}  {}",
            short_id,
            session.updated_at,
            session.message_count,
            clip(&session.model, 30),
            clip(&session.title, 60)
        );
    }
    Ok(())
}

fn prompt_provider_details() -> Result<(String, String, String), Box<dyn Error>> {
    let provider_name = prompt("Input provider name:")?;
    let base_url = prompt("Input base url:")?;
    let api_key = prompt("Input api key:")?;
    Ok((provider_name, base_url, api_key))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let cli = match parse_args() {
        Ok(cli) => cli,
        Err(error) => {
            eprintln!("error: {}\n\n{}", error, usage());
            process::exit(2);
        }
    };

    let client = reqwest::Client::new();
    let db_path = database_path(&cli)?;
    let mut store = Store::open(&db_path)?;

    if cli.list {
        print_sessions(&store)?;
        return Ok(());
    }

    if let Some((target, title)) = &cli.rename {
        store.rename_session(target, title)?;
        println!("Renamed session '{}' to \"{}\".", target, title);
        return Ok(());
    }

    if let Some(target) = &cli.delete {
        store.delete_session(target)?;
        println!("Deleted session '{}'.", target);
        return Ok(());
    }

    let cfg = load_config()?;

    if let Some(target) = cli.resume.as_deref() {
        let loaded = store.load_session(target)?;
        let provider = loaded.session.provider.clone();
        let api_key = cfg
            .get(&provider)
            .map(|provider| provider.key.clone())
            .ok_or_else(|| {
                format!(
                    "provider '{}' is not in ~/.agents/config.json; cannot resume session {}",
                    provider, loaded.session.id
                )
            })?;

        let mut options = chat::SessionOptions::from_json(&loaded.session.options_json);
        if let Some(thinking) = cli.thinking {
            if options.thinking != thinking {
                options.thinking = thinking;
                store.update_options(&loaded.session.id, &options.to_json())?;
            }
        }

        let cwd = env::current_dir()?.canonicalize()?;
        if cwd.to_string_lossy() != loaded.session.cwd {
            eprintln!(
                "warning: session was created in {} (current: {}); relative tool paths may not match.",
                loaded.session.cwd,
                cwd.display()
            );
        }

        println!(
            "Resuming session {} ({} messages, model '{}', created {}, updated {}).",
            loaded.session.id,
            loaded.messages.len(),
            loaded.session.model,
            loaded.session.created_at,
            loaded.session.updated_at
        );
        if !loaded.session.title.is_empty() {
            println!("Title: {}", loaded.session.title);
        }

        let (history, next_seq) = history_from_stored(&loaded.messages)?;
        run_chat(
            &client,
            &loaded.session,
            &api_key,
            &mut store,
            options,
            history,
            next_seq,
        )
        .await?;
        return Ok(());
    }

    let (provider_name, base_url, api_key) = if cfg.is_empty() {
        println!("No saved providers found. Please enter provider details:");
        prompt_provider_details()?
    } else {
        println!("\nAvailable providers:");
        for (idx, name) in cfg.keys().enumerate() {
            println!("[{}] {}", idx, name);
        }
        println!("[N] Add another provider");

        let choice = prompt("\nChoose an option (index or 'N' for new):")?;
        if choice.eq_ignore_ascii_case("n") || choice.eq_ignore_ascii_case("new") {
            prompt_provider_details()?
        } else {
            let idx: usize = choice.parse().map_err(|_| "Invalid option")?;
            let (name, provider) = cfg
                .into_iter()
                .nth(idx)
                .ok_or("Invalid provider index")?;
            (name, provider.base_url, provider.key)
        }
    };

    let models_res = fetch_models(&client, &base_url, &api_key).await?;

    println!("\nModels for provider '{}':", provider_name);
    for (idx, m) in models_res.data.iter().enumerate() {
        println!("[{}] {}", idx, m.id);
    }

    let saved_path = save_provider_config(&provider_name, &base_url, &api_key)?;
    println!("\nSaved config to {}", saved_path.display());

    let chosen_idx_str = prompt("\nChoose model index to chat (default 0):")?;
    let chosen_idx: usize = chosen_idx_str.parse().unwrap_or(0);
    let model_id = models_res
        .data
        .get(chosen_idx)
        .ok_or("Invalid model index")?
        .id
        .clone();

    let system_prompt = chat::system_prompt();
    let options = chat::SessionOptions {
        thinking: cli.thinking.unwrap_or(false),
        ..Default::default()
    };
    let options_json = options.to_json();
    let cwd = env::current_dir()?.canonicalize()?.display().to_string();
    let session = store.create_session(NewSession {
        provider: &provider_name,
        base_url: &base_url,
        model: &model_id,
        cwd: &cwd,
        system_prompt: &system_prompt,
        options_json: &options_json,
    })?;
    let short_id = short_session_id(&session.id);
    println!(
        "\nSaved session {} (resume with --resume {}).",
        session.id, short_id
    );

    let history = initial_history(&session);
    run_chat(
        &client,
        &session,
        &api_key,
        &mut store,
        options,
        history,
        1,
    )
    .await?;

    Ok(())
}