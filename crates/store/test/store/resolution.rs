use super::*;

#[test]
fn latest_and_prefix_resolution() {
    let mut store = Store::open_in_memory().unwrap();
    let first = new_session(&mut store, "model-a");
    std::thread::sleep(std::time::Duration::from_millis(5));
    let second = new_session(&mut store, "model-b");

    assert_eq!(store.load_session("latest").unwrap().session.id, second.id);
    let by_prefix = store.load_session(&first.id[..13]).unwrap();
    assert_eq!(by_prefix.session.id, first.id);
}

#[test]
fn ambiguous_prefix_is_an_error() {
    let mut store = Store::open_in_memory().unwrap();
    for id in [
        "aaaaaaaa-0000-7000-8000-000000000001",
        "aaaaaaaa-0000-7000-8000-000000000002",
    ] {
        store
            .conn
            .execute(
                "INSERT INTO sessions (id, provider, base_url, model, cwd, system_prompt)
				 VALUES (?1, 'p', 'http://x', 'm', '/tmp', 'sys')",
                params![id],
            )
            .unwrap();
    }
    let err = store.load_session("aaaaaaaa").unwrap_err().to_string();
    assert!(err.contains("ambiguous"), "unexpected error: {}", err);
}
