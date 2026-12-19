use super::*;

/// The tools a project's config switched off, held process-wide for the run.
///
/// Removing a tool says "no network here" once, up front; a permission *deny*
/// makes the model discover it by trying, at the cost of a request and an error
/// row in the transcript.
struct DisabledTools(Vec<String>);

impl DisabledTools {
    fn contains(&self, name: &str) -> bool {
        self.0.iter().any(|disabled| disabled == name)
    }

    /// The names as configured, trimmed and emptied ones dropped. An unknown
    /// name is harmless: the config loader already warned about it.
    fn new(names: impl IntoIterator<Item = String>) -> Self {
        Self(
            names
                .into_iter()
                .map(|name| name.trim().to_string())
                .filter(|name| !name.is_empty())
                .collect(),
        )
    }
}

static DISABLED: OnceLock<DisabledTools> = OnceLock::new();

/// Switch off the named tools for the rest of the process. Only the first call
/// has an effect, following the `OnceLock` pattern the knowledge roots use: the
/// `execute_tool` signature stays stable and one test cannot redirect another.
pub fn set_disabled_tools(names: impl IntoIterator<Item = String>) -> bool {
    DISABLED.set(DisabledTools::new(names)).is_ok()
}

/// Whether the config switched this tool off.
pub fn is_tool_disabled(name: &str) -> bool {
    DISABLED
        .get()
        .is_some_and(|disabled| disabled.contains(name))
}

/// The names in effect, for `/doctor` and a startup warning.
pub fn disabled_tools() -> &'static [String] {
    DISABLED
        .get()
        .map(|disabled| &disabled.0[..])
        .unwrap_or(&[])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_disabled_tool_is_only_disabled_after_it_is_named() {
        // The `OnceLock` takes the first set only, so this asserts the shape it can
        // observe without racing whatever another test installed.
        assert!(!is_tool_disabled("definitely_not_a_tool"));
        // The two views are written from one value, so they cannot disagree.
        for name in disabled_tools() {
            assert!(is_tool_disabled(name), "{name} is listed but not disabled");
        }
    }
}
