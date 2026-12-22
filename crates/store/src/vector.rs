//! Vector math for the optional embedding index.
//!
//! Deliberately dependency-free: this crate holds no HTTP and no `serde`, and the
//! only arithmetic the index needs is a cosine similarity and a float-to-bytes
//! round trip. Pulling in `ndarray` for one dot product would put a BLAS
//! toolchain behind a feature most users never configure.
//!
//! The stored form is little-endian `f32`, `dims * 4` bytes. Not JSON: a
//! 1024-dimension vector is 4 kB this way and roughly 20 kB as decimal strings,
//! and the text form would be parsed again on every comparison.

/// The largest dimension this build will store or compare.
///
/// Real embedding models are 256–3072 wide. The ceiling exists so a malformed or
/// hostile provider response cannot ask for a multi-gigabyte allocation, and so a
/// row whose `dims` disagrees with its blob is a cheap check rather than a scan.
pub const MAX_DIMS: usize = 8192;

/// One stored vector, as the index reads it back.
#[derive(Debug, Clone, PartialEq)]
pub struct Vector {
    /// The id of the row this describes, in its own table.
    pub row_id: String,
    pub dims: usize,
    pub values: Vec<f32>,
}

/// Serialises `values` for the `vector` column.
///
/// Returns `None` for a vector that cannot be a real embedding — empty, over
/// [`MAX_DIMS`], or holding a `NaN`/infinite component. A non-finite value would
/// make every later cosine `NaN`, and a comparison that is `NaN` sorts as "not a
/// match" while being impossible to explain; refusing at the write is the only
/// place the diagnosis is still cheap.
pub fn encode(values: &[f32]) -> Option<Vec<u8>> {
    if values.is_empty() || values.len() > MAX_DIMS {
        return None;
    }
    if values.iter().any(|value| !value.is_finite()) {
        return None;
    }
    let mut bytes = Vec::with_capacity(values.len() * 4);
    for value in values {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    Some(bytes)
}

/// Parses the `vector` column, checking the blob against the stored dimension.
///
/// A mismatch is `None` rather than a panic or a shortened read: a truncated blob
/// must not be reinterpreted as a smaller vector, because a cosine over the wrong
/// prefix is a plausible-looking score for the wrong text.
pub fn decode(bytes: &[u8], dims: usize) -> Option<Vec<f32>> {
    if dims == 0 || dims > MAX_DIMS || bytes.len() != dims * 4 {
        return None;
    }
    let mut values = Vec::with_capacity(dims);
    for chunk in bytes.chunks_exact(4) {
        values.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    // A stored NaN can only come from a hand-edited blob; treat it as corrupt so
    // it cannot poison a whole comparison pass.
    if values.iter().any(|value| !value.is_finite()) {
        return None;
    }
    Some(values)
}

/// Cosine similarity, in `-1.0..=1.0`.
///
/// The vectors are **not** assumed to be normalised. Providers do return unit
/// vectors in practice, but a self-hosted endpoint whose output is not normalised
/// would rank by magnitude instead of direction if this assumed it — a silently
/// wrong order, which is the worst kind of wrong for a ranking.
///
/// Returns `None` for a length mismatch and `0.0` for a zero vector, which has no
/// direction and therefore no meaningful similarity to anything.
pub fn cosine(left: &[f32], right: &[f32]) -> Option<f32> {
    if left.len() != right.len() || left.is_empty() {
        return None;
    }
    let mut dot = 0.0_f64;
    let mut left_norm = 0.0_f64;
    let mut right_norm = 0.0_f64;
    for (a, b) in left.iter().zip(right.iter()) {
        dot += f64::from(*a) * f64::from(*b);
        left_norm += f64::from(*a) * f64::from(*a);
        right_norm += f64::from(*b) * f64::from(*b);
    }
    if left_norm == 0.0 || right_norm == 0.0 {
        return Some(0.0);
    }
    // f64 accumulation, f32 result: a 1024-term sum in f32 loses enough precision
    // on near-identical vectors to move the score, which is exactly where the
    // ranking is decided.
    Some((dot / (left_norm.sqrt() * right_norm.sqrt())) as f32)
}
