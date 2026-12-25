//! Per-project defaults: `.agents/config.toml` (project) and `~/.agents/config.toml`
//! (global).
//!
//! Credentials are *not* here. They stay in `~/.agents/credential/config.json`,
//! because that is the one directory the sandbox masks: a `bash` or `python3`
//! command can read anything the harness can, and an API key in a file this loader
//! reads for prices would be one `cat` away. Splitting them is also what makes this
//! file safe to commit and diff.
//!
//! ## Precedence
//!
//! Command-line flags beat the project file, which beats the global file, which
//! beats the built-in default. That ordering is the only one that lets a flag
//! override a committed setting for one run, and the only one where a project can
//! express an opinion without editing the user's global file.
//!
//! ## What a file may not do
//!
//! `retry_attempts` and the timeouts are **clamped by the same `SessionOptions`
//! methods** the flags go through, so a config file cannot widen them past
//! `MAX_RETRY_ATTEMPTS` and cannot set zero attempts ("never send a request"). A
//! config file is a stored instruction; it must not be more capable than the
//! command line.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::cost::PriceTable;

/// The file's name, inside `.agents` — in the project and, with a different
/// `.agents`, globally.
pub const CONFIG_FILE: &str = "config.toml";

/// Everything a config file can set.
///
/// Every field is optional and every absent field means "no opinion", so one file
/// overrides only what it names: a project that sets `model` does not silently
/// reset the user's thinking or streaming preference. `deny_unknown_fields` is
/// deliberately **off**, so a setting written for a newer binary is ignored rather
/// than turning every session in that project into an error.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProjectConfig {
    /// Preferred model for a *new* session, and for a resume of a session that
    /// used it. A resume keeps its own model unless that model is no longer the
    /// preferred one — see `apply_to_new_session`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Preferred provider name, as `~/.agents/credential/config.json` spells it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Extended thinking for a new session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<bool>,
    /// Optional reasoning level for new sessions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<chat_protocol::ThinkingEffort>,
    /// Stream responses.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream: Option<bool>,
    /// `auto` (the default) or `required`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<String>,
    /// Attempts per model request; clamped by `SessionOptions` like the flags.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_attempts: Option<usize>,
    /// Longest honoured `Retry-After`, in seconds; `0` means "no clamp".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_max_wait_secs: Option<u64>,
    /// How long one attempt may stay silent, in seconds; `0` disables the bound.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_timeout_secs: Option<u64>,
    /// Tools this project never offers the model. Names are the built-in
    /// snake_case names; an unknown name is reported, not fatal.
    ///
    /// A *list*, not a map, because the useful form is "this project has no network
    /// tools" rather than a per-tool boolean. It can only ever remove a tool: see
    /// [`ProjectConfig::apply_to_tools`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_tools: Vec<String>,
    /// Context-compaction thresholds, as percentages of the provider's window.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compaction: Option<CompactionSetting>,
    /// Price table for `/cost`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub price: Vec<crate::cost::Price>,
    /// Extra or overriding permission rules, first-match-wins like the session's
    /// own. Empty means "no opinion".
    ///
    /// Project rules are prepended, so a project's `deny` cannot be swallowed by a
    /// later inherited allow — the ordering bug a first-match-wins policy invites.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub permission: Vec<PermissionRule>,
    /// Context windows for models whose provider does not report one.
    ///
    /// The consequence of a missing window is a compaction that never fires, and
    /// providers disagree about whether `/models` includes a limit, so this is the
    /// escape hatch.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_window: Vec<ContextWindowSetting>,
    /// The `User-Agent` this project's requests present to the provider.
    ///
    /// `reqwest` sends none by default, and some gateways refuse a request that
    /// does not carry a *recognised* one (`403 client_not_allowed`, naming the
    /// clients they admit) — the identity, not the key, is what is being gated.
    /// Omitted means the harness's own name; `HARNESS_USER_AGENT` overrides this
    /// for a single run. See `chat::http`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_agent: Option<String>,
    /// Cache TTL for identical non-streaming requests, in seconds.
    ///
    /// When set to a positive value, repeated requests with the same model,
    /// messages, and options (such as `/compact` on unchanged history, or
    /// agent system-prompt generation with the same input) return the cached
    /// response without hitting the API. Zero (the default) disables caching.
    /// The `HARNESS_CACHE_TTL_SECS` environment variable overrides this.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_ttl_secs: Option<u64>,
    /// Fallback providers to try when the primary provider fails after all
    /// retries. Each entry names a provider from `~/.agents/credential/config.json`
    /// and optionally a model (omitting the model keeps the current model name,
    /// useful when multiple providers serve the same model).
    ///
    /// Only transient failures (429, 5xx, connection, timeout) trigger fallback;
    /// auth errors, bad requests, and context-too-long do not.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fallback: Vec<FallbackEntry>,
    /// Where generated images come from.
    ///
    /// Omitted means `generate_image` has no endpoint and refuses with a sentence
    /// saying so; the tool is still offered, because a project that turns image
    /// generation off entirely can list it in `disabled_tools`. The key lives in
    /// `credential/config.json` under `provider`, never here.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<ImageSetting>,
    /// Where embeddings come from, for the optional semantic search.
    ///
    /// Omitted means there is no semantic layer at all: nothing is embedded, nothing
    /// is stored, and FTS5 / the memory substring scan keep answering as they always
    /// did. That default is the design — an embedding index costs money per token and
    /// needs a network endpoint, so it is opt-in rather than a knob most users turn
    /// off. The key lives in `credential/config.json` under `provider`, never here.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub embedding: Option<EmbeddingSetting>,
    /// Host-selected model settings for the native swarm decision layer.
    ///
    /// The default pair selects NVIDIA Nemotron Decision 8B. Credentials and the
    /// endpoint URL remain in `credential/config.json`; this section never stores a key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swarm: Option<SwarmSetting>,
    /// Experimental background sub-agent delegation. Off unless config sets it true;
    /// only explicit interactive root sessions honour it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_subagents: Option<bool>,
}

/// The `[swarm]` configuration section.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SwarmSetting {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<SwarmDecisionSetting>,
}

/// The `[swarm.decision]` configuration section.
///
/// Optional fields allow a project to override only one limit. The provider/model
/// pair is validated together by [`SwarmDecisionSetting::validate`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SwarmDecisionSetting {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<chat_protocol::ThinkingEffort>,
    /// Decision HTTP shape: `chat` or `decisions`. Omitted means the model
    /// default (the decisions endpoint for Nemotron Decision 8B).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wire: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rounds: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_replans: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_retries_per_task: Option<u32>,
}

impl Default for SwarmDecisionSetting {
    fn default() -> Self {
        Self {
            provider: Some("nvidia".into()),
            model: Some("nvidia/nemotron-3.5-decision-8b".into()),
            effort: None,
            wire: None,
            max_rounds: Some(20),
            max_replans: Some(2),
            max_retries_per_task: Some(2),
        }
    }
}

impl SwarmDecisionSetting {
    /// Overlay fields this configuration names onto an inherited setting.
    fn overlay(&mut self, other: Self) {
        if other.provider.is_some() {
            self.provider = other.provider;
        }
        if other.model.is_some() {
            self.model = other.model;
        }
        if other.effort.is_some() {
            self.effort = other.effort;
        }
        if other.wire.is_some() {
            self.wire = other.wire;
        }
        if other.max_rounds.is_some() {
            self.max_rounds = other.max_rounds;
        }
        if other.max_replans.is_some() {
            self.max_replans = other.max_replans;
        }
        if other.max_retries_per_task.is_some() {
            self.max_retries_per_task = other.max_retries_per_task;
        }
    }

    /// Reject incomplete endpoints and limits outside the engine's hard envelope.
    pub fn validate(&self) -> Result<(), String> {
        if self.provider.is_some() != self.model.is_some() {
            return Err("swarm.decision provider and model must be configured together".into());
        }
        if self.provider.as_deref().is_some_and(str::is_empty)
            || self.model.as_deref().is_some_and(str::is_empty)
        {
            return Err("swarm.decision provider and model must not be empty".into());
        }
        if let Some(wire) = self.wire.as_deref()
            && !matches!(wire, "chat" | "decisions")
        {
            return Err("swarm.decision.wire must be 'chat' or 'decisions'".into());
        }
        for (name, value, max) in [
            ("max_rounds", self.max_rounds, 100),
            ("max_replans", self.max_replans, 10),
            ("max_retries_per_task", self.max_retries_per_task, 10),
        ] {
            if value.is_some_and(|value| value == 0 || value > max) {
                return Err(format!("swarm.decision.{name} must be between 1 and {max}"));
            }
        }
        if let (Some(rounds), Some(replans)) = (self.max_rounds, self.max_replans)
            && replans >= rounds
        {
            return Err("swarm.decision.max_replans must be below max_rounds".into());
        }
        Ok(())
    }
}

/// The `[embedding]` section: which endpoint produces vectors, and with which model.
///
/// `model` is required because embedding models are named per provider and a guessed
/// default returns a 404 that reads as "the provider is down". `provider` names an
/// entry in `~/.agents/credential/config.json`, whose `base_url` and key are reused —
/// one credential for chat and embeddings, which is usually already true.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EmbeddingSetting {
    /// Provider name as `~/.agents/credential/config.json` spells it.
    pub provider: String,
    /// The embedding model, e.g. `text-embedding-3-small`.
    pub model: String,
    /// Whether every request must carry an `input_type`.
    ///
    /// Omitted for a symmetric model such as OpenAI's `text-embedding-3-*`, which
    /// takes the text alone. NVIDIA's NIM embedding models are *asymmetric* and
    /// reject a request that omits it (`'input_type' parameter is required for
    /// asymmetric models`), so they need `auto` here: `passage` while indexing and
    /// `query` while searching, which is what the model was trained for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_type: Option<EmbeddingInputType>,
}

/// What an asymmetric embedding endpoint expects in `input_type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EmbeddingInputType {
    /// `passage` for an indexed row, `query` for a search query.
    Auto,
    /// Always `query`, for a model that only accepts that side.
    Query,
    /// Always `passage`.
    Passage,
}

impl EmbeddingInputType {
    /// The value to send for the document side of the index.
    pub fn for_document(self) -> &'static str {
        match self {
            Self::Auto | Self::Passage => "passage",
            Self::Query => "query",
        }
    }

    /// The value to send for a search query.
    pub fn for_query(self) -> &'static str {
        match self {
            Self::Auto | Self::Query => "query",
            Self::Passage => "passage",
        }
    }
}

/// The `[image]` section: a provider already configured for chat, plus the model
/// and location a generated file defaults to.
///
/// `model` is required because image models are named per provider and a guessed
/// default produces a confusing 404 rather than a config error the user can fix.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImageSetting {
    /// Provider name as `~/.agents/credential/config.json` spells it. Its
    /// `base_url` and key are reused, so an OpenAI-compatible image endpoint costs
    /// no second credential.
    pub provider: String,
    pub model: String,
    /// Which adapter speaks to the endpoint. Defaults to `openai`, the shape every
    /// OpenAI-compatible image server copies.
    #[serde(default)]
    pub adapter: tools::ImageAdapter,
    /// Overrides the provider's `base_url` for image generation.
    ///
    /// Needed when an image endpoint is not on the chat host: NVIDIA hosts chat on
    /// `integrate.api.nvidia.com` and images on `ai.api.nvidia.com/v1/genai`, and the
    /// credential file holds one base per provider. Absent means "the provider's".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// `WIDTHxHEIGHT`. Defaults to a square 1024.
    #[serde(default = "default_image_size")]
    pub size: String,
    /// Where `generate_image` writes when the call names no path.
    #[serde(default = "default_image_dir")]
    pub dir: String,
}

fn default_image_size() -> String {
    "1024x1024".to_string()
}

fn default_image_dir() -> String {
    "generated".to_string()
}

/// One entry in the fallback chain: a provider (and optionally a model) to try
/// when the primary provider fails.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FallbackEntry {
    /// Provider name as spelled in `~/.agents/credential/config.json`.
    pub provider: String,
    /// Model to use on this provider. `None` means "same model name as the
    /// current session", which is the right default when multiple providers
    /// serve the same model through compatible APIs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// A permission rule as a config file spells it.
///
/// Mirrors `permissions::Rule` but with a string `kind`, because the enum's serde
/// spelling (`"ReadFile"`) in a hand-written TOML is a trap: a user writes `read`,
/// gets a parse error for the whole file, and loses every other setting in it. The
/// string is validated here instead, so one bad rule reports itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PermissionRule {
    /// One of `read`, `write`, `run`, `network`, `tool`.
    pub kind: String,
    /// The glob this applies to.
    pub pattern: String,
    /// `true` allows, `false` denies. Defaults to allow.
    #[serde(default = "default_true")]
    pub allow: bool,
    /// `allow`/`deny`/`ask`; overrides `allow` when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verdict: Option<String>,
}

fn default_true() -> bool {
    true
}

/// Compaction thresholds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompactionSetting {
    /// Usage percentage at which to warn and compact.
    pub warn_percent: Option<usize>,
    /// Usage percentage considered critical.
    pub critical_percent: Option<usize>,
    /// Messages kept verbatim after a compaction.
    pub keep_recent: Option<usize>,
}

/// A loaded config, with the files that contributed to it.
///
/// The provenance list is what makes `/cost prices` and the config error message
/// actionable: "which file set this" is the first question a surprising default
/// provokes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Loaded {
    pub config: ProjectConfig,
    /// Files actually read, in application order (global first, project last).
    pub sources: Vec<PathBuf>,
    /// Problems that did not stop the load: an unreadable file, a bad rule. A
    /// broken config must not make the harness unusable, but it must not be silent
    /// either.
    pub warnings: Vec<String>,
}

impl Loaded {
    pub fn prices(&self) -> PriceTable {
        PriceTable {
            price: self.config.price.clone(),
        }
    }

    /// True when nothing was read and nothing was set.
    pub fn is_empty(&self) -> bool {
        self.sources.is_empty() && self.config == ProjectConfig::default()
    }
}

impl ProjectConfig {
    /// Overlays `other` on top of `self`: every field `other` names wins.
    ///
    /// Per field rather than per struct, which is the whole point — a project file
    /// that sets only `model` must not erase the global file's prices.
    pub fn overlay(&mut self, other: ProjectConfig) {
        if other.model.is_some() {
            self.model = other.model;
        }
        if other.provider.is_some() {
            self.provider = other.provider;
        }
        if other.thinking.is_some() {
            self.thinking = other.thinking;
        }
        if other.effort.is_some() {
            self.effort = other.effort;
        }
        if other.stream.is_some() {
            self.stream = other.stream;
        }
        if other.tool_choice.is_some() {
            self.tool_choice = other.tool_choice;
        }
        if other.retry_attempts.is_some() {
            self.retry_attempts = other.retry_attempts;
        }
        if other.retry_max_wait_secs.is_some() {
            self.retry_max_wait_secs = other.retry_max_wait_secs;
        }
        if other.request_timeout_secs.is_some() {
            self.request_timeout_secs = other.request_timeout_secs;
        }
        if other.image.is_some() {
            self.image = other.image;
        }
        if other.embedding.is_some() {
            self.embedding = other.embedding;
        }
        if let Some(other_swarm) = other.swarm {
            let current = self.swarm.get_or_insert_with(SwarmSetting::default);
            if let Some(other_decision) = other_swarm.decision {
                match &mut current.decision {
                    Some(decision) => decision.overlay(other_decision),
                    None => current.decision = Some(other_decision),
                }
            }
        }
        if other.compaction.is_some() {
            self.compaction = other.compaction;
        }
        if !other.disabled_tools.is_empty() {
            // Union rather than replace: a project cannot re-enable a tool the user
            // disabled globally, which is the rule that makes `disabled_tools` mean
            // "off" instead of "off unless a clone says otherwise".
            for tool in other.disabled_tools {
                if !self.disabled_tools.contains(&tool) {
                    self.disabled_tools.push(tool);
                }
            }
        }
        if !other.price.is_empty() {
            // A project's price for a model replaces the global one for that model,
            // so a local gateway's cheaper rate is not averaged with the hosted one.
            for price in other.price {
                match self
                    .price
                    .iter_mut()
                    .find(|known| known.model == price.model)
                {
                    Some(existing) => *existing = price,
                    None => self.price.push(price),
                }
            }
        }
        if !other.permission.is_empty() {
            // Prepended: a project's rules are checked before the ones it inherited,
            // so a deny in the project cannot be shadowed by an inherited allow.
            let mut rules = other.permission;
            rules.extend(self.permission.drain(..));
            self.permission = rules;
        }
        // A project's window for a model replaces the global one, so a local
        // gateway serving a smaller context is not left with the hosted model's
        // number — which would postpone compaction past the point where it helps.
        if !other.context_window.is_empty() {
            for entry in other.context_window {
                match self
                    .context_window
                    .iter_mut()
                    .find(|known| known.model == entry.model)
                {
                    Some(existing) => *existing = entry,
                    None => self.context_window.push(entry),
                }
            }
        }
        if other.cache_ttl_secs.is_some() {
            self.cache_ttl_secs = other.cache_ttl_secs;
        }
        // Overlaid like the rest, so a user-level identity applies to every project
        // and one project can present a different one without editing the file the
        // others read.
        if other.user_agent.is_some() {
            self.user_agent = other.user_agent;
        }
        if !other.fallback.is_empty() {
            self.fallback = other.fallback;
        }
        if other.background_subagents.is_some() {
            self.background_subagents = other.background_subagents;
        }
    }
}

/// Reads the project and global config files.
///
/// `project` is the launch directory: the file is `<project>/.agents/config.toml`.
/// `home` is passed explicitly rather than read from the environment so a test can
/// point it at a temp directory — the same reason `app::mentions` takes a `cwd`.
pub fn load(project: &Path, home: Option<&Path>) -> Loaded {
    let mut loaded = Loaded::default();
    let mut merged = ProjectConfig::default();
    if let Some(home) = home {
        let path = home.join(".agents").join(CONFIG_FILE);
        if let Some(config) = read_one(&path, &mut loaded) {
            merged.overlay(config);
        }
    }
    let path = project.join(".agents").join(CONFIG_FILE);
    if let Some(config) = read_one(&path, &mut loaded) {
        merged.overlay(config);
    }
    loaded.config = merged;
    loaded
}

/// Reads one file, noting its provenance or its warning.
///
/// A missing file is not a warning: most projects have none, and printing one on
/// every start would be noise. A *malformed* file is a warning and is skipped
/// whole — half a config applied silently is worse than none, because the user
/// cannot tell which half took effect.
fn read_one(path: &Path, loaded: &mut Loaded) -> Option<ProjectConfig> {
    if !path.is_file() {
        return None;
    }
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => {
            loaded.warnings.push(format!(
                "{} could not be read ({error}); its settings are ignored",
                path.display()
            ));
            return None;
        }
    };
    let mut config: ProjectConfig = match toml::from_str(&text) {
        Ok(config) => config,
        Err(error) => {
            loaded.warnings.push(format!(
                "{} is not valid TOML ({error}); its settings are ignored",
                path.display()
            ));
            return None;
        }
    };
    // Validate what TOML's type system cannot: the rule vocabulary, the tool
    // names, and the percentages. Reported per item so one typo costs one setting
    // rather than the file.
    config.permission.retain(|rule| {
        if rule_kind(&rule.kind).is_none() {
            loaded.warnings.push(format!(
                "{}: permission kind '{}' is not one of read, write, run, network, tool; \
                 that rule is ignored",
                path.display(),
                rule.kind
            ));
        }
        rule_kind(&rule.kind).is_some()
    });
    if let Some(compaction) = &config.compaction {
        if let (Some(warn), Some(critical)) = (compaction.warn_percent, compaction.critical_percent)
            && warn >= critical
        {
            loaded.warnings.push(format!(
                "{}: compaction.warn_percent ({warn}) must be below critical_percent \
                 ({critical}); both are ignored",
                path.display()
            ));
            config.compaction = None;
        }
    }
    loaded.sources.push(path.to_path_buf());
    Some(config)
}

/// Maps a config file's rule kind to the `permissions` vocabulary.
///
/// Case-insensitive and accepting both the short word and the enum's Rust spelling,
/// because both are what a user will type and neither is ambiguous.
pub fn rule_kind(kind: &str) -> Option<&'static str> {
    match kind.trim().to_ascii_lowercase().as_str() {
        "read" | "readfile" => Some("ReadFile"),
        "write" | "writefile" => Some("WriteFile"),
        "run" | "runcommand" | "command" | "bash" => Some("RunCommand"),
        "network" | "net" | "fetch" => Some("Network"),
        "tool" => Some("Tool"),
        _ => None,
    }
}

/// The rule set a config file contributes, as `permissions::Rule` values.
///
/// Rules already warned about at load time (an unknown `kind`) are skipped, so this
/// function is total: a config that loaded is a config that applies.
pub fn permission_rules(config: &ProjectConfig) -> Result<Vec<permissions::Rule>> {
    let mut rules = Vec::new();
    for rule in &config.permission {
        let Some(kind) = rule_kind(&rule.kind) else {
            continue;
        };
        let kind = action_kind(kind).with_context(|| {
            format!(
                "permission kind '{}' is not a permission this build knows",
                rule.kind
            )
        })?;
        let decision = match rule.verdict.as_deref() {
            Some(value) => match value.trim().to_ascii_lowercase().as_str() {
                "allow" => permissions::Decision::Allow,
                "deny" => permissions::Decision::Deny,
                "ask" => permissions::Decision::Ask,
                other => anyhow::bail!("permission verdict '{}' is not allow, deny, or ask", other),
            },
            // `verdict` wins over `allow` because it is the more specific spelling;
            // `allow = false` is the shorthand a short file uses.
            None if rule.allow => permissions::Decision::Allow,
            None => permissions::Decision::Deny,
        };
        rules.push(permissions::Rule::new(kind, rule.pattern.clone(), decision));
    }
    Ok(rules)
}

/// Maps the stored spelling back to the enum.
fn action_kind(kind: &str) -> Result<permissions::ActionKind> {
    match kind {
        "ReadFile" => Ok(permissions::ActionKind::ReadFile),
        "WriteFile" => Ok(permissions::ActionKind::WriteFile),
        "RunCommand" => Ok(permissions::ActionKind::RunCommand),
        "Network" => Ok(permissions::ActionKind::Network),
        "Tool" => Ok(permissions::ActionKind::Tool),
        other => anyhow::bail!("unknown action kind '{}'", other),
    }
}

/// Per-model context windows from the config, for a provider that omits them.
pub fn context_windows(config: &ProjectConfig) -> BTreeMap<String, usize> {
    config
        .context_window
        .iter()
        .map(|entry| (entry.model.clone(), entry.tokens))
        .collect()
}

/// The compaction thresholds a config contributes, merged onto the defaults.
///
/// A field the file omits keeps its default rather than becoming zero: a file that
/// sets only `keep_recent` must not silently move the warning threshold to 0%,
/// which would compact on every turn.
pub fn thresholds(config: &ProjectConfig) -> context::Thresholds {
    let defaults = context::Thresholds::default();
    let Some(compaction) = &config.compaction else {
        return defaults;
    };
    context::Thresholds {
        warn_percent: compaction.warn_percent.unwrap_or(defaults.warn_percent),
        critical_percent: compaction
            .critical_percent
            .unwrap_or(defaults.critical_percent),
        keep_recent: compaction.keep_recent.unwrap_or(defaults.keep_recent),
    }
    // Repaired, not trusted: a caller may have set a crossing pair from a flag, and
    // the one place that decides what "too full" means must not report two answers.
    .sanitized()
}

/// A `[[context_window]]` entry: `model = "…", tokens = 200000`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContextWindowSetting {
    pub model: String,
    pub tokens: usize,
}

#[cfg(test)]
#[path = "../test/project_config.rs"]
mod tests;
