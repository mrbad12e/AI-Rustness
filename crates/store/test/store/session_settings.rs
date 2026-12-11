use super::*;

#[test]
fn permissions_round_trip_and_load_by_id() {
	let mut store = Store::open_in_memory().unwrap();
	let rules = vec![
		Rule::allow_read("src/**"),
		Rule::deny_write("*.secret"),
		Rule::allow_command("cargo test"),
	];
	let session = store
		.create_session(NewSession {
			provider: "test",
			base_url: "http://localhost/v1",
			model: "model-a",
			cwd: "/tmp",
			system_prompt: "sys",
			options_json: "{}",
			context_window: 0,
			permissions: &rules,
			..NewSession::default()
		})
		.unwrap();
	assert_eq!(session.permissions, rules);

	// `fetch_session` (used by resume, which has no prefix to resolve) must
	// return the stored rules, not silently fall back to an empty list.
	let loaded = store.load_session(&session.id).unwrap();
	assert_eq!(loaded.session.permissions, rules);

	store
		.update_permissions(&session.id, &rules[..1])
		.unwrap();
	let loaded = store.load_session(&session.id).unwrap();
	assert_eq!(loaded.session.permissions, rules[..1].to_vec());

	// Sessions without a policy stay unrestricted (empty).
	let plain = new_session(&mut store, "model-b");
	assert!(plain.permissions.is_empty());
}


#[test]
fn sandbox_grants_round_trip_and_load_empty_by_default() {
	let mut store = Store::open_in_memory().unwrap();
	let session = new_session(&mut store, "model-a");
	assert!(session.sandbox_grants.is_empty());

	let grants = vec![
		AccessGrant::read("/var/tmp/inputs"),
		AccessGrant::write("/var/tmp/outputs"),
	];
	store.update_sandbox_grants(&session.id, &grants).unwrap();

	// A resume goes through `load_session`, so the grant has to be on the row
	// rather than in the process that approved it.
	let loaded = store.load_session(&session.id).unwrap();
	assert_eq!(loaded.session.sandbox_grants, grants);

	store.update_sandbox_grants(&session.id, &[]).unwrap();
	assert!(
		store
			.load_session(&session.id)
			.unwrap()
			.session
			.sandbox_grants
			.is_empty()
	);
}

#[test]
fn update_provider_switches_the_session_endpoint_and_model() {
	let mut store = Store::open_in_memory().unwrap();
	let session = store
		.create_session(NewSession {
			provider: "openai",
			base_url: "https://api.openai.com/v1",
			model: "gpt-4o",
			cwd: "/tmp",
			system_prompt: "sys",
			options_json: "{}",
			context_window: 0,
			..NewSession::default()
		})
		.unwrap();
	assert_eq!(session.provider, "openai");
	assert_eq!(session.model, "gpt-4o");

	store
		.update_provider(
			&session.id,
			"anthropic",
			"https://api.anthropic.com",
			"claude-3-5-sonnet",
			"anthropic",
		)
		.unwrap();

	let loaded = store.load_session(&session.id).unwrap();
	assert_eq!(loaded.session.provider, "anthropic");
	assert_eq!(loaded.session.base_url, "https://api.anthropic.com");
	assert_eq!(loaded.session.model, "claude-3-5-sonnet");
	// The dialect is written with the endpoint: a fallback that switches vendor
	// must switch the protocol too, or a resumed session sends one vendor's body
	// to the other's URL.
	assert_eq!(loaded.session.dialect, "anthropic");
}

/// A session created without a dialect — every caller before dialects existed —
/// speaks the OpenAI shape, and an empty spelling is stored as that rather than as
/// an empty column.
#[test]
fn a_session_without_a_dialect_is_openai() {
	let mut store = Store::open_in_memory().unwrap();
	let session = new_session(&mut store, "model-a");
	assert_eq!(session.dialect, "openai");
}

#[test]
fn update_provider_on_a_missing_session_is_an_error() {
	let mut store = Store::open_in_memory().unwrap();
	let result = store.update_provider("nonexistent", "p", "http://x", "m", "openai");
	assert!(result.is_err());
}


