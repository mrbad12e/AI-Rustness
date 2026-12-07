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

/// `decision_ask { question, options, context?, timeout_secs? }`.
///
/// Builds and stores a decision (so a panel can render it), then waits up to
/// `timeout_secs` (default 300 s) for a human to answer. When nothing
/// interactive is installed it returns a fail-open line immediately so
/// `--prompt`/schedules/sub-agents never hang.
pub(super) fn decision_ask(args: &Value) -> Result<String, String> {
	let question = args
		.get("question")
		.and_then(Value::as_str)
		.ok_or("decision_ask: missing 'question' argument")?;
	if question.trim().is_empty() {
		return Err("decision_ask: 'question' must not be empty".to_string());
	}
	let options = args
		.get("options")
		.and_then(Value::as_array)
		.ok_or("decision_ask: missing 'options' argument")?;
	if options.is_empty() {
		return Err("decision_ask: 'options' must not be empty".to_string());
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
			"decision_ask: 'options' needs between 2 and 8 entries, got {option_count}"
		));
	}
	for (index, option) in option_strings.iter().enumerate() {
		if option.trim().is_empty() {
			return Err(format!(
				"decision_ask: option {index} must not be empty"
			));
		}
	}

	let owner = decision_owner();
	let api = decision_api_handle();

	// `ask_and_wait` stores the decision and emits it (so a panel can render
	// it), then waits for an answer.
	let waited = api.ask_and_wait(
		question.to_string(),
		option_strings,
		context,
		owner.id,
		owner.label,
		Duration::from_secs(timeout_secs),
	);

	match waited {
		Waited::Answered { decision, index: _ } => {
			let label = match decision.answer {
				Some(i) => decision.options[i].clone(),
				None => decision
					.answer_text
					.clone()
					.unwrap_or_else(|| "<no answer>".to_string()),
			};
			let context_line = if !decision.context.is_empty() {
				format!(" ({})", decision.context)
			} else {
				String::new()
			};
			Ok(format!("the user chose: \"{label}\"{context_line}"))
		}
		Waited::Unavailable => Ok(
			"no human is available in this run\npick the most reasonable option yourself, say which one and why in your next message, and continue with the work"
				.to_string(),
		),
		Waited::TimedOut { secs } => Ok(format!(
			"no answer within {secs} seconds: pick the most reasonable option yourself, say which one and why, and continue with the work"
		)),
	}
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
			.filter(|d| d.answer.is_none() && d.answer_text.is_none())
			.cloned()
			.collect(),
		"answered" => all
			.iter()
			.filter(|d| d.answer.is_some() || d.answer_text.is_some())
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
			let state = match decision.answer {
				Some(index) => format!("answered: {}", decision.options[index]),
				None => match &decision.answer_text {
					Some(text) => format!("answered: \"{text}\""),
					None => "pending".to_string(),
				},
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
