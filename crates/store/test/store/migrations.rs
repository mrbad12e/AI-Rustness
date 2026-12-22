use super::*;

#[test]
fn migrations_apply_once_and_survive_reopen() {
    let tmp = TempDir::new("migrate");
    {
        let store = Store::open(tmp.db()).unwrap();
        let version: i64 = store
            .conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, LATEST_SCHEMA_VERSION);
    }
    {
        let store = Store::open(tmp.db()).unwrap();
        let version: i64 = store
            .conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, LATEST_SCHEMA_VERSION);
    }
}

/// The dialect column arrives with migration 13, and every row that predates it
/// must read back as the shape those sessions actually spoke.
///
/// This is the migration that would be tempting to write as nullable: a reader that
/// got `NULL` would fall back to something, and the fallback would be invisible until
/// someone resumed an old session. `NOT NULL DEFAULT 'openai'` makes the answer part
/// of the schema.
#[test]
fn an_older_database_gains_the_dialect_column_as_openai() {
    let tmp = TempDir::new("dialect-migrate");
    let path = tmp.db();
    {
        // A database at version 12: open it, roll the version back and drop the
        // column, which is what the schema looked like before this migration.
        let store = Store::open(&path).unwrap();
        // The 014 triggers reference the `embeddings` table, so they have to go before
        // it does — otherwise the rollback fails and the test measures SQLite's
        // constraint checking instead of the migration it is about.
        store
            .conn
            .execute_batch(
                "DROP VIEW searchable_embeddings;
				 DROP VIEW semantic_messages;
				 DROP TRIGGER IF EXISTS notes_embeddings_stale;
				 DROP TRIGGER IF EXISTS notes_embeddings_delete;
				 DROP TRIGGER IF EXISTS messages_embeddings_stale;
				 DROP TRIGGER IF EXISTS messages_embeddings_delete;
				                 DROP TABLE embeddings;
				 -- Migration 16's table has to go too: the rollback is meant to leave a
				 -- version-12 database, not one that merely claims to be.
				 DROP TABLE admin_requests;
				 -- Migration 17's tables have to go too, for the same reason.
				 -- Migration 19's tables too: a rollback that leaves them behind makes the
				 -- re-apply fail on a table that already exists.
				 DROP TABLE IF EXISTS swarm_decisions;
				 DROP TABLE IF EXISTS swarm_evidence;
				 DROP TABLE IF EXISTS swarm_provider_slots;
				 DROP TABLE IF EXISTS swarm_attempts;
				 DROP TABLE IF EXISTS swarm_tasks;
				 DROP TABLE IF EXISTS swarm_workers;
				 DROP TABLE IF EXISTS swarm_mailbox_cursors;
				 DROP TABLE IF EXISTS swarm_messages;
				 DROP TABLE IF EXISTS swarm_events;
				 DROP TABLE IF EXISTS swarm_runs;
				 ALTER TABLE sessions DROP COLUMN dialect;
				 PRAGMA user_version = 12;",
            )
            .unwrap();
    }
    let mut store = Store::open(&path).unwrap();
    let version: i64 = store
        .conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, LATEST_SCHEMA_VERSION);

    // A session created now still speaks OpenAI, so the default is doing the work
    // rather than the insert.
    let session = store
        .create_session(NewSession {
            provider: "test",
            base_url: "http://localhost/v1",
            model: "model-a",
            cwd: "/tmp",
            system_prompt: "sys",
            options_json: "{}",
            context_window: 0,
            ..NewSession::default()
        })
        .unwrap();
    assert_eq!(session.dialect, "openai");
}
