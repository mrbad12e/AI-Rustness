//! Database handle and connection setup.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use rusqlite::Connection;

use crate::migrate::migrate;

/// Owns the SQLite connection. The `impl Store` blocks live in `sessions` and
/// `messages`; this module only handles opening, pragmas, and migrations.
pub struct Store {
	pub(crate) conn: Connection,
}

impl Store {
	pub fn open(path: impl AsRef<Path>) -> Result<Self> {
		let path = path.as_ref();
		if let Some(parent) = path.parent() {
			if !parent.as_os_str().is_empty() {
				fs::create_dir_all(parent)
					.with_context(|| format!("creating database directory {}", parent.display()))?;
			}
		}

		let conn = Connection::open(path)
			.with_context(|| format!("opening database {}", path.display()))?;
		conn.query_row("PRAGMA journal_mode = WAL", [], |row| row.get::<_, String>(0))
			.context("enabling WAL mode")?;
		Self::init(conn)
	}

	#[cfg(test)]
	pub fn open_in_memory() -> Result<Self> {
		Self::init(Connection::open_in_memory()?)
	}

	fn init(mut conn: Connection) -> Result<Self> {
		conn.pragma_update(None, "foreign_keys", "ON")?;
		conn.pragma_update(None, "synchronous", "NORMAL")?;
		conn.pragma_update(None, "busy_timeout", 5000)?;
		migrate(&mut conn)?;
		Ok(Self { conn })
	}
}