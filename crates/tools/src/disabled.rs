//! Tools a project's config file has switched off.
//!
//! A project that has no business reaching the network should not have to rely on
//! a permission *deny* to say so: a deny is a refusal the model discovers by trying,
//! which costs a request and shows up as an error in the transcript. Removing the
//! tool from the offered list says it once, up front, and the model never asks.
//!
//! Set once at startup from the same config the rest of the binary reads, following
//! the `OnceLock` pattern the knowledge roots use — the `execute_tool` signature
//! stays stable, and one test cannot redirect another mid-run.

use std::sync::OnceLock;

static DISABLED: OnceLock<Vec<String>> = OnceLock::new();

/// Switch off the named tools for the rest of the process.
///
/// Only the first call has an effect. An unknown name is harmless: a tool that does
/// not exist cannot be offered either way, and the config loader already warned
/// about it.
pub fn set_disabled_tools(names: impl IntoIterator<Item = String>) -> bool {
	DISABLED
		.set(names.into_iter().map(|name| name.trim().to_string()).filter(|name| !name.is_empty()).collect())
		.is_ok()
}

/// Whether the config switched this tool off.
pub fn is_tool_disabled(name: &str) -> bool {
	DISABLED
		.get()
		.is_some_and(|names| names.iter().any(|disabled| disabled == name))
}

/// The names in effect, for `/doctor` and a startup warning.
pub fn disabled_tools() -> &'static [String] {
	DISABLED.get().map(Vec::as_slice).unwrap_or(&[])
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_disabled_tool_is_only_disabled_after_it_is_named() {
		// The `OnceLock` takes the first set only, so this test asserts the shape it
		// can observe without racing whatever another test installed.
		assert!(!is_tool_disabled("definitely_not_a_tool"));
		// `disabled_tools` is the same view the setters write, so the two cannot
		// disagree about what the process believes.
		for name in disabled_tools() {
			assert!(is_tool_disabled(name), "{name} is listed but not disabled");
		}
	}
}