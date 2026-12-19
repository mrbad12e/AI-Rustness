//! Append-only schema migrations.

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, TransactionBehavior};

/// The highest schema version this build knows.
///
/// Exposed because a test that hardcodes a number is a test that has to be edited
/// on every migration, which is how a stale assertion ("still 12?") passes a
/// migration nobody applied. `migrations_apply_once_and_survive_reopen` compares
/// against this, so a new entry in `MIGRATIONS` is exercised by an existing check.
pub const LATEST_SCHEMA_VERSION: i64 = LATEST;

const MIGRATIONS: &[(i64, &str)] = &[
    (1, include_str!("migrations/001_init.sql")),
    (2, include_str!("migrations/002_compaction.sql")),
    (3, include_str!("migrations/003_context_window.sql")),
    (4, include_str!("migrations/004_permissions.sql")),
    (5, include_str!("migrations/005_recall_notes_memory.sql")),
    (6, include_str!("migrations/006_message_fts_triggers.sql")),
    (7, include_str!("migrations/007_schedule.sql")),
    (8, include_str!("migrations/008_sandbox_grants.sql")),
    (9, include_str!("migrations/009_subagents.sql")),
    (10, include_str!("migrations/010_session_list_indexes.sql")),
    (11, include_str!("migrations/011_token_usage.sql")),
    (12, include_str!("migrations/012_message_assets.sql")),
    (13, include_str!("migrations/013_session_dialect.sql")),
    (14, include_str!("migrations/014_embeddings.sql")),
    (15, include_str!("migrations/015_semantic_messages.sql")),
    (16, include_str!("migrations/016_admin.sql")),
    (17, include_str!("migrations/017_swarm.sql")),
    (18, include_str!("migrations/018_swarm_orchestrator.sql")),
    (19, include_str!("migrations/019_swarm_workers.sql")),
    (20, include_str!("migrations/020_swarm_task_agent.sql")),
    (21, include_str!("migrations/021_swarm_task_endpoint.sql")),
    (22, include_str!("migrations/022_swarm_decision.sql")),
];

/// The newest version in [`MIGRATIONS`], as an integer literal.
///
/// A `const` cannot read the slice, so the number is written here beside it and
/// `the_published_version_is_the_newest_migration` fails when the two drift — which
/// is the only way a new migration goes unexercised by the existing test.
const LATEST: i64 = 22;

#[cfg(test)]
mod latest_check {
    use super::*;

    /// The hand-written constant has to equal the newest entry, or a migration is
    /// unverified: `LATEST_SCHEMA_VERSION` is what the migration test asserts against.
    #[test]
    fn the_published_version_is_the_newest_migration() {
        assert_eq!(
            LATEST,
            MIGRATIONS.last().map(|(version, _)| *version).unwrap_or(0),
            "bump `LATEST` when adding a migration"
        );
    }
}

pub(crate) fn migrate(conn: &mut Connection) -> Result<()> {
    let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let latest = MIGRATIONS.last().map(|(v, _)| *v).unwrap_or(0);
    if version > latest {
        bail!(
            "database schema version {} is newer than this binary supports ({})",
            version,
            latest
        );
    }

    for &(target, sql) in MIGRATIONS.iter().filter(|entry| entry.0 > version) {
        // `BEGIN IMMEDIATE` takes the write lock up front, so two processes (or two
        // connections) opening the same database cannot both decide to apply the
        // same migration. Without it, the version read above and the batch below are
        // not atomic: the loser of the race re-runs an already-applied migration and
        // dies on a duplicate column or table. The version is therefore re-read
        // inside the lock and the migration skipped if someone else applied it.
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .context("starting migration transaction")?;
        let current: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if current >= target {
            tx.commit()?;
            continue;
        }
        tx.execute_batch(sql)
            .with_context(|| format!("applying migration {}", target))?;
        tx.pragma_update(None, "user_version", target)?;
        tx.commit()
            .with_context(|| format!("committing migration {}", target))?;
    }
    Ok(())
}
