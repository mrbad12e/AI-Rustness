//! Curated memory: the small, reviewed set of facts injected into the prompt.
//!
//! Memory is **files, not database rows**. The database is a build artifact of the
//! conversations; memory is knowledge the user owns, so it lives where the user can
//! read it, edit it, review it in a diff, and commit it next to the code it
//! describes:
//!
//! | scope | file |
//! | --- | --- |
//! | `system` | `/etc/my-harness/memory/*.md` (read-only) |
//! | `project` | `<project>/.agents/memory/*.md` |
//! | `global` | `<home>/.agents/memory/*.md` |
//!
//! System entries are installed for the whole machine by an administrator. A
//! session reads and injects them but never writes them: [`MemoryStore::add`],
//! `update` and `remove` refuse a system entry. `HARNESS_SYSTEM_MEMORY_DIR` moves
//! the directory for an installer or a test.
//!
//! Every file is a [`MemoryFile`]: YAML front matter (`id`, `kind`, `subject`, …)
//! followed by the fact in plain Markdown. The body is the point, so it stays
//! readable: a human editing the file never has to escape a newline, and a diff
//! shows the sentence that changed. `write` is the inverse and round-trips.
//!
//! The header is optional, and the extension is only a hint: a `.md` file (or a
//! `.json` one) holding nothing but prose is read as a fact, with its id derived
//! from the body. Files written before the front-matter change carry a JSON header
//! and are still read as-is, so no directory needs migrating. That is what keeps
//! "memory is Markdown files you own" true for a user who never reads this module.
//!
//! The distinction from [`crate::notes`] is still cost, not content. A note costs
//! nothing until it is searched for; every memory entry costs context in *every*
//! session, forever. So the set stays small, entries are deduplicated, and a
//! correction rewrites the entry instead of accumulating a contradiction.
//!
//! Two properties fall out of using files, and both are the reason for the change:
//! the user can edit memory with any editor and no command, and a project can
//! commit its memory so a teammate (or a fresh clone) gets it. The cost is that
//! reading is now I/O: [`MemoryStore::all`] reads the directories once per history
//! build, which is what the SQLite version did too (one query per build).

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rusqlite::params;
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::connection::Store;

mod file;
mod paths;
mod render;
mod shim;
mod store;
mod time;
mod types;

pub use file::*;
pub use paths::*;
pub use render::*;
pub use store::*;
pub use types::*;
pub(crate) use time::*;

