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


