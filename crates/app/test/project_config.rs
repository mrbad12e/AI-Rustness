//! Tests for `.agents/config.toml` (project and global).

use crate::cost::{Price, PriceTable};
use crate::project::{
    CONFIG_FILE, FallbackEntry, PermissionRule, ProjectConfig, SwarmDecisionSetting,
    context_windows, load, permission_rules,
};
use std::path::{Path, PathBuf};

/// A temp directory that removes itself, including when a test panics.
///
/// Bound to a named local in every test: `let path = scratch(...).join("x")` would
/// drop the guard at the end of the statement and delete the directory before the
/// test writes into it.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl std::ops::Deref for Scratch {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

fn scratch(tag: &str) -> Scratch {
    let dir = std::env::temp_dir().join(format!(
        "my-rust-harness-project-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    Scratch(dir)
}

/// Writes a config file at `<dir>/.agents/config.toml` and returns the directory.
fn write_project(tag: &str, body: &str) -> Scratch {
    let dir = scratch(tag);
    std::fs::create_dir_all(dir.join(".agents")).unwrap();
    std::fs::write(dir.join(".agents").join(CONFIG_FILE), body).unwrap();
    dir
}

fn write_global(dir: &Path, body: &str) {
    std::fs::create_dir_all(dir.join(".agents")).unwrap();
    std::fs::write(dir.join(".agents").join(CONFIG_FILE), body).unwrap();
}

#[test]
fn a_missing_file_is_not_an_error_and_carries_no_warning() {
    let project = scratch("missing");
    let home = scratch("missing-home");
    let loaded = load(&project, Some(&home));
    assert_eq!(loaded.config, ProjectConfig::default());
    assert!(loaded.sources.is_empty());
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
}

#[test]
fn a_project_sets_options_and_reports_where_they_came_from() {
    let project = write_project(
        "sets",
        r#"
model = "claude-sonnet-4"
thinking = false
stream = false
retry_attempts = 3
"#,
    );
    let loaded = load(&project, None);
    assert_eq!(loaded.config.model.as_deref(), Some("claude-sonnet-4"));
    assert_eq!(loaded.config.thinking, Some(false));
    assert_eq!(loaded.config.stream, Some(false));
    assert_eq!(loaded.config.retry_attempts, Some(3));
    // Provenance is what `/cost prices` and a surprising default both need.
    assert_eq!(loaded.sources.len(), 1);
    assert!(loaded.sources[0].ends_with(".agents/config.toml"));
}

#[test]
fn the_project_overrides_the_global_file_field_by_field() {
    let home = scratch("prec-home");
    write_global(
        &home,
        r#"
model = "global-model"
thinking = false
[[price]]
model = "shared"
input_per_million = 1.0
output_per_million = 2.0
"#,
    );
    let project = write_project("prec", "model = \"project-model\"\n");

    let loaded = load(&project, Some(&home));
    // The project's model wins…
    assert_eq!(loaded.config.model.as_deref(), Some("project-model"));
    // …and it does not erase what it did not name: a project that sets only
    // `model` must not reset the user's thinking preference or prices.
    assert_eq!(loaded.config.thinking, Some(false));
    assert_eq!(loaded.prices().price.len(), 1);
    // Global is read first, so the project's file is last in the list.
    assert_eq!(loaded.sources.len(), 2);
    assert!(loaded.sources[0].ends_with("config.toml"));
    assert!(loaded.sources[0].starts_with(&home.0));
}

#[test]
fn a_project_price_replaces_a_global_price_for_the_same_model() {
    let home = scratch("price-home");
    write_global(
        &home,
        r#"
[[price]]
model = "local"
input_per_million = 3.0
output_per_million = 15.0
"#,
    );
    let project = write_project(
        "price",
        r#"
[[price]]
model = "local"
input_per_million = 0.1
output_per_million = 0.2
"#,
    );
    let loaded = load(&project, Some(&home));
    assert_eq!(
        loaded.prices().price.len(),
        1,
        "the project replaces, not appends"
    );
    let price = &loaded.prices().price[0];
    assert_eq!(price.input_per_million, 0.1);
    assert_eq!(price.output_per_million, 0.2);
}

#[test]
fn a_malformed_file_is_skipped_whole_with_a_warning() {
    // Half a config applied silently is worse than none: the user cannot tell
    // which half took effect.
    let project = write_project("broken", "model = \"x\"\nthinking = \n");
    let loaded = load(&project, None);
    assert_eq!(loaded.config, ProjectConfig::default());
    assert_eq!(loaded.warnings.len(), 1);
    assert!(
        loaded.warnings[0].contains("not valid TOML"),
        "{:?}",
        loaded.warnings
    );
    assert!(loaded.sources.is_empty(), "a skipped file is not a source");
}

#[test]
fn an_unknown_permission_kind_is_dropped_and_reported() {
    let project = write_project(
        "rules",
        r#"
[[permission]]
kind = "telepathy"
pattern = "**"
allow = true

[[permission]]
kind = "read"
pattern = "src/**"
allow = true
"#,
    );
    let loaded = load(&project, None);
    assert_eq!(loaded.warnings.len(), 1);
    assert!(
        loaded.warnings[0].contains("telepathy"),
        "{:?}",
        loaded.warnings
    );
    // One bad rule costs one rule, not the file.
    assert_eq!(loaded.config.permission.len(), 1);
    let rules = permission_rules(&loaded.config).unwrap();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].kind, permissions::ActionKind::ReadFile);
    assert_eq!(rules[0].pattern, "src/**");
    assert_eq!(rules[0].decision, permissions::Decision::Allow);
}

#[test]
fn rule_verdict_overrides_the_allow_shorthand() {
    let config = ProjectConfig {
        permission: vec![PermissionRule {
            kind: "run".to_string(),
            pattern: "cargo *".to_string(),
            allow: true,
            verdict: Some("ask".to_string()),
        }],
        ..ProjectConfig::default()
    };
    let rules = permission_rules(&config).unwrap();
    assert_eq!(rules[0].kind, permissions::ActionKind::RunCommand);
    assert_eq!(rules[0].decision, permissions::Decision::Ask);

    let denied = ProjectConfig {
        permission: vec![PermissionRule {
            kind: "write".to_string(),
            pattern: "**".to_string(),
            allow: false,
            verdict: None,
        }],
        ..ProjectConfig::default()
    };
    assert_eq!(
        permission_rules(&denied).unwrap()[0].decision,
        permissions::Decision::Deny
    );
}

#[test]
fn project_rules_are_prepended_so_a_deny_cannot_be_shadowed() {
    // A first-match-wins policy makes ordering the safety argument: a project's
    // deny must be checked before an inherited allow, or it never fires.
    let home = scratch("order-home");
    write_global(
        &home,
        r#"
[[permission]]
kind = "write"
pattern = "**"
allow = true
"#,
    );
    let project = write_project(
        "order",
        r#"
[[permission]]
kind = "write"
pattern = "secrets/**"
allow = false
"#,
    );
    let loaded = load(&project, Some(&home));
    let rules = permission_rules(&loaded.config).unwrap();
    assert_eq!(rules.len(), 2);
    assert_eq!(rules[0].pattern, "secrets/**");
    assert_eq!(rules[0].decision, permissions::Decision::Deny);
    assert_eq!(rules[1].pattern, "**");
    assert_eq!(rules[1].decision, permissions::Decision::Allow);
}

#[test]
fn disabled_tools_are_a_union_so_a_project_cannot_re_enable_one() {
    let home = scratch("tools-home");
    write_global(&home, "disabled_tools = [\"web_fetch\"]\n");
    let project = write_project("tools", "disabled_tools = [\"bash\", \"web_fetch\"]\n");
    let loaded = load(&project, Some(&home));
    let mut tools = loaded.config.disabled_tools.clone();
    tools.sort();
    assert_eq!(tools, vec!["bash".to_string(), "web_fetch".to_string()]);
}

#[test]
fn a_threshold_pair_that_is_backwards_is_ignored_rather_than_used() {
    let project = write_project(
        "thresholds",
        r#"
[compaction]
warn_percent = 95
critical_percent = 80
"#,
    );
    let loaded = load(&project, None);
    assert_eq!(loaded.config.compaction, None);
    assert_eq!(loaded.warnings.len(), 1);
    assert!(
        loaded.warnings[0].contains("critical_percent"),
        "{:?}",
        loaded.warnings
    );
}

#[test]
fn a_sensible_threshold_pair_is_kept() {
    let project = write_project(
        "thresholds-ok",
        r#"
[compaction]
warn_percent = 70
critical_percent = 90
keep_recent = 12
"#,
    );
    let loaded = load(&project, None);
    let compaction = loaded.config.compaction.expect("kept");
    assert_eq!(compaction.warn_percent, Some(70));
    assert_eq!(compaction.critical_percent, Some(90));
    assert_eq!(compaction.keep_recent, Some(12));
}

#[test]
fn a_user_agent_is_a_project_setting_and_the_project_wins() {
    // The header a gateway gates on is per endpoint, and the endpoint is picked per
    // project, so the identity has to be settable beside `model` — an environment
    // variable would apply to every provider the user ever runs.
    let project = write_project("agent", "user_agent = \"opencode/2.0.0\"\n");
    let global = scratch("agent-home");
    write_global(&global, "user_agent = \"pi/0.1.0\"\n");
    assert_eq!(
        load(&project, Some(&global)).config.user_agent.as_deref(),
        Some("opencode/2.0.0")
    );
    // A file that says nothing keeps the harness's own identity rather than the
    // other file's value: the merge is per field, like every other setting.
    let quiet = write_project("agent-quiet", "model = \"m\"\n");
    assert_eq!(load(&quiet, None).config.user_agent, None);
}

#[test]
fn an_unknown_key_is_ignored_so_a_newer_file_still_loads() {
    // `deny_unknown_fields` is off on purpose: a setting written for a newer binary
    // must not turn every session in that project into an error.
    let project = write_project("forward", "model = \"m\"\nbrand_new_setting = 42\n");
    let loaded = load(&project, None);
    assert_eq!(loaded.config.model.as_deref(), Some("m"));
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
}

#[test]
fn context_windows_come_from_the_config_table() {
    let project = write_project(
        "windows",
        r#"
[[context_window]]
model = "local-8k"
tokens = 8192
"#,
    );
    let loaded = load(&project, None);
    let windows = context_windows(&loaded.config);
    assert_eq!(windows.get("local-8k"), Some(&8192));
}

#[test]
fn price_lookup_is_exact_then_unique_prefix_then_unique_substring() {
    let table = PriceTable {
        price: vec![
            Price {
                model: "claude-sonnet-4".to_string(),
                input_per_million: 3.0,
                output_per_million: 15.0,
            },
            Price {
                model: "cheap".to_string(),
                input_per_million: 0.1,
                output_per_million: 0.2,
            },
        ],
    };
    // Exact.
    assert_eq!(
        table.lookup("claude-sonnet-4").map(|p| p.input_per_million),
        Some(3.0)
    );
    // Unique prefix: a dated snapshot finds its base price.
    assert_eq!(
        table
            .lookup("claude-sonnet-4-20250514")
            .map(|p| p.input_per_million),
        Some(3.0)
    );
    // Case-insensitive substring.
    assert_eq!(
        table.lookup("vendor/CHEAP-v2").map(|p| p.input_per_million),
        Some(0.1)
    );
    // Nothing to match.
    assert!(table.lookup("gpt-4o").is_none());
    assert!(table.lookup("").is_none());
}

#[test]
fn an_ambiguous_substring_resolves_to_nothing_rather_than_a_guess() {
    // Billing one model at another's rate is worse than reporting the price as
    // unknown, so only a unique match is accepted.
    let table = PriceTable {
        price: vec![
            Price {
                model: "mini".to_string(),
                input_per_million: 0.1,
                output_per_million: 0.1,
            },
            Price {
                model: "max".to_string(),
                input_per_million: 5.0,
                output_per_million: 5.0,
            },
        ],
    };
    assert!(table.lookup("vendor-mini-max").is_none());
}

#[test]
fn thresholds_keep_the_defaults_for_fields_the_file_omits() {
    // A file that sets only `keep_recent` must not move the warning threshold to
    // 0%, which would compact on every turn.
    let config = ProjectConfig {
        compaction: Some(crate::project::CompactionSetting {
            warn_percent: None,
            critical_percent: None,
            keep_recent: Some(12),
        }),
        ..ProjectConfig::default()
    };
    let thresholds = crate::project::thresholds(&config);
    let defaults = context::Thresholds::default();
    assert_eq!(thresholds.keep_recent, 12);
    assert_eq!(thresholds.warn_percent, defaults.warn_percent);
    assert_eq!(thresholds.critical_percent, defaults.critical_percent);
}

#[test]
fn no_compaction_block_means_the_defaults() {
    let thresholds = crate::project::thresholds(&ProjectConfig::default());
    assert_eq!(thresholds, context::Thresholds::default());
}

#[test]
fn a_crossing_threshold_pair_is_repaired_rather_than_used() {
    // The loader already drops a crossing pair it can see; this is the second lock,
    // for a pair that arrives from a flag or a test.
    let repaired = context::Thresholds {
        warn_percent: 98,
        critical_percent: 90,
        keep_recent: 0,
    }
    .sanitized();
    assert!(
        repaired.warn_percent < repaired.critical_percent,
        "{repaired:?}"
    );
    assert_eq!(repaired.warn_percent, 89);
    assert_eq!(repaired.critical_percent, 90);
    // Zero would summarize the very message the model is answering.
    assert_eq!(repaired.keep_recent, 1);
}

#[test]
fn swarm_decision_settings_load_overlay_and_validate_endpoint_pair() {
    let home = scratch("swarm-home");
    write_global(
        &home,
        "[swarm.decision]\nprovider = \"nvidia\"\nmodel = \"nvidia/nemotron-3.5-decision-8b\"\nmax_rounds = 12\n",
    );
    let project = write_project(
        "swarm-project",
        "[swarm.decision]\neffort = \"high\"\nmax_replans = 1\n",
    );
    let decision = load(&project, Some(&home))
        .config
        .swarm
        .unwrap()
        .decision
        .unwrap();
    assert_eq!(decision.provider.as_deref(), Some("nvidia"));
    assert_eq!(
        decision.model.as_deref(),
        Some("nvidia/nemotron-3.5-decision-8b")
    );
    assert_eq!(decision.max_rounds, Some(12));
    assert_eq!(decision.max_replans, Some(1));
    assert_eq!(decision.effort, Some(chat_protocol::ThinkingEffort::High));
    decision.validate().unwrap();

    let incomplete: SwarmDecisionSetting = toml::from_str("provider = \"nvidia\"").unwrap();
    assert!(incomplete.validate().is_err());
    let zero: SwarmDecisionSetting = toml::from_str("max_rounds = 0").unwrap();
    assert!(zero.validate().is_err());
    let decisions: SwarmDecisionSetting = toml::from_str("wire = \"decisions\"").unwrap();
    assert_eq!(decisions.wire.as_deref(), Some("decisions"));
    decisions.validate().unwrap();
    let bad_wire: SwarmDecisionSetting = toml::from_str("wire = \"grpc\"").unwrap();
    assert!(bad_wire.validate().is_err());
}

#[test]
fn fallback_entries_are_parsed_from_the_config() {
    let dir = write_project(
        "fallback-parse",
        r#"
model = "gpt-4o"

[[fallback]]
provider = "openai"
model = "gpt-4o-mini"

[[fallback]]
provider = "anthropic"
"#,
    );
    let loaded = load(&dir, None);
    assert_eq!(loaded.config.fallback.len(), 2);
    assert_eq!(loaded.config.fallback[0].provider, "openai");
    assert_eq!(
        loaded.config.fallback[0].model.as_deref(),
        Some("gpt-4o-mini")
    );
    assert_eq!(loaded.config.fallback[1].provider, "anthropic");
    assert_eq!(loaded.config.fallback[1].model, None);
}

#[test]
fn an_empty_fallback_list_is_the_default() {
    let dir = write_project("fallback-empty", "model = \"gpt-4o\"\n");
    let loaded = load(&dir, None);
    assert!(loaded.config.fallback.is_empty());
}

#[test]
fn a_project_fallback_replaces_a_global_one() {
    let dir = scratch("fallback-overlay");
    write_global(
        &dir,
        r#"
[[fallback]]
provider = "global-provider"
model = "global-model"
"#,
    );
    std::fs::create_dir_all(dir.join("project/.agents")).unwrap();
    std::fs::write(
        dir.join("project/.agents/config.toml"),
        r#"
[[fallback]]
provider = "project-provider"
model = "project-model"
"#,
    )
    .unwrap();
    let loaded = load(&dir.join("project"), Some(&dir));
    // The project's fallback replaces the global one (not appended).
    assert_eq!(loaded.config.fallback.len(), 1);
    assert_eq!(loaded.config.fallback[0].provider, "project-provider");
}

#[test]
fn fallback_entry_serializes_without_optional_model() {
    let entry = FallbackEntry {
        provider: "anthropic".to_string(),
        model: None,
    };
    let toml_str = toml::to_string(&entry).unwrap();
    assert!(toml_str.contains("provider"));
    // The model field is skipped when None.
    assert!(!toml_str.contains("model"));
}

#[test]
fn background_subagents_is_an_opt_in_gate_defaulting_off() {
    let project = scratch("bg-default");
    let home = scratch("bg-default-home");
    let loaded = load(&project, Some(&home));
    assert_eq!(loaded.config.background_subagents, None);
    assert!(!loaded.config.background_subagents.unwrap_or(false));

    let enabled = write_project("bg-enabled", "background_subagents = true\n");
    let loaded = load(&enabled, None);
    assert_eq!(loaded.config.background_subagents, Some(true));

    // A project can turn the global opt-in back off.
    let dir = scratch("bg-overlay");
    write_global(&dir, "background_subagents = true\n");
    std::fs::create_dir_all(dir.join("project/.agents")).unwrap();
    std::fs::write(
        dir.join("project/.agents/config.toml"),
        "background_subagents = false\n",
    )
    .unwrap();
    let loaded = load(&dir.join("project"), Some(&dir));
    assert_eq!(loaded.config.background_subagents, Some(false));
}
