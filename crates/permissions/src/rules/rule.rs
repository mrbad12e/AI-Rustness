use super::*;

/// What a rule says about a matching action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Deny,
    Ask,
}

impl Decision {
    /// The verdict this decision produces.
    pub fn verdict(self) -> Verdict {
        match self {
            Decision::Allow => Verdict::Allowed,
            Decision::Deny => Verdict::Denied,
            Decision::Ask => Verdict::Ask,
        }
    }
}

/// A single permission rule: an action kind, a glob pattern, and a decision.
///
/// Stored JSON keeps the historical `{"kind", "pattern", "allow": true|false}`
/// shape; `"allow": "ask"` adds the third decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub kind: ActionKind,
    pub pattern: String,
    pub decision: Decision,
}

impl Rule {
    /// Builds a rule from its parts.
    pub fn new(kind: ActionKind, pattern: impl Into<String>, decision: Decision) -> Self {
        Self {
            kind,
            pattern: pattern.into(),
            decision,
        }
    }

    /// Returns true when this rule grants access.
    pub fn is_allow(&self) -> bool {
        self.decision == Decision::Allow
    }

    /// Allow matching reads.
    pub fn allow_read(pattern: impl Into<String>) -> Self {
        Self::new(ActionKind::ReadFile, pattern, Decision::Allow)
    }

    /// Deny matching reads.
    pub fn deny_read(pattern: impl Into<String>) -> Self {
        Self::new(ActionKind::ReadFile, pattern, Decision::Deny)
    }

    /// Ask before matching reads.
    pub fn ask_read(pattern: impl Into<String>) -> Self {
        Self::new(ActionKind::ReadFile, pattern, Decision::Ask)
    }

    /// Allow matching writes.
    pub fn allow_write(pattern: impl Into<String>) -> Self {
        Self::new(ActionKind::WriteFile, pattern, Decision::Allow)
    }

    /// Deny matching writes.
    pub fn deny_write(pattern: impl Into<String>) -> Self {
        Self::new(ActionKind::WriteFile, pattern, Decision::Deny)
    }

    /// Ask before matching writes.
    pub fn ask_write(pattern: impl Into<String>) -> Self {
        Self::new(ActionKind::WriteFile, pattern, Decision::Ask)
    }

    /// Allow matching commands.
    pub fn allow_command(pattern: impl Into<String>) -> Self {
        Self::new(ActionKind::RunCommand, pattern, Decision::Allow)
    }

    /// Deny matching commands.
    pub fn deny_command(pattern: impl Into<String>) -> Self {
        Self::new(ActionKind::RunCommand, pattern, Decision::Deny)
    }

    /// Ask before matching commands.
    pub fn ask_command(pattern: impl Into<String>) -> Self {
        Self::new(ActionKind::RunCommand, pattern, Decision::Ask)
    }

    /// Allow matching network requests.
    pub fn allow_network(pattern: impl Into<String>) -> Self {
        Self::new(ActionKind::Network, pattern, Decision::Allow)
    }

    /// Deny matching network requests.
    pub fn deny_network(pattern: impl Into<String>) -> Self {
        Self::new(ActionKind::Network, pattern, Decision::Deny)
    }

    /// Ask before matching network requests.
    pub fn ask_network(pattern: impl Into<String>) -> Self {
        Self::new(ActionKind::Network, pattern, Decision::Ask)
    }

    /// Allow a named tool.
    pub fn allow_tool(pattern: impl Into<String>) -> Self {
        Self::new(ActionKind::Tool, pattern, Decision::Allow)
    }

    /// Deny a named tool.
    pub fn deny_tool(pattern: impl Into<String>) -> Self {
        Self::new(ActionKind::Tool, pattern, Decision::Deny)
    }

    /// Ask before a named tool.
    pub fn ask_tool(pattern: impl Into<String>) -> Self {
        Self::new(ActionKind::Tool, pattern, Decision::Ask)
    }

    /// Build an allow rule that repeats the exact action, used for an
    /// "allow in this session" grant.
    pub fn allow_action(action: &Action) -> Self {
        Self::new(action.kind.clone(), action.target.clone(), Decision::Allow)
    }

    /// Returns true if this rule's kind and glob pattern match `action`.
    pub fn matches(&self, action: &Action) -> bool {
        self.kind == action.kind && glob_matches(&self.pattern, &action.target)
    }
}

impl Serialize for Rule {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Repr<'a> {
            kind: &'a ActionKind,
            pattern: &'a str,
            allow: AllowValue<'a>,
        }
        #[derive(Serialize)]
        #[serde(untagged)]
        enum AllowValue<'a> {
            Bool(bool),
            Word(&'a str),
        }

        let allow = match self.decision {
            Decision::Allow => AllowValue::Bool(true),
            Decision::Deny => AllowValue::Bool(false),
            Decision::Ask => AllowValue::Word("ask"),
        };
        Repr {
            kind: &self.kind,
            pattern: &self.pattern,
            allow,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Rule {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Repr {
            kind: ActionKind,
            pattern: String,
            allow: AllowValue,
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum AllowValue {
            Bool(bool),
            Word(String),
        }

        let repr = Repr::deserialize(deserializer)?;
        let decision = match repr.allow {
            AllowValue::Bool(true) => Decision::Allow,
            AllowValue::Bool(false) => Decision::Deny,
            AllowValue::Word(word) if word.eq_ignore_ascii_case("ask") => Decision::Ask,
            AllowValue::Word(word) => {
                return Err(serde::de::Error::custom(format!(
                    "permission rule 'allow' must be true, false, or \"ask\", got {word:?}"
                )));
            }
        };
        Ok(Self {
            kind: repr.kind,
            pattern: repr.pattern,
            decision,
        })
    }
}
