//! `/cost`: what this session (or this database) has spent, in tokens and money.
//!
//! The token half is fact — `store::usage` holds what the provider reported. The
//! money half is arithmetic over a *price table*, and the two are kept separate on
//! purpose: a provider that reports no usage gets a report saying so rather than a
//! confident zero, and a model the table does not cover gets its tokens shown with
//! the price named as unknown rather than guessed.
//!
//! Prices live in the config (see `crate::project`) because they change more often
//! than the harness does and are wrong the moment a provider re-tiers:
//!
//! ```toml
//! [[price]]
//! model = "claude-sonnet-4"
//! input_per_million = 3.0
//! output_per_million = 15.0
//! ```
//!
//! `model` matches the session's model name exactly, then as a unique prefix, then
//! case-insensitively as a substring — the same loosening `/skill` uses, and for
//! the same reason: a dated id (`claude-sonnet-4-20250514`) should find its base
//! price without the user maintaining an entry per snapshot.

use serde::{Deserialize, Serialize};
use store::{UsageEvent, UsageReport};

/// How many tokens a per-million price is quoted against.
const PER_MILLION: f64 = 1_000_000.0;

/// One model's price, per million tokens.
///
/// Per million rather than per token so the numbers in a config file are the ones a
/// provider's pricing page shows; a per-token price is six orders of magnitude away
/// from anything a human can sanity-check by eye.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Price {
    /// The model this applies to. Matched exactly first, then loosely.
    pub model: String,
    pub input_per_million: f64,
    pub output_per_million: f64,
}

impl Price {
    /// The cost of some tokens under this price.
    pub fn cost(&self, input: u64, output: u64) -> f64 {
        (input as f64 / PER_MILLION) * self.input_per_million
            + (output as f64 / PER_MILLION) * self.output_per_million
    }
}

/// The whole table, as the config file spells it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PriceTable {
    #[serde(default)]
    pub price: Vec<Price>,
}

impl PriceTable {
    pub fn is_empty(&self) -> bool {
        self.price.is_empty()
    }

    /// Resolves a price for `model`, or `None` when the table does not cover it.
    ///
    /// The three passes are ordered by how wrong they can be. An exact match cannot
    /// be wrong. A unique prefix is almost certainly the dated variant of the same
    /// model. A substring is accepted only when exactly one entry contains it,
    /// because an ambiguous substring would bill one model at another's rate —
    /// worse than reporting the price as unknown.
    pub fn lookup(&self, model: &str) -> Option<&Price> {
        if model.trim().is_empty() {
            return None;
        }
        if let Some(exact) = self.price.iter().find(|price| price.model == model) {
            return Some(exact);
        }
        let needle = model.to_ascii_lowercase();
        let prefix: Vec<&Price> = self
            .price
            .iter()
            .filter(|price| needle.starts_with(&price.model.to_ascii_lowercase()))
            .collect();
        if let [only] = prefix.as_slice() {
            return Some(only);
        }
        let contains: Vec<&Price> = self
            .price
            .iter()
            .filter(|price| needle.contains(&price.model.to_ascii_lowercase()))
            .collect();
        match contains.as_slice() {
            [only] => Some(only),
            _ => None,
        }
    }
}

/// What `/cost` should do. Parsed in `commands` so both front ends agree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CostScope {
    /// This session's recorded requests.
    #[default]
    Session,
    /// Every request in this database.
    Database,
    /// The price table in effect, and where it came from.
    Prices,
}

/// Render the report for one session or the whole database.
///
/// `events` is passed as well as `report` because money is per *model* while the
/// report groups by kind: billing the whole-session total once per model would
/// double a mixed-model session (a sub-agent on a cheaper model), and attributing
/// it to the first model alone would understate both.
///
/// `scope` names what was summed, because "this session" and "this database" differ
/// by orders of magnitude and a report that does not say which it printed is the
/// one a user quotes wrong.
pub fn report_lines(
    report: &UsageReport,
    events: &[UsageEvent],
    prices: &PriceTable,
    scope: &str,
) -> Vec<String> {
    if report.requests == 0 {
        return vec![
            format!("No token usage recorded for {scope} yet."),
            "  A provider that omits a `usage` object in its replies cannot be counted; \
             an unrecorded request is not a free one."
                .to_string(),
        ];
    }

    let mut lines = vec![format!(
        "Cost for {scope}: {} request(s), {} in, {} out, {} total.",
        report.requests,
        tokens(report.input),
        tokens(report.output),
        tokens(report.total())
    )];

    // Per kind, because compaction and dreaming are input-heavy and easy to
    // overlook: a user surprised by a bill is usually surprised by one of these
    // rather than by their own messages.
    if report.by_kind.len() > 1 {
        for (kind, requests, input, output) in &report.by_kind {
            lines.push(format!(
                "  {:<9} {:>5} request(s) {:>9} in {:>9} out",
                kind.as_str(),
                requests,
                tokens(*input),
                tokens(*output)
            ));
        }
    }

    // One billed line per model, so the total is the sum of the lines above it.
    let mut billed = 0.0;
    let mut unpriced: Vec<String> = Vec::new();
    let mut per_model: Vec<String> = Vec::new();
    for model in &report.models {
        let (_, input, output) = totals_for_model(events, model);
        match prices.lookup(model) {
            Some(price) => {
                let cost = price.cost(input, output);
                billed += cost;
                per_model.push(format!(
                    "  {}: {} in, {} out = {}",
                    model,
                    tokens(input),
                    tokens(output),
                    money(cost)
                ));
            }
            None => unpriced.push(model.clone()),
        }
    }
    let billed_lines = per_model.len();
    lines.extend(per_model);
    if billed_lines > 1 {
        lines.push(format!("  estimated total: {}", money(billed)));
    }
    if !unpriced.is_empty() {
        lines.push(format!(
            "  no price for {}: add a [[price]] entry to .agents/config.toml to see a cost. \
             The token counts above are exact either way.",
            unpriced.join(", ")
        ));
    } else if prices.is_empty() {
        lines.push(
            "  No price table configured. Add [[price]] entries (model, input_per_million, \
             output_per_million) to .agents/config.toml; the token counts need no table."
                .to_string(),
        );
    }
    lines
}

/// One model's `(requests, input, output)` from the raw events.
///
/// Public because it is the only correct way to split a report by model, and a
/// caller that re-derived it would re-introduce the double-billing this function
/// exists to prevent.
pub fn totals_for_model(events: &[UsageEvent], model: &str) -> (u64, u64, u64) {
    let mut requests = 0;
    let mut input = 0;
    let mut output = 0;
    for event in events.iter().filter(|event| event.model == model) {
        requests += 1;
        input += event.input;
        output += event.output;
    }
    (requests, input, output)
}

/// The `/cost prices` report: the table in effect and where it was read from.
pub fn price_lines(prices: &PriceTable, sources: &[String]) -> Vec<String> {
    let mut lines = if prices.is_empty() {
        vec![
            "No prices configured.".to_string(),
            "  Add [[price]] entries to .agents/config.toml (or ~/.agents/config.toml):"
                .to_string(),
            "    [[price]]".to_string(),
            "    model = \"claude-sonnet-4\"".to_string(),
            "    input_per_million = 3.0".to_string(),
            "    output_per_million = 15.0".to_string(),
        ]
    } else {
        let mut lines = vec![format!("{} price(s):", prices.price.len())];
        for price in &prices.price {
            lines.push(price_line(price));
        }
        lines
    };
    if sources.is_empty() {
        lines.push("  Read from: nowhere (no config file found).".to_string());
    } else {
        lines.push(format!("  Read from: {}.", sources.join(", ")));
    }
    lines
}

/// Round a cash amount the way a provider bills it, for display.
///
/// One formatter because three call sites used to round differently, and a total
/// that is not the sum of its parts is the classic cost-report bug. A cost below a
/// cent is reported separately: printing `$0.00` for a request that was charged
/// reads as broken accounting rather than as a small number.
fn money(amount: f64) -> String {
    if amount > 0.0 && amount < 0.01 {
        return "<$0.01".to_string();
    }
    format!("${:.2}", amount)
}

/// One price as a line for `/cost prices`.
///
/// A value that rounds to nothing is printed exactly: two decimals is right for a
/// provider's headline number and wrong for the tiny per-token price a local model
/// has.
pub fn price_line(price: &Price) -> String {
    let detail = |amount: f64| {
        if amount == 0.0 {
            "$0".to_string()
        } else if amount < 0.01 {
            format!("${}", amount)
        } else {
            format!("${:.2}", amount)
        }
    };
    format!(
        "  {} — {} in / {} out per 1M tokens",
        price.model,
        detail(price.input_per_million),
        detail(price.output_per_million)
    )
}

/// A token count in the compact `12.3k` / `1.2m` shape the context gauge uses.
fn tokens(count: u64) -> String {
    match count {
        count if count >= 1_000_000 => format!("{:.2}m", count as f64 / 1_000_000.0),
        count if count >= 1_000 => format!("{:.1}k", count as f64 / 1_000.0),
        count => count.to_string(),
    }
}
