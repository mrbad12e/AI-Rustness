mod chat_tui;
mod config;
mod mentions;
mod models;
mod prompt;
mod repl;

use std::env;
use std::error::Error;
use std::path::PathBuf;
use std::process;
use std::time::Duration;

use crate::config::{
    ActiveModel, AgentsConfig, load_active, load_config, save_active, save_provider_config,
};
use crate::models::fetch_models;
use crate::prompt::prompt;
use crate::repl::{run_chat, run_once};
use chat::{SessionOptions, history_from_session, initial_history, launch_dir, system_prompt};
use reqwest::Client;
use store::{NewSession, Store};

#[derive(Default)]
struct Cli {
    db: Option<PathBuf>,
    list: bool,
    resume: Option<String>,
    rename: Option<(String, String)>,
    delete: Option<String>,
    thinking: Option<bool>,
    stream: Option<bool>,
    provider: Option<String>,
    prompt: Option<String>,
    choose: bool,
    tui: bool,
}

fn usage() -> &'static str {
    "Usage: my-rust-harness [OPTIONS]

Options:
  -l, --list                  List saved sessions and exit
  -r, --resume <ID>           Resume a session by id prefix or 'latest'
      --rename <ID> <TITLE>   Rename a session and exit
      --delete <ID>           Delete a session (and its messages) and exit
      --thinking              Enable extended thinking (the default)
      --no-thinking           Disable extended thinking for this session
      --stream                Stream responses (default for new sessions)
      --no-stream             Disable streamed responses
      --provider <NAME>       Use a saved provider for a new session
      --prompt <TEXT>         Send one prompt, save the turn, and exit
      --tui                   Use the full-screen terminal UI
      --choose                Show the provider/model menus even if a model is saved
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
                cli.resume =
                    Some(args.next().ok_or_else(|| {
                        "--resume requires an id, prefix, or 'latest'".to_string()
                    })?);
            }
            "--list" | "-l" => cli.list = true,
            "--thinking" => cli.thinking = Some(true),
            "--no-thinking" => cli.thinking = Some(false),
            "--stream" => cli.stream = Some(true),
            "--no-stream" => cli.stream = Some(false),
            "--choose" => cli.choose = true,
            "--tui" => cli.tui = true,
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
    if cli.resume.is_some() && (cli.provider.is_some() || cli.choose) {
        return Err("--provider and --choose only apply to new sessions, not --resume".to_string());
    }
    if cli.prompt.is_some() && (cli.list || cli.rename.is_some() || cli.delete.is_some()) {
        return Err("--prompt cannot be combined with --list, --rename, or --delete".to_string());
    }
    if cli.tui && cli.prompt.is_some() {
        return Err("choose one of --tui or --prompt".to_string());
    }
    if cli.tui && (cli.list || cli.rename.is_some() || cli.delete.is_some()) {
        return Err("--tui cannot be combined with --list, --rename, or --delete".to_string());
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

fn choose_provider(cfg: &AgentsConfig) -> Result<(String, String, String), Box<dyn Error>> {
    if cfg.is_empty() {
        println!("No saved providers found. Please enter provider details:");
        let (provider_name, base_url, api_key) = prompt_provider_details()?;
        let saved_path = save_provider_config(&provider_name, &base_url, &api_key)?;
        println!("Saved config to {}", saved_path.display());
        return Ok((provider_name, base_url, api_key));
    }

    println!("\nAvailable providers:");
    for (idx, name) in cfg.keys().enumerate() {
        println!("[{}] {}", idx, name);
    }
    println!("[N] Add another provider");

    let choice = prompt("\nChoose an option (index or 'N' for new):")?;
    if choice.eq_ignore_ascii_case("n") || choice.eq_ignore_ascii_case("new") {
        let (provider_name, base_url, api_key) = prompt_provider_details()?;
        let saved_path = save_provider_config(&provider_name, &base_url, &api_key)?;
        println!("Saved config to {}", saved_path.display());
        Ok((provider_name, base_url, api_key))
    } else {
        let idx: usize = choice.parse().map_err(|_| "Invalid option")?;
        let (name, provider) = cfg.iter().nth(idx).ok_or("Invalid provider index")?;
        Ok((
            name.clone(),
            provider.base_url.clone(),
            provider.key.clone(),
        ))
    }
}

struct ChosenModel {
    id: String,
    context_window: Option<usize>,
}

async fn choose_model(
    client: &Client,
    base_url: &str,
    api_key: &str,
) -> Result<ChosenModel, Box<dyn Error>> {
    let models_res = fetch_models(client, base_url, api_key).await?;

    println!("\nAvailable models:");
    for (idx, model) in models_res.data.iter().enumerate() {
        println!("[{}] {}", idx, model.id);
    }

    let chosen_idx_str = prompt("\nChoose model index to chat (default 0):")?;
    let chosen_idx: usize = chosen_idx_str.parse().unwrap_or(0);
    let chosen = models_res
        .data
        .get(chosen_idx)
        .ok_or("Invalid model index")?;
    Ok(ChosenModel {
        id: chosen.id.clone(),
        context_window: chosen.context_window(),
    })
}

/// Best-effort lookup of the chosen model's context window. Providers that do
/// not implement `/models` (or omit the field) simply leave it unknown, so this
/// never blocks or fails a session; the timeout keeps a hung server from
/// delaying startup.
async fn lookup_context_window(
    client: &Client,
    base_url: &str,
    api_key: &str,
    model: &str,
) -> Option<usize> {
    // `fetch_models` may also query the provider's management API for limits,
    // so allow it the same 10s budget as the interactive `/models` command.
    let response = tokio::time::timeout(
        Duration::from_secs(10),
        fetch_models(client, base_url, api_key),
    )
    .await
    .ok()?
    .ok()?;
    response
        .data
        .into_iter()
        .find(|item| item.id == model)
        .and_then(|item| item.context_window())
}

struct NewTarget {
    provider: String,
    base_url: String,
    api_key: String,
    model: String,
    context_window: Option<usize>,
}

/// Resolves the provider/model for a new session, preferring `active.json` so
/// startup is non-interactive once a model has been used.
async fn choose_new_target(
    client: &Client,
    cfg: &AgentsConfig,
    cli: &Cli,
) -> Result<NewTarget, Box<dyn Error>> {
    let active = if cli.choose { None } else { load_active()? };

    let explicit_provider = match &cli.provider {
        Some(name) => {
            let provider = cfg.get(name).ok_or_else(|| {
                format!(
                    "provider '{}' is not in ~/.agents/config.json; run with --choose to add it",
                    name
                )
            })?;
            let saved_model = active
                .as_ref()
                .filter(|active| active.provider == *name)
                .map(|active| active.model.clone());
            Some((
                name.clone(),
                provider.base_url.clone(),
                provider.key.clone(),
                saved_model,
            ))
        }
        None => None,
    };

    let (provider, base_url, api_key, active_model) =
        if let Some((provider, base_url, api_key, saved_model)) = explicit_provider {
            (provider, base_url, api_key, saved_model)
        } else if let Some(active) = active
            .as_ref()
            .filter(|active| cfg.contains_key(&active.provider))
        {
            let provider = &cfg[&active.provider];
            (
                active.provider.clone(),
                provider.base_url.clone(),
                provider.key.clone(),
                Some(active.model.clone()),
            )
        } else {
            let (provider, base_url, api_key) = choose_provider(cfg)?;
            (provider, base_url, api_key, None)
        };

    let (model, context_window) = if let Some(model) =
        active_model.filter(|model| !model.is_empty())
    {
        println!(
            "Using saved model '{}' from provider '{}' (--choose to pick another).",
            model, provider
        );
        let window = lookup_context_window(client, &base_url, &api_key, &model).await;
        (model, window)
    } else {
        let chosen = choose_model(client, &base_url, &api_key).await?;
        (chosen.id, chosen.context_window)
    };

    Ok(NewTarget {
        provider,
        base_url,
        api_key,
        model,
        context_window,
    })
}

/// Records the model for the next new session without failing the current one.
fn remember_active(provider: &str, base_url: &str, model: &str) {
    let active = ActiveModel {
        provider: provider.to_string(),
        base_url: base_url.to_string(),
        model: model.to_string(),
    };
    if let Err(error) = save_active(&active) {
        eprintln!("warning: could not save ~/.agents/active.json: {}", error);
    }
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
        let mut api_key = cfg
            .get(&provider)
            .map(|provider| provider.key.clone())
            .ok_or_else(|| {
                format!(
                    "provider '{}' is not in ~/.agents/config.json; cannot resume session {}",
                    provider, loaded.session.id
                )
            })?;

        let mut options = SessionOptions::from_json(&loaded.session.options_json);
        let mut options_changed = false;
        if let Some(thinking) = cli.thinking
            && options.thinking != thinking
        {
            options.thinking = thinking;
            options_changed = true;
        }
        if let Some(stream) = cli.stream
            && options.stream != stream
        {
            options.stream = stream;
            options_changed = true;
        }
        if options_changed {
            store.update_options(&loaded.session.id, &options.to_json())?;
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

        remember_active(
            &loaded.session.provider,
            &loaded.session.base_url,
            &loaded.session.model,
        );

        let (mut history, mut next_seq) =
            history_from_session(&loaded.session, &loaded.messages, &launch_dir())?;
        match &cli.prompt {
            Some(text) => {
                run_once(
                    &client,
                    &loaded.session,
                    &api_key,
                    &options,
                    &mut history,
                    &mut next_seq,
                    &mut store,
                    text,
                )
                .await?;
            }
            None => {
                if cli.tui {
                    chat_tui::run_chat(
                        &client,
                        &loaded.session,
                        &api_key,
                        &cfg,
                        &mut store,
                        options,
                        history,
                        next_seq,
                    )
                    .await?;
                } else {
                    run_chat(
                        &client,
                        &loaded.session,
                        &mut api_key,
                        &cfg,
                        &mut store,
                        options,
                        history,
                        next_seq,
                    )
                    .await?;
                }
            }
        }
        return Ok(());
    }

    let mut target = choose_new_target(&client, &cfg, &cli).await?;

    let system_prompt = system_prompt();
    let options = SessionOptions {
        thinking: cli.thinking.unwrap_or(true),
        stream: cli.stream.unwrap_or(true),
        ..Default::default()
    };
    let options_json = options.to_json();
    let cwd = env::current_dir()?.canonicalize()?.display().to_string();
    let session = store.create_session(NewSession {
        provider: &target.provider,
        base_url: &target.base_url,
        model: &target.model,
        cwd: &cwd,
        system_prompt: &system_prompt,
        options_json: &options_json,
        context_window: target.context_window.map_or(0, |window| window as i64),
        permissions: &[],
    })?;
    remember_active(&target.provider, &target.base_url, &target.model);

    let short_id = short_session_id(&session.id);
    println!(
        "\nSaved session {} (resume with --resume {}).",
        session.id, short_id
    );

    let mut history = initial_history(&session, &launch_dir());
    let mut next_seq = 1;
    match &cli.prompt {
        Some(text) => {
            run_once(
                &client,
                &session,
                &target.api_key,
                &options,
                &mut history,
                &mut next_seq,
                &mut store,
                text,
            )
            .await?;
        }
        None => {
            if cli.tui {
                chat_tui::run_chat(
                    &client,
                    &session,
                    &target.api_key,
                    &cfg,
                    &mut store,
                    options,
                    history,
                    next_seq,
                )
                .await?;
            } else {
                run_chat(
                    &client,
                    &session,
                    &mut target.api_key,
                    &cfg,
                    &mut store,
                    options,
                    history,
                    next_seq,
                )
                .await?;
            }
        }
    }

    Ok(())
}

#[cfg(test)]
#[path = "../test/active.rs"]
mod tests;

#[cfg(test)]
#[path = "../test/mention_adapter.rs"]
mod mention_adapter_tests;
