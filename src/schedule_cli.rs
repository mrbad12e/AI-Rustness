use std::error::Error;

use crate::cli::Cli;
use store::Store;

/// Resolve a schedule by exact name (names are unique), for the management flags.
pub(super) fn find_schedule(store: &Store, name: &str) -> Result<store::Schedule, Box<dyn Error>> {
    Ok(app::schedule::find(store, name)?)
}

/// Build a schedule from the CLI flags.
///
/// Defaults are the safe ones: `propose` mode and the built-in dream pass, which
/// cannot modify the working tree. `apply` mode with no rules is refused by the
/// shared creation path, and this function does not paper over that error.
pub(super) fn create_schedule(
    store: &Store,
    cli: &Cli,
    name: &str,
) -> Result<store::Schedule, Box<dyn Error>> {
    // Read and validate the rule file here, and hand the *re-serialized* form to
    // `app::schedule::create`: the store re-parses it, so a typo cannot create a job
    // whose rules silently fail to apply at run time (which would leave it running
    // under the policy default — the behaviour this check exists to prevent). The
    // reader already names the path and the accepted kinds, so its error is passed
    // through unchanged rather than wrapped a second time.
    let rules_json = match cli.schedule_rules.as_deref() {
        Some(path) => Some(app::schedule::load_rule_file(path)?),
        None => None,
    };
    let created = app::schedule::create(
        store,
        &app::schedule::NewJob {
            name,
            task: cli.schedule_task.as_deref(),
            mode: cli.schedule_mode.as_deref(),
            every_minutes: cli.schedule_every,
            rules_json: rules_json.as_deref(),
            cwd: &chat::launch_dir(),
        },
    )?;
    // `create` reports what it ignored rather than printing, so the flags and the
    // slash command describe the same job the same way.
    for warning in &created.warnings {
        eprintln!("note: {warning}");
    }
    Ok(created.schedule)
}

pub(super) fn print_schedules(store: &Store) -> Result<(), Box<dyn Error>> {
    // The same formatter `/schedule list` uses: a job that reads as safe in one and
    // unsafe in the other would be worse than no listing at all.
    for line in app::schedule::report_lines(store)? {
        println!("{line}");
    }
    Ok(())
}

/// Run every due job, as an external scheduler would.
pub(super) async fn run_due_schedules(
    client: &reqwest::Client,
    store: &mut Store,
) -> Result<(), Box<dyn Error>> {
    let now = store.now_iso()?;
    if store.due_schedules(&now)?.is_empty() {
        return Ok(());
    }
    let api_key = active_api_key()?;
    let outcomes = repl::schedule::run_due_schedules(client, store, &api_key).await?;
    for line in repl::schedule::summarize(&outcomes) {
        println!("{line}");
    }
    Ok(())
}

/// The key for whichever provider the last session used.
fn active_api_key() -> Result<String, Box<dyn Error>> {
    let active = app::config::load_active()
        .map_err(|error| format!("reading the last-used model: {error}"))?
        .ok_or_else(|| {
            "no last-used model is recorded; run the harness once interactively first".to_string()
        })?;
    app::config::load_config()?
        .get(&active.provider)
        .map(|provider| provider.key.clone())
        .ok_or_else(|| {
            format!(
                "provider '{}' is not in ~/.agents/config.json",
                active.provider
            )
            .into()
        })
}
