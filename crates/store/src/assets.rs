//! Binary attachments: a content-addressed file store plus the link table.
//!
//! Why files instead of a `BLOB` column: the same image is frequently referenced
//! by two messages (a rewind and a replay, a compaction and the live window), and
//! base64 in a `TEXT` column would put it in the WAL, in every `.db` backup and in
//! every `/export`. The database keeps the *link*; `assets/<sha256>` keeps the
//! bytes, exactly once.
//!
//! Missing files are not an error. A user who deletes `~/.agents/assets` should
//! lose the picture, not the session, so [`Store::asset_bytes`] failing turns into
//! `data: None` and the history builder renders an honest placeholder.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use rusqlite::params;

use crate::connection::Store;

/// One image a message references. `bytes` is the stored size, for the transcript
/// row and the asset report; the data itself is read on demand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetRef {
    pub sha256: String,
    pub mime: String,
    pub name: String,
    pub bytes: u64,
}

impl AssetRef {
    /// A short id for the transcript row: the first twelve hex characters.
    pub fn short(&self) -> &str {
        &self.sha256[..self.sha256.len().min(12)]
    }

    /// A human size, so a row can say `412 kB` without the caller formatting it.
    pub fn size_label(&self) -> String {
        match self.bytes {
            bytes if bytes >= 1024 * 1024 => {
                format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
            }
            bytes if bytes >= 1024 => format!("{:.0} kB", bytes as f64 / 1024.0),
            bytes => format!("{bytes} B"),
        }
    }
}

/// An attachment as loaded from the database.
///
/// `data` is `None` when the file behind the link is gone, which the caller must
/// report rather than fail on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredAsset {
    pub asset: AssetRef,
    pub data: Option<Vec<u8>>,
}

impl Store {
    /// Where asset bytes live: a directory beside the database.
    ///
    /// An in-memory store has no directory to live beside, so it has no asset
    /// store. That is a test-only shape; every real run opens a file.
    pub fn assets_dir(&self) -> Option<PathBuf> {
        let path = self.path();
        if path.as_os_str() == ":memory:" {
            return None;
        }
        path.parent().map(|parent| parent.join("assets"))
    }

    /// Stores `bytes` once and returns the reference to link.
    ///
    /// Content addressing is what makes a retry, a replay and a second mention of
    /// the same file free: the write is skipped when the hash is already present.
    pub fn put_asset(&self, bytes: &[u8], mime: &str, name: &str) -> Result<AssetRef> {
        let sha256 = sha256_hex(bytes);
        let asset = AssetRef {
            sha256,
            mime: mime.to_string(),
            name: name.to_string(),
            bytes: bytes.len() as u64,
        };
        let Some(dir) = self.assets_dir() else {
            bail!("this store has no asset directory (an in-memory database cannot keep images)");
        };
        fs::create_dir_all(&dir)
            .with_context(|| format!("creating asset directory {}", dir.display()))?;
        let target = dir.join(&asset.sha256);
        if target.exists() {
            return Ok(asset);
        }
        // Write under a name the reader can never pick up, then rename: a crash
        // mid-write must not leave a truncated file under a valid hash, because the
        // hash is then trusted forever.
        let tmp = dir.join(format!("{}.tmp-{}", asset.sha256, std::process::id()));
        fs::write(&tmp, bytes).with_context(|| format!("writing asset {}", tmp.display()))?;
        fs::rename(&tmp, &target)
            .with_context(|| format!("installing asset {}", target.display()))?;
        Ok(asset)
    }

    /// The bytes behind a hash. Errors when the file is gone or the name is not a
    /// hash, so a corrupt link cannot be turned into a path traversal.
    pub fn asset_bytes(&self, sha256: &str) -> Result<Vec<u8>> {
        if !is_sha256(sha256) {
            bail!("not an asset hash: {:?}", sha256);
        }
        let Some(dir) = self.assets_dir() else {
            bail!("this store has no asset directory");
        };
        fs::read(dir.join(sha256)).with_context(|| format!("reading asset {sha256}"))
    }

    /// Links an asset to a message. Re-linking the same pair is a no-op, so a
    /// repaired or replayed turn cannot fail on a duplicate.
    pub(crate) fn link_asset(
        tx: &rusqlite::Transaction<'_>,
        session_id: &str,
        seq: i64,
        asset: &AssetRef,
    ) -> Result<()> {
        tx.execute(
            "INSERT OR IGNORE INTO message_assets
			 (session_id, seq, sha256, mime, name, bytes)
			 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                session_id,
                seq,
                asset.sha256,
                asset.mime,
                asset.name,
                asset.bytes as i64
            ],
        )
        .with_context(|| format!("linking asset {} at seq {}", asset.sha256, seq))?;
        Ok(())
    }

    /// Deletes asset files no message references. Returns how many went.
    ///
    /// Deliberately a separate pass rather than a delete on row removal:
    /// `/rewind` and compaction rewrite rows, and a half-applied delete would leave
    /// a dangling link whose replay fails. This way a stale file costs disk until
    /// the next sweep, and no live reference is ever broken.
    pub fn gc_assets(&self) -> Result<usize> {
        let Some(dir) = self.assets_dir() else {
            return Ok(0);
        };
        if !dir.exists() {
            return Ok(0);
        }
        let mut stmt = self
            .conn
            .prepare("SELECT DISTINCT sha256 FROM message_assets")?;
        let referenced: HashSet<String> = stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<HashSet<_>>>()?;

        let mut removed = 0;
        for entry in fs::read_dir(&dir).with_context(|| format!("listing {}", dir.display()))? {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            let stale = if name.contains(".tmp-") {
                // A crash between write and rename. The bytes were never trusted.
                true
            } else {
                !referenced.contains(&name)
            };
            if stale && fs::remove_file(entry.path()).is_ok() {
                removed += 1;
            }
        }
        Ok(removed)
    }

    /// Reads the assets for one session and hangs them on its rows.
    pub(crate) fn attach_assets(
        &self,
        session_id: &str,
        messages: &mut [crate::StoredMessage],
    ) -> Result<()> {
        let mut stmt = self.conn.prepare(
            "SELECT seq, sha256, mime, name, bytes
			 FROM message_assets WHERE session_id = ?1 ORDER BY seq",
        )?;
        let rows = stmt.query_map(params![session_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                AssetRef {
                    sha256: row.get(1)?,
                    mime: row.get(2)?,
                    name: row.get(3)?,
                    bytes: row.get::<_, i64>(4)? as u64,
                },
            ))
        })?;
        let mut by_seq: std::collections::HashMap<i64, Vec<StoredAsset>> = Default::default();
        for row in rows {
            let (seq, asset) = row?;
            let data = self.asset_bytes(&asset.sha256).ok();
            by_seq
                .entry(seq)
                .or_default()
                .push(StoredAsset { asset, data });
        }
        for message in messages.iter_mut() {
            if let Some(assets) = by_seq.remove(&message.seq) {
                message.assets = assets;
            }
        }
        Ok(())
    }
}

/// Whether `name` is 64 lowercase hex characters, the only shape an asset file
/// may have.
fn is_sha256(name: &str) -> bool {
    name.len() == 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

/// SHA-256 of `bytes`, lowercase hex.
///
/// Hand-written rather than pulled in as a dependency: this is the *only* hash the
/// harness needs, and the offline registry is not a place to discover that a crate
/// is missing. The algorithm is the standard one, pinned by the NIST vectors in the
/// store tests.
fn sha256_hex(bytes: &[u8]) -> String {
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut message = bytes.to_vec();
    let bit_len = (bytes.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());
    for block in message.chunks_exact(64) {
        compress(&mut state, block);
    }
    state.iter().map(|word| format!("{word:08x}")).collect()
}

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

fn compress(state: &mut [u32; 8], block: &[u8]) {
    let mut words = [0u32; 64];
    for (index, word) in block.chunks_exact(4).enumerate() {
        words[index] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
    }
    for index in 16..64 {
        let s0 = words[index - 15].rotate_right(7)
            ^ words[index - 15].rotate_right(18)
            ^ (words[index - 15] >> 3);
        let s1 = words[index - 2].rotate_right(17)
            ^ words[index - 2].rotate_right(19)
            ^ (words[index - 2] >> 10);
        words[index] = words[index - 16]
            .wrapping_add(s0)
            .wrapping_add(words[index - 7])
            .wrapping_add(s1);
    }
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for index in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let choice = (e & f) ^ (!e & g);
        let temp1 = h
            .wrapping_add(s1)
            .wrapping_add(choice)
            .wrapping_add(K[index])
            .wrapping_add(words[index]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let majority = (a & b) ^ (a & c) ^ (b & c);
        let temp2 = s0.wrapping_add(majority);
        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(temp1);
        d = c;
        c = b;
        b = a;
        a = temp1.wrapping_add(temp2);
    }
    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
    state[4] = state[4].wrapping_add(e);
    state[5] = state[5].wrapping_add(f);
    state[6] = state[6].wrapping_add(g);
    state[7] = state[7].wrapping_add(h);
}

/// Content-address id for a byte blob. Exposed for the tests that pin the vectors
/// and for a caller that only needs the id.
pub fn content_id(bytes: &[u8]) -> String {
    sha256_hex(bytes)
}

/// Where an asset file ends up, for a message that wants to name it.
pub fn asset_path(dir: &Path, asset: &AssetRef) -> PathBuf {
    dir.join(&asset.sha256)
}
