//! TODO data model and the `TodoStore` abstraction.

use std::fmt;
use std::time::SystemTime;

use anyhow::Result;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use uuid::Uuid;

/// A stable identifier for a TODO item. Zero-cost copyable and cheap to clone.
///
/// Serialized as the UUID string so it survives JSON round-trips without
/// depending on `uuid`'s `serde` feature.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TodoId(Uuid);

impl TodoId {
    pub(crate) fn new() -> Self {
        Self(Uuid::now_v7())
    }

    /// Parse a full UUID string, as produced by `Display`.
    pub fn parse(s: &str) -> Result<Self> {
        Ok(Self(Uuid::parse_str(s)?))
    }

    /// Render a compact, stable handle for this id.
    ///
    /// UUIDv7 puts the 48-bit millisecond timestamp first, so the leading hex
    /// characters of two TODOs created in the same millisecond are identical:
    /// slicing the front gave every item added in one burst the same handle,
    /// which made `todo_toggle` unusable ("ambiguous") right after a batch of
    /// `todo_add`s. The trailing bits (`rand_b`) are the per-id random field, so
    /// slice from the end instead. Sixteen hex chars keep ~64 bits of entropy,
    /// which is far more than a task list can collide on.
    pub fn short(&self) -> String {
        let s = self.0.to_string();
        let compact: String = s.chars().filter(|c| *c != '-').collect();
        compact[compact.len() - 16..].to_string()
    }
}

impl fmt::Display for TodoId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl Serialize for TodoId {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.0.to_string())
    }
}

impl<'de> Deserialize<'de> for TodoId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        let uuid = Uuid::parse_str(&s).map_err(serde::de::Error::custom)?;
        Ok(Self(uuid))
    }
}

/// A single TODO item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Todo {
    pub id: TodoId,
    pub title: String,
    pub completed: bool,
    pub created_at: String,
    /// Stable owner id: the session whose tool call created the item. Empty for
    /// a legacy or directly-constructed item.
    ///
    /// The id, rather than a display name, is what isolates one session's plan
    /// from another's: two sessions started from the same persona still get
    /// different lists, and `/new` cannot inherit the previous plan.
    #[serde(default)]
    pub owner: String,
    /// Human-readable companion to [`Todo::owner`], e.g. `leader` or the agent
    /// name. Display only; tools scope on `owner` so two same-named agents never
    /// collide.
    #[serde(default)]
    pub owner_label: String,
}

impl Todo {
    pub fn new(title: String) -> Self {
        Self::owned(title, "", "")
    }

    pub fn owned(title: String, owner: impl Into<String>, owner_label: impl Into<String>) -> Self {
        Self {
            id: TodoId::new(),
            title,
            completed: false,
            created_at: now_rfc3339(),
            owner: owner.into(),
            owner_label: owner_label.into(),
        }
    }
}

/// Payload for creating a new TODO.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewTodo {
    pub title: String,
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub owner_label: String,
}

impl NewTodo {
    pub fn new(title: String) -> Self {
        Self::owned(title, "", "")
    }

    pub fn owned(title: String, owner: impl Into<String>, owner_label: impl Into<String>) -> Self {
        Self {
            title,
            owner: owner.into(),
            owner_label: owner_label.into(),
        }
    }
}

/// Filter for listing TODOs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TodoFilter {
    #[default]
    All,
    Active,
    Completed,
}

/// Statistics about the current TODO list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TodoStats {
    pub total: usize,
    pub active: usize,
    pub completed: usize,
}

/// Abstraction over a TODO persistence backend.
///
/// Implementations are free to store TODOs however they wish (in memory,
/// SQLite, JSON files, etc.). All methods return `anyhow::Result`.
pub trait TodoStore: Send + Sync {
    /// Add a new TODO and return it with its assigned id and timestamps.
    fn add(&self, new: NewTodo) -> Result<Todo>;

    /// Mark a TODO as completed or active. Errors if the id does not exist.
    fn toggle(&self, id: TodoId, completed: bool) -> Result<Todo>;

    /// Rename a TODO. Errors if the id does not exist or the title is empty.
    fn rename(&self, id: TodoId, title: String) -> Result<Todo>;

    /// Remove a TODO. Errors if the id does not exist.
    fn remove(&self, id: TodoId) -> Result<()>;

    /// Return the TODO with the given id, or an error if it does not exist.
    fn get(&self, id: TodoId) -> Result<Todo>;

    /// Return all TODOs matching `filter`, newest first.
    fn list(&self, filter: TodoFilter) -> Vec<Todo>;

    /// Return aggregate counts.
    fn stats(&self) -> TodoStats;

    /// Remove every TODO, for a new session in the same process.
    fn clear(&self);
}

fn now_rfc3339() -> String {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| {
            let secs = d.as_secs();
            let nanos = d.subsec_nanos();
            // Render as RFC 3339 without pulling in a datetime crate.
            let dt = utc_datetime(secs);
            format!("{}.{:09}Z", dt, nanos)
        })
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_string())
}

fn utc_datetime(secs: u64) -> String {
    let days = secs / 86_400;
    let sec_of_day = secs % 86_400;
    let hour = sec_of_day / 3600;
    let minute = (sec_of_day % 3600) / 60;
    let second = sec_of_day % 60;

    // Days since 1970-01-01 -> civil date (Howard Hinnant's algorithm).
    // `days` is u64 so `z` is always non-negative; the `if` is kept for clarity
    // but the compiler can prove the positive branch.
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };

    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        y, m, d, hour, minute, second
    )
}

impl fmt::Display for Todo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let box_char = if self.completed { "☑" } else { "☐" };
        write!(f, "{} [{}] {}", box_char, self.id.short(), self.title)
    }
}
