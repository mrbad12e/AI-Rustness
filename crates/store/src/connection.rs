//! Database handle and connection setup.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rusqlite::Connection;

use crate::migrate::migrate;

/// Owns the SQLite connection. The `impl Store` blocks live in `sessions` and
/// `messages`; this module only handles opening, pragmas, and migrations.
pub struct Store {
    pub(crate) conn: Connection,
    /// The file behind this connection, kept so `/doctor` can name it without
    /// the caller repeating the path it opened the store with.
    path: PathBuf,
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
        // The busy timeout has to be in place *before* the journal-mode switch, and
        // the switch itself needs a retry loop on top of it: `PRAGMA journal_mode =
        // WAL` needs a brief exclusive lock, and SQLite does not consistently consult
        // the busy handler for it, so two connections opening the same database at
        // once still race ("database is locked"). Retrying briefly converts that from
        // a startup failure into a few milliseconds of waiting.
        conn.busy_timeout(std::time::Duration::from_millis(5000))
            .context("setting busy timeout")?;
        enable_wal(&conn).with_context(|| format!("enabling WAL mode on {}", path.display()))?;
        Self::init(conn, path.to_path_buf())
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?, PathBuf::from(":memory:"))
    }

    fn init(mut conn: Connection, path: PathBuf) -> Result<Self> {
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "busy_timeout", 5000)?;
        migrate(&mut conn)?;
        Ok(Self { conn, path })
    }

    /// The file backing this database (`:memory:` for an in-memory store).
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Proves the database can take a write lock, without changing anything.
    ///
    /// `/doctor` needs to report a read-only mount or a full disk *before* a turn
    /// fails on it. `BEGIN IMMEDIATE` takes SQLite's reserved lock (so a
    /// `SQLITE_READONLY`/`SQLITE_FULL` surfaces here) and the immediate `ROLLBACK`
    /// leaves no trace. A plain `SELECT` would prove nothing: the read path can
    /// work perfectly on a database that cannot be written.
    pub fn verify_writable(&self) -> Result<()> {
        self.conn
            .execute_batch("BEGIN IMMEDIATE; ROLLBACK;")
            .context("checking database writability")?;
        Ok(())
    }
}

/// Switch the database to WAL, retrying while another connection holds the lock.
///
/// WAL is a persistent property of the file, so after the first successful switch
/// this is a cheap no-op that cannot fail. Only the very first concurrent opens
/// of a fresh database can contend.
fn enable_wal(conn: &Connection) -> Result<()> {
    let mut last = None;
    for attempt in 0..50 {
        match conn.query_row("PRAGMA journal_mode = WAL", [], |row| {
            row.get::<_, String>(0)
        }) {
            Ok(_) => return Ok(()),
            Err(error) => {
                let lock_error = matches!(
                    error.sqlite_error_code(),
                    Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
                );
                if !lock_error {
                    return Err(error).context("enabling WAL mode");
                }
                last = Some(error);
                std::thread::sleep(std::time::Duration::from_millis(10 + attempt * 2));
            }
        }
    }
    match last {
        Some(error) => Err(error).context("enabling WAL mode (still locked after retries)"),
        None => Ok(()),
    }
}
