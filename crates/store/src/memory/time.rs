/// Derive a stable id for a hand-written file that has no `id`. The path already
/// identifies it, but callers need a handle, and a content hash keeps `/memory`
/// output stable across runs as long as the body does not change.
pub(super) fn derive_id(body: &str) -> String {
    // FNV-1a: no dependency, and this only has to be stable, not cryptographic.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in body.trim().as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// A monotonic-ish ISO timestamp. Two writes in the same millisecond would
/// otherwise produce an identical `updated_at`, hiding the fact that an entry was
/// corrected, so the last value handed out is compared and advanced by a
/// millisecond when the clock has not moved.
pub(super) fn now_iso() -> String {
    next_iso(std::time::SystemTime::now())
}

/// [`now_iso`] with the clock supplied, so the "never goes backwards" invariant can
/// be tested deterministically instead of by racing two writes.
pub(crate) fn next_iso(now: std::time::SystemTime) -> String {
    use std::sync::Mutex;
    use std::time::{Duration, UNIX_EPOCH};
    // The *instant* of the last stamp, not its text. Advancing from this value is
    // what makes the sequence strictly increasing: bumping the candidate's own
    // millisecond would still land behind a larger `last` (after a clock step
    // backwards, or when another thread wrote a later stamp while this one held a
    // stale `now`).
    static LAST: Mutex<Option<Duration>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|error| error.into_inner());
    let mut instant = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    if last.is_some_and(|previous| instant <= previous) {
        instant = last.unwrap_or_default() + Duration::from_millis(1);
    }
    *last = Some(instant);
    unix_iso(instant)
}

/// Format a since-epoch instant the way SQLite's `strftime('%Y-%m-%dT%H:%M:%fZ')`
/// does, so a memory file's timestamp sorts against a note's.
pub(super) fn unix_iso(instant: std::time::Duration) -> String {
    let (year, month, day, hour, minute, second) = civil_from_unix(instant.as_secs() as i64);
    format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{:03}Z",
        instant.subsec_millis()
    )
}

/// Days-to-civil conversion (Howard Hinnant's algorithm), so no date crate is
/// needed for the one timestamp this module writes.
pub(super) fn civil_from_unix(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86_400);
    let of_day = secs.rem_euclid(86_400) as u32;
    let adjusted = days + 719_468;
    let era = adjusted.div_euclid(146_097);
    let of_era = adjusted.rem_euclid(146_097);
    let yoe = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = of_era - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = if month <= 2 { year + 1 } else { year };
    (
        year,
        month,
        day,
        of_day / 3600,
        (of_day % 3600) / 60,
        of_day % 60,
    )
}

