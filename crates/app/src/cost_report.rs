//! The `/cost` report, assembled from the store and the config.
//!
//! Both front ends call this and then render the lines their own way (stdout
//! versus a replacing transcript block), for the same reason `app::schedule` owns
//! the schedule formatter: two copies of "what this report says" drift, and a cost
//! report that disagrees with itself between the REPL and the TUI is worse than
//! none.

use anyhow::Result;
use commands::CostAction;
use store::Store;

use crate::cost::{self, PriceTable};
use crate::project::{self, Loaded};

/// The config in effect for `launch_dir`, read fresh.
///
/// Read per call rather than cached for the process: a user who adds a `[[price]]`
/// entry while the harness is running expects `/cost` to see it, and the file is
/// small enough that the read is not worth a cache-invalidation story.
pub fn config_for(launch_dir: &str, home: Option<&std::path::Path>) -> Loaded {
    project::load(std::path::Path::new(launch_dir), home)
}

/// Builds the report for one `/cost` verb.
///
/// `session_id` is what `CostAction::Session` sums; `Total` ignores it. The two are
/// deliberately different numbers: a session's own cost is what a user watches
/// while working, and the database's total is what a quota makes urgent.
pub fn report(
    store: &Store,
    action: &CostAction,
    session_id: Option<&str>,
    launch_dir: &str,
    home: Option<&std::path::Path>,
) -> Result<Vec<String>> {
    let loaded = config_for(launch_dir, home);
    let prices: PriceTable = loaded.prices();
    let mut lines = match action {
        CostAction::Session => match session_id {
            Some(id) => {
                let events = store.usage_events(id)?;
                let report = store.usage_report(Some(id))?;
                cost::report_lines(&report, &events, &prices, "this session")
            }
            None => vec!["No session to report on yet.".to_string()],
        },
        CostAction::Total => {
            let events = store.all_usage_events()?;
            let report = store.usage_report(None)?;
            cost::report_lines(&report, &events, &prices, "this database")
        }
        CostAction::Prices => {
            let sources: Vec<String> = loaded
                .sources
                .iter()
                .map(|path| path.display().to_string())
                .collect();
            cost::price_lines(&prices, &sources)
        }
        CostAction::Unknown(message) => vec![message.clone()],
    };
    // A config file that did not load must say so here rather than only at startup:
    // `/cost prices` is exactly where a user looks when the total is wrong, and "the
    // file you just edited is not valid TOML" is the answer.
    for warning in &loaded.warnings {
        lines.push(format!("warning: {warning}"));
    }
    Ok(lines)
}
