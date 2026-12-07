use super::*;

use std::cell::RefCell;
use std::time::Duration;

/// Which session a `decision_*` call belongs to.
///
/// Set by `chat::run_turn` around each blocking tool call, the same way the todo
/// owner is. One set of pending decisions is not shared between the leader and
/// its sub-agents: the leader's fork and an explorer's checklist are different
/// work, and mixing them let any session answer another's decision by id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct DecisionOwner {
	/// Session id. Empty means "no scope", which keeps direct/test calls on the
	/// historical global list.
	id: String,
	/// Display label (`leader`, the agent name). Never used for matching.
	label: String,
}

thread_local! {
	/// The owner of the `decision_*` calls on this thread. `None` outside a turn.
	static DECISION_OWNER: RefCell<Option<DecisionOwner>> = const { RefCell::new(None) };
}

/// Run `body` with `decision_*` tools scoped to `owner` (a session id) and
/// `label`.
///
/// `None` restores the unscoped, process-wide behaviour, so a direct caller and
/// the tests keep working without inventing a session.
pub fn with_decision_owner<R>(
	owner: Option<&str>,
	label: Option<&str>,
	body: impl FnOnce() -> R,
) -> R {
	struct Reset(Option<DecisionOwner>);
	impl Drop for Reset {
		fn drop(&mut self) {
			DECISION_OWNER.with(|cell| *cell.borrow_mut() = self.0.take());
		}
	}

	let previous = DECISION_OWNER.with(|cell| cell.borrow().clone());
	let next = owner.map(|id| DecisionOwner {
		id: id.to_string(),
		label: label.unwrap_or("").to_string(),
	});
	DECISION_OWNER.with(|cell| *cell.borrow_mut() = next);
	let _reset = Reset(previous);
	body()
}

fn decision_owner() -> DecisionOwner {
	DECISION_OWNER
		.with(|cell| cell.borrow().clone())
		.unwrap_or_default()
}

/// The owner filter a call should use: `None` when there is no scope, so callers
/// outside a turn (and the tool tests) still see every decision.
fn scope_of(owner: &DecisionOwner) -> Option<&str> {
	if owner.id.is_empty() {
		None
	} else {
		Some(owner.id.as_str())
	}
}

/// The process-wide decision list shared by the `decision_*` tools and the TUI
/// panel.
///
/// Both sides resolve the same instance, so a decision the user sees in the TUI
/// is the decision these tools mutate. Each decision carries an owner (the
/// session id of the turn that created it), and the tools below only ever see
/// the caller's own owner.
pub(super) fn decision_api_handle() -> &'static DecisionApi {
	decision_api()
}

/// Default wait for a human answer: five minutes, matching `APPROVAL_TIMEOUT`.
const DEFAULT_WAIT_SECS: u64 = 300;

/// The arguments both ask tools share, already validated.
struct AskArgs {
	question: String,
	options: Vec<String>,
	context: String,
	timeout_secs: u64,
}

/// Parses and validates the `{ question, options, context?, timeout_secs? }`
/// arguments. `tool` names the caller in every error so a model that mixed up
/// the two tools gets told which one refused.
///
/// One parser for both tools: `multiple_ask` differing on limits or on what
/// counts as an empty option would be a bug the user finds in the UI, not the
/// tool call.
fn parse_ask_args(args: &Value, tool: &str) -> Result<AskArgs, String> {
	let question = args
		.get("question")
		.and_then(Value::as_str)
		.ok_or_else(|| format!("{tool}: missing 'question' argument"))?;
	if question.trim().is_empty() {
		return Err(format!("{tool}: 'question' must not be empty"));
	}
	let options = args
		.get("options")
		.and_then(Value::as_array)
		.ok_or_else(|| format!("{tool}: missing 'options' argument"))?;
	if options.is_empty() {
		return Err(format!("{tool}: 'options' must not be empty"));
	}
	let context = args
		.get("context")
		.and_then(Value::as_str)
		.unwrap_or("")
		.to_string();
	let timeout_secs = args
		.get("timeout_secs")
		.and_then(|v| v.as_u64())
		.filter(|&n| n > 0)
		.map(|n| n.min(3600))
		.unwrap_or(DEFAULT_WAIT_SECS);

	let option_strings: Vec<String> = options
		.iter()
		.filter_map(|o| o.as_str().map(String::from))
		.collect();

	// Validate up front so a rejected decision never gets stored and the tool
	// surfaces the error instead of `ask_and_wait`'s fail-open `Unavailable`.
	// (The empty-question case is already refused above; the store checks the
	// same limits again so a direct `DecisionApi` caller cannot bypass them.)
	let option_count = option_strings.len();
	if option_count < 2 || option_count > 8 {
		return Err(format!(
			"{tool}: 'options' needs between 2 and 8 entries, got {option_count}"
		));
	}
	for (index, option) in option_strings.iter().enumerate() {
		if option.trim().is_empty() {
			return Err(format!("{tool}: option {index} must not be empty"));
		}
	}

	Ok(AskArgs {
		question: question.to_string(),
		options: option_strings,
		context,
		timeout_secs,
	})
}

/// Runs the ask-and-wait flow and renders the result as the tool's text.
///
/// Shared so both tools report an answer the same way: a set answer must read
/// as "the user chose: \"a\", \"b\"", not as whichever option happened to be
/// first.
fn wait_for_ask(parsed: AskArgs, multiple: bool) -> String {
	let owner = decision_owner();
	let api = decision_api_handle();

	// `ask_and_wait_multi` stores the decision and emits it (so a panel can
	// render it), then waits for an answer.
	let waited = api.ask_and_wait_multi(
		parsed.question,
		parsed.options,
		parsed.context.clone(),
		owner.id,
		owner.label,
		Duration::from_secs(parsed.timeout_secs),
		multiple,
	);

	let context_line = if parsed.context.is_empty() {
		String::new()
	} else {
		format!(" ({})", parsed.context)
	};
	match waited {
		Waited::Answered { decision, .. } => {
			// Read the decision, never the `index` field: a set answer carries its
			// indices in `answers` and a typed answer in `answer_text`, and only
			// these three branches cover every form.
			let mut choices: Vec<String> = Vec::new();
			if let Some(index) = decision.answer {
				if let Some(option) = decision.options.get(index) {
					choices.push(format!("\"{option}\""));
				}
			}
			for index in &decision.answers {
				if let Some(option) = decision.options.get(*index) {
					choices.push(format!("\"{option}\""));
				}
			}
			if let Some(text) = &decision.answer_text {
				choices.push(format!("\"{text}\""));
			}
			if choices.is_empty() {
				choices.push("<no answer>".to_string());
			}
			// Name the count only when it is a real subset: "2 of 5" tells the
			// model the rest were left unticked, which "2" alone does not.
			let count = if decision.answers.len() > 1 {
				format!(
					" ({} of {})",
					decision.answers.len(),
					decision.options.len()
				)
			} else {
				String::new()
			};
			format!(
				"the user chose: {}{count}{context_line}",
				choices.join(", ")
			)
		}
		Waited::Unavailable => "no human is available in this run\npick the most reasonable option yourself, say which one and why in your next message, and continue with the work"
			.to_string(),
		Waited::TimedOut { secs } => format!(
			"no answer within {secs} seconds: pick the most reasonable option yourself, say which one and why, and continue with the work"
		),
	}
}

/// `decision_ask { question, options, context?, timeout_secs? }`.
///
/// Builds and stores a decision (so a panel can render it), then waits up to
/// `timeout_secs` (default 300 s) for a human to answer. When nothing
/// interactive is installed it returns a fail-open line immediately so
/// `--prompt`/schedules/sub-agents never hang.
pub(super) fn decision_ask(args: &Value) -> Result<String, String> {
	let parsed = parse_ask_args(args, "decision_ask")?;
	Ok(wait_for_ask(parsed, false))
}

/// `multiple_ask { question, options, context?, timeout_secs? }`.
///
/// The checkpoint form of `decision_ask`: the user ticks any number of the
/// options with Space and submits the set with Enter. A separate tool rather
/// than a flag on `decision_ask` because the interaction differs — checkboxes
/// need Space, and Enter cannot mean "pick this row" and "submit the ticks" at
/// the same time.
///
/// A typed answer is exclusive: typing anything clears the ticks, and Enter
/// then submits either the ticks or the text, never both. A partially ticked
/// question plus a paragraph of free text has no unambiguous meaning for the
/// model reading it back.
pub(super) fn multiple_ask(args: &Value) -> Result<String, String> {
	let parsed = parse_ask_args(args, "multiple_ask")?;
	Ok(wait_for_ask(parsed, true))
}

/// `decision_list { filter?: "pending" | "answered" | "all" }`.
pub(super) fn decision_list(args: &Value) -> Result<String, String> {
	let filter = match args.get("filter").and_then(Value::as_str).unwrap_or("pending") {
		"pending" => "pending",
		"answered" => "answered",
		"all" => "all",
		other => {
			return Err(format!(
				"decision_list: unknown filter '{other}' (use pending, answered, or all)"
			));
		}
	};
	let owner = decision_owner();
	let scope = scope_of(&owner);
	let api = decision_api_handle();

	let all = api.list_for(scope);
	let decisions = match filter {
		"pending" => all
			.iter()
			.filter(|d| !d.is_answered())
			.cloned()
			.collect(),
		"answered" => all
			.iter()
			.filter(|d| d.is_answered())
			.cloned()
			.collect(),
		_ => all,
	};

	let mut output = String::new();
	if !owner.label.is_empty() {
		output.push_str(&format!("owner: {}\n", owner.label));
	}
	if decisions.is_empty() {
		output.push_str(match filter {
			"pending" => "No pending decisions.\n",
			"answered" => "No answered decisions.\n",
			_ => "No decisions.\n",
		});
	} else {
		for decision in &decisions {
			let state = match decision.answer_label() {
				Some(label) if decision.answer.is_some() => format!("answered: {label}"),
				Some(label) => format!("answered: \"{label}\""),
				None => "pending".to_string(),
			};
			output.push_str(&format!(
				"{} [{}] {}\n",
				decision.id.short(),
				state,
				decision.question
			));
		}
	}
	let stats = api.stats_for(scope);
	output.push_str(&format!(
		"showing {filter} ({}/{}); list totals: {} total, {} pending, {} answered\n",
		decisions.len(),
		stats.total,
		stats.total,
		stats.pending,
		stats.answered
	));
	Ok(output)
}
