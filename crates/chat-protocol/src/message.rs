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

/// One part of a multimodal message.
///
/// Only the two kinds an OpenAI-compatible provider accepts on a *user* message
/// are modelled. A tool result stays a string: no provider in this harness's
/// supported set reliably accepts an image inside `role: "tool"`, and the turn
/// runner appends an image as a user part instead (`docs/images.md`).
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentPart {
    Text { text: String },
    ImageUrl { image_url: ImageUrl },
}

impl ContentPart {
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text { text: text.into() }
    }

    /// A `data:` URL, which is the only form that needs no provider-hosted file
    /// and survives a resumed session without a second request.
    pub fn image(mime: &str, bytes: &[u8]) -> Self {
        use base64::Engine;
        let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
        Self::ImageUrl {
            image_url: ImageUrl {
                url: format!("data:{mime};base64,{encoded}"),
            },
        }
    }

    pub fn is_image(&self) -> bool {
        matches!(self, Self::ImageUrl { .. })
    }
}

/// The `image_url` object of an image part.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ImageUrl {
    pub url: String,
}

/// One API-shaped message.
///
/// The optional fields stay separate rather than becoming an enum because the
/// wire shape is the contract: a `tool` row carries `tool_call_id` and no
/// `tool_calls`, an assistant row that asked for tools carries `tool_calls` and
/// no `tool_call_id`, and a provider may send a role this harness does not model.
///
/// `content` is the *text* the message says — the caption for an image message —
/// and `parts` carries the images. Two fields rather than an enum so that every
/// existing reader (`content.as_deref()`, the transcript, `/rewind` previews) keeps
/// working unchanged, and so a message with no images is exactly what it was.
#[derive(Clone, Debug)]
pub struct ChatMessage {
    pub role: Role,
    pub content: Option<String>,
    /// Image parts, empty for an ordinary text message. Never serialized as a
    /// field of its own: [`Serialize`] folds them into `content`.
    pub parts: Vec<ContentPart>,
    pub tool_call_id: Option<String>,
    pub tool_calls: Option<Vec<ToolCall>>,
}

/// Serialized by hand for one reason: a text-only message must stay
/// `"content": "…"` (byte-identical to the old derive, which matters for every
/// provider and for the request cache), while a message with images must become
/// the parts array the API expects. `parts` is never a JSON key of its own.
impl Serialize for ChatMessage {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("role", &self.role)?;
        if self.parts.is_empty() {
            if let Some(content) = &self.content {
                map.serialize_entry("content", content)?;
            }
        } else {
            let mut parts = Vec::with_capacity(self.parts.len() + 1);
            if let Some(text) = self.content.as_ref().filter(|text| !text.is_empty()) {
                parts.push(ContentPart::text(text));
            }
            parts.extend(self.parts.iter().cloned());
            map.serialize_entry("content", &parts)?;
        }
        if let Some(tool_call_id) = &self.tool_call_id {
            map.serialize_entry("tool_call_id", tool_call_id)?;
        }
        if let Some(tool_calls) = &self.tool_calls {
            map.serialize_entry("tool_calls", tool_calls)?;
        }
        map.end()
    }
}

impl ChatMessage {
    /// A message with nothing but a role and its content.
    pub fn new(role: impl Into<Role>, content: impl Into<String>) -> Self {
        Self {
            role: role.into(),
            content: Some(content.into()),
            parts: Vec::new(),
            tool_call_id: None,
            tool_calls: None,
        }
    }

    /// A user message carrying one image, with a caption in `content`.
    ///
    /// The caption is what the transcript shows, what `/rewind` previews and what
    /// FTS indexes; the bytes travel in `parts` and are never stored in the text
    /// column.
    pub fn with_image(
        role: impl Into<Role>,
        caption: impl Into<String>,
        mime: &str,
        bytes: &[u8],
    ) -> Self {
        Self {
            role: role.into(),
            content: Some(caption.into()),
            parts: vec![ContentPart::image(mime, bytes)],
            tool_call_id: None,
            tool_calls: None,
        }
    }

    /// Appends one image after any existing parts, so a caller attaching several
    /// does not need the part type.
    pub fn push_image(&mut self, mime: &str, bytes: &[u8]) {
        self.parts.push(ContentPart::image(mime, bytes));
    }

    /// Whether this message carries image parts.
    pub fn has_images(&self) -> bool {
        self.parts.iter().any(ContentPart::is_image)
    }

    /// A tool result, keyed to the call it answers.
    pub fn tool_result(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: Role::TOOL,
            content: Some(content.into()),
            parts: Vec::new(),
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
            parts: Vec::new(),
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
