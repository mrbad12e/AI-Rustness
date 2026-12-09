//! One API-shaped message: a role, optional content, and the tool activity that
//! belongs to it.

use std::borrow::Cow;

use serde::{Deserialize, Serialize};

/// Who a message is from.
///
/// The wire spelling is the contract, so it lives here once instead of as a
/// string literal at every construction site. It serializes as the bare string
/// the API expects and deserializes from anything — a role this harness does not
/// know is kept verbatim rather than rejected, because a provider may add one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Role(Cow<'static, str>);

impl Role {
    /// The four roles the API spells for this harness.
    ///
    /// Built by a `const fn` so they can be `const` items rather than runtime
    /// allocations, which is what lets a role name live beside the field it fills.
    pub const SYSTEM: Role = Role::named("system");
    pub const USER: Role = Role::named("user");
    pub const ASSISTANT: Role = Role::named("assistant");
    pub const TOOL: Role = Role::named("tool");

    const fn named(name: &'static str) -> Self {
        Self(Cow::Borrowed(name))
    }

    /// The role as the API spells it.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for Role {
    fn default() -> Self {
        Self::USER
    }
}

impl Serialize for Role {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Role {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self(Cow::Owned(String::deserialize(deserializer)?)))
    }
}

/// A literal or an owned string both build a role, so a call site never writes
/// `"assistant".to_string()` into the field.
impl From<&str> for Role {
    fn from(value: &str) -> Self {
        Self(Cow::Owned(value.to_string()))
    }
}

impl From<String> for Role {
    fn from(value: String) -> Self {
        Self(Cow::Owned(value))
    }
}

impl From<Role> for String {
    fn from(value: Role) -> Self {
        value.0.into_owned()
    }
}

/// One API-shaped message.
///
/// The three optional fields stay separate rather than becoming an enum because
/// the wire shape is the contract: a `tool` row carries `tool_call_id` and no
/// `tool_calls`, an assistant row that asked for tools carries `tool_calls` and
/// no `tool_call_id`, and a provider may send a role this harness does not model.
#[derive(Serialize, Clone, Debug)]
pub struct ChatMessage {
    pub role: Role,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
}

impl ChatMessage {
    /// A message with nothing but a role and its content.
    pub fn new(role: impl Into<Role>, content: impl Into<String>) -> Self {
        Self {
            role: role.into(),
            content: Some(content.into()),
            tool_call_id: None,
            tool_calls: None,
        }
    }

    /// A tool result, keyed to the call it answers.
    pub fn tool_result(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: Role::TOOL,
            content: Some(content.into()),
            tool_call_id: Some(tool_call_id.into()),
            tool_calls: None,
        }
    }

    /// The reply as the model sent it, its tool calls carried only when there are
    /// any — an empty `tool_calls` array is not the same thing as none.
    pub fn from_response(role: Role, content: Option<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            role,
            content,
            tool_call_id: None,
            tool_calls: (!tool_calls.is_empty()).then_some(tool_calls),
        }
    }

    /// The role as the API spells it, for the `match`es that render one message.
    pub fn role(&self) -> &str {
        self.role.as_str()
    }

    pub fn is_system(&self) -> bool {
        self.role == Role::SYSTEM
    }

    pub fn is_user(&self) -> bool {
        self.role == Role::USER
    }

    pub fn is_assistant(&self) -> bool {
        self.role == Role::ASSISTANT
    }

    pub fn is_tool(&self) -> bool {
        self.role == Role::TOOL
    }

    /// Whether the model asked for tools in this message.
    pub fn has_tool_calls(&self) -> bool {
        self.tool_calls
            .as_ref()
            .is_some_and(|calls| !calls.is_empty())
    }
}

/// One call the model asked for.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub type_field: String,
    pub function: FunctionCall,
}

impl ToolCall {
    /// A call of the only type this harness speaks: a native function call.
    pub fn function(
        id: impl Into<String>,
        name: impl Into<String>,
        arguments: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            type_field: "function".to_string(),
            function: FunctionCall {
                name: name.into(),
                arguments: arguments.into(),
            },
        }
    }
}

/// The name and the raw JSON arguments of one call.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct FunctionCall {
    pub name: String,
    pub arguments: String,
}

/// Whether extended thinking is on for this request.
#[derive(Serialize)]
pub struct ThinkingKwargs {
    pub thinking: bool,
}

impl ThinkingKwargs {
    pub fn new(thinking: bool) -> Self {
        Self { thinking }
    }
}
