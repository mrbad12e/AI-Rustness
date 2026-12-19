use super::*;

#[test]
fn fts5_is_available_in_the_bundled_sqlite() {
    // Everything below (recall, notes, memory) is FTS5-backed. `rusqlite` is
    // compiled with `bundled`, whose SQLite ships FTS5, but that is a build-flag
    // assumption worth pinning: without it these become vector-DB problems.
    let store = Store::open_in_memory().unwrap();
    store
        .conn
        .execute_batch(
            "CREATE VIRTUAL TABLE probe USING fts5(body);
			 INSERT INTO probe(body) VALUES ('the quick brown fox');",
        )
        .expect("FTS5 must be compiled in");
    let hits: i64 = store
        .conn
        .query_row(
            "SELECT count(*) FROM probe WHERE probe MATCH 'quick'",
            [],
            |row| row.get(0),
        )
        .expect("FTS5 MATCH must work");
    assert_eq!(hits, 1);
}

#[test]
fn concurrent_opens_of_a_fresh_database_all_succeed() {
    // Two harness processes (or the knowledge tools opening their own connection
    // per call) can open the same file at the same time. This used to fail two
    // ways: `PRAGMA journal_mode = WAL` raced before `busy_timeout` was set, and
    // both connections could decide to apply the same migration. Either one
    // turned into a startup error under load.
    let tmp = TempDir::new("concurrent-open");
    let path = tmp.db();
    let mut handles = Vec::new();
    for _ in 0..4 {
        let path = path.clone();
        handles.push(std::thread::spawn(move || {
            let store = Store::open(&path).expect("concurrent open must succeed");
            let version: i64 = store
                .conn
                .pragma_query_value(None, "user_version", |row| row.get(0))
                .unwrap();
            assert!(version >= 6, "migrations must be complete, got {version}");
        }));
    }
    for handle in handles {
        handle.join().expect("worker thread panicked");
    }
}
