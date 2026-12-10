//! Append-only schema migrations.

use anyhow::{bail, Context, Result};
use rusqlite::{Connection, TransactionBehavior};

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
];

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