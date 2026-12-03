//! Append-only schema migrations.

use anyhow::{bail, Context, Result};
use rusqlite::Connection;

const MIGRATIONS: &[(i64, &str)] = &[
	(1, include_str!("migrations/001_init.sql")),
	(2, include_str!("migrations/002_compaction.sql")),
	(3, include_str!("migrations/003_context_window.sql")),
	(4, include_str!("migrations/004_permissions.sql")),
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
		let tx = conn.transaction()?;
		tx.execute_batch(sql)
			.with_context(|| format!("applying migration {}", target))?;
		tx.pragma_update(None, "user_version", target)?;
		tx.commit()?;
	}
	Ok(())
}