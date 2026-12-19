//! Tests for the `/cost` formatter and its report assembly.

use super::*;
use crate::cost::{Price, PriceTable};
use store::{RequestKind, UsageEvent};

/// A temp directory that removes itself when the test ends.
///
/// Bound to a named local in every test: `let path = scratch("x").join("y")` would
/// drop the guard at the end of the statement and delete the directory before the
/// test opens the database inside it.
struct Scratch(std::path::PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl std::ops::Deref for Scratch {
    type Target = std::path::Path;
    fn deref(&self) -> &std::path::Path {
        &self.0
    }
}

fn scratch(tag: &str) -> Scratch {
    let dir = std::env::temp_dir().join(format!(
        "my-rust-harness-cost-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    Scratch(dir)
}

/// An open store in `dir`, with a config file written when `config` is given.
fn store_in(dir: &std::path::Path, config: Option<&str>) -> store::Store {
    if let Some(config) = config {
        std::fs::create_dir_all(dir.join(".agents")).unwrap();
        std::fs::write(dir.join(".agents").join("config.toml"), config).unwrap();
    }
    store::Store::open(dir.join("harness.db")).unwrap()
}

fn new_session(store: &mut store::Store, model: &str) -> store::Session {
    store
        .create_session(store::NewSession {
            provider: "test",
            base_url: "http://localhost/v1",
            model,
            cwd: "/tmp",
            system_prompt: "s",
            options_json: "{}",
            context_window: 0,
            permissions: &[],
            ..store::NewSession::default()
        })
        .unwrap()
}

fn event(kind: RequestKind, model: &str, input: u64, output: u64) -> UsageEvent {
    UsageEvent {
        kind,
        model: model.to_string(),
        input,
        output,
        created_at: "2026-01-01T00:00:00Z".to_string(),
    }
}

/// Records `events` into a fresh database and returns the store, its session and
/// the corresponding report.
fn seeded(tag: &str, events: &[UsageEvent]) -> (Scratch, store::Store, String, store::UsageReport) {
    let dir = scratch(tag);
    let mut store = store_in(&dir, None);
    let session = new_session(&mut store, "test-model");
    for event in events {
        store
            .record_usage(
                &session.id,
                event.kind,
                &event.model,
                event.input,
                event.output,
            )
            .unwrap();
    }
    let report = store.usage_report(Some(&session.id)).unwrap();
    (dir, store, session.id, report)
}

fn price(model: &str, input: f64, output: f64) -> Price {
    Price {
        model: model.to_string(),
        input_per_million: input,
        output_per_million: output,
    }
}

#[test]
fn an_empty_session_says_so_and_does_not_imply_zero_spend() {
    let lines = cost::report_lines(
        &store::UsageReport::default(),
        &[],
        &PriceTable::default(),
        "this session",
    );
    assert!(lines[0].contains("No token usage recorded"), "{lines:?}");
    // The distinction that matters: not recorded is not the same as free.
    assert!(lines[1].contains("not a free one"), "{lines:?}");
}

#[test]
fn a_single_model_session_reports_tokens_and_a_cost() {
    let events = [event(RequestKind::Chat, "m", 1_000_000, 100_000)];
    let (_dir, _store, _id, report) = seeded("single", &events);
    let prices = PriceTable {
        price: vec![price("m", 3.0, 15.0)],
    };
    let lines = cost::report_lines(&report, &events, &prices, "this session");

    assert!(lines[0].contains("1 request(s)"), "{lines:?}");
    assert!(lines[0].contains("1.00m in"), "{lines:?}");
    // 1M in at $3 + 0.1M out at $15 = $3.00 + $1.50 = $4.50.
    assert!(lines.iter().any(|line| line.contains("$4.50")), "{lines:?}");
}

#[test]
fn a_mixed_model_session_is_billed_per_model_not_once_at_the_first_rate() {
    let events = [
        event(RequestKind::Chat, "expensive", 1_000_000, 0),
        event(RequestKind::Chat, "cheap", 1_000_000, 0),
    ];
    let (_dir, _store, _id, report) = seeded("mixed", &events);
    let prices = PriceTable {
        price: vec![price("expensive", 10.0, 10.0), price("cheap", 1.0, 1.0)],
    };
    let lines = cost::report_lines(&report, &events, &prices, "this session");
    let joined = lines.join("\n");
    assert!(joined.contains("expensive: 1.00m in"), "{joined}");
    assert!(joined.contains("cheap: 1.00m in"), "{joined}");
    // $10 + $1, not $20 (double-billed) and not $2 (one rate for everything).
    assert!(joined.contains("$11.00"), "{joined}");
}

#[test]
fn an_unpriced_model_shows_tokens_and_names_the_missing_price() {
    let events = [event(RequestKind::Chat, "mystery", 500, 100)];
    let (_dir, _store, _id, report) = seeded("unpriced", &events);
    let lines = cost::report_lines(&report, &events, &PriceTable::default(), "this session");
    let joined = lines.join("\n");
    // The tokens are exact and must still be shown.
    assert!(joined.contains("500 in"), "{joined}");
    assert!(joined.contains("no price for mystery"), "{joined}");
    assert!(joined.contains(".agents/config.toml"), "{joined}");
}

#[test]
fn the_kind_breakdown_appears_only_when_there_is_more_than_one_kind() {
    let chat_only = [event(RequestKind::Chat, "m", 10, 1)];
    let (_dir, _store, _id, report) = seeded("one-kind", &chat_only);
    let lines = cost::report_lines(&report, &chat_only, &PriceTable::default(), "s");
    assert!(
        !lines.iter().any(|line| line.starts_with("  chat ")),
        "a one-kind report would only repeat its own total: {lines:?}"
    );

    let mixed = [
        event(RequestKind::Chat, "m", 10, 1),
        event(RequestKind::Compact, "m", 9_000, 200),
    ];
    let (_dir2, _store2, _id2, report2) = seeded("two-kinds", &mixed);
    let lines = cost::report_lines(&report2, &mixed, &PriceTable::default(), "s");
    let joined = lines.join("\n");
    assert!(joined.contains("compact"), "{joined}");
    assert!(joined.contains("chat"), "{joined}");
}

#[test]
fn a_sub_cent_cost_is_distinguished_from_a_zero_cost() {
    // "$0.00" for a request that was charged reads as broken accounting.
    assert_eq!(
        cost::price_line(&price("m", 0.0, 0.0)),
        "  m — $0 in / $0 out per 1M tokens"
    );
    assert_eq!(
        cost::price_line(&price("m", 0.003, 0.007)),
        "  m — $0.003 in / $0.007 out per 1M tokens"
    );
    let events = [event(RequestKind::Chat, "m", 1_000, 0)];
    let (_dir, _store, _id, report) = seeded("sub-cent", &events);
    let prices = PriceTable {
        price: vec![price("m", 0.1, 0.1)],
    };
    // 1000 tokens at $0.1/1M is $0.0001, far below a cent.
    let lines = cost::report_lines(&report, &events, &prices, "s");
    assert!(
        lines.iter().any(|line| line.contains("<$0.01")),
        "{lines:?}"
    );
}

#[test]
fn the_price_report_explains_how_to_add_one_when_the_table_is_empty() {
    let lines = cost::price_lines(&PriceTable::default(), &[]);
    let joined = lines.join("\n");
    assert!(joined.contains("No prices configured"), "{joined}");
    assert!(joined.contains("input_per_million"), "{joined}");
    assert!(joined.contains("nowhere"), "{joined}");
}

#[test]
fn the_price_report_names_every_file_it_read() {
    let table = PriceTable {
        price: vec![price("m", 3.0, 15.0)],
    };
    let lines = cost::price_lines(
        &table,
        &[
            "/home/u/.agents/config.toml".to_string(),
            "/repo/.agents/config.toml".to_string(),
        ],
    );
    let joined = lines.join("\n");
    assert!(joined.contains("1 price(s)"), "{joined}");
    assert!(joined.contains("/repo/.agents/config.toml"), "{joined}");
    assert!(joined.contains("/home/u/.agents/config.toml"), "{joined}");
}

#[test]
fn an_unknown_verb_is_a_usage_message_not_a_silent_narrowing() {
    let dir = scratch("unknown-verb");
    let store = store_in(&dir, None);
    // Through the parser, because that is where the message is written: building
    // the variant by hand would only prove the report echoes whatever it was given.
    let Some(commands::Command::Cost(action)) = commands::Command::parse("/cost bogus") else {
        panic!("expected a /cost command");
    };
    let lines =
        cost_report::report(&store, &action, None, &dir.display().to_string(), None).unwrap();
    assert!(
        lines[0].contains("unknown /cost command 'bogus'"),
        "{lines:?}"
    );
    assert!(lines[0].contains("/cost total"), "{lines:?}");
}

#[test]
fn a_broken_config_file_is_reported_beside_the_numbers() {
    // `/cost prices` is exactly where a user looks when the total is wrong, so the
    // answer "the file you just edited is not valid TOML" has to appear there.
    let dir = scratch("broken-config");
    let store = store_in(&dir, Some("[[price]\nmodel = \"x\"\n"));
    let lines = cost_report::report(
        &store,
        &commands::CostAction::Prices,
        None,
        &dir.display().to_string(),
        None,
    )
    .unwrap();
    let joined = lines.join("\n");
    assert!(joined.contains("warning:"), "{joined}");
    assert!(joined.contains("not valid TOML"), "{joined}");
}

#[test]
fn the_report_reads_prices_from_the_project_config() {
    // The end-to-end shape: a config file contributes the price, the store
    // contributes the tokens, and the two meet in the report.
    let dir = scratch("end-to-end");
    let mut store = store_in(
        &dir,
        Some(
            r#"
[[price]]
model = "test-model"
input_per_million = 2.0
output_per_million = 8.0
"#,
        ),
    );
    let session = new_session(&mut store, "test-model");
    store
        .record_usage(&session.id, RequestKind::Chat, "test-model", 1_000_000, 0)
        .unwrap();

    let lines = cost_report::report(
        &store,
        &commands::CostAction::Session,
        Some(&session.id),
        &dir.display().to_string(),
        None,
    )
    .unwrap();
    let joined = lines.join("\n");
    assert!(joined.contains("$2.00"), "{joined}");
}

#[test]
fn only_this_session_is_summed_for_the_session_scope() {
    let dir = scratch("scope");
    let mut store = store_in(&dir, None);
    let mine = new_session(&mut store, "m");
    let other = new_session(&mut store, "m");
    store
        .record_usage(&mine.id, RequestKind::Chat, "m", 1_000, 100)
        .unwrap();
    store
        .record_usage(&other.id, RequestKind::Chat, "m", 9_000, 900)
        .unwrap();

    let session_lines = cost_report::report(
        &store,
        &commands::CostAction::Session,
        Some(&mine.id),
        &dir.display().to_string(),
        None,
    )
    .unwrap();
    let total_lines = cost_report::report(
        &store,
        &commands::CostAction::Total,
        Some(&mine.id),
        &dir.display().to_string(),
        None,
    )
    .unwrap();

    assert!(
        session_lines[0].contains("1 request(s)"),
        "{session_lines:?}"
    );
    assert!(total_lines[0].contains("2 request(s)"), "{total_lines:?}");
    assert!(total_lines[0].contains("this database"), "{total_lines:?}");
}
