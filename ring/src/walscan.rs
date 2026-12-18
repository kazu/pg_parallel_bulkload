//! Keeping the pages a DIRECT load appends without WAL from a truncation that
//! crash recovery replays over them: WAL from the redo point of the last
//! completed checkpoint may truncate the relation, and its replay cuts off
//! every page past the cut.  The pages are logged in full when that costs
//! less than reading the WAL; otherwise the WAL is read for such truncations,
//! again from a newer redo point when a checkpoint completed (and may have
//! removed that WAL) under the scan.

/// Which of the relations a DIRECT load appended `loaded` bytes to without
/// WAL get those pages logged in full: all of them, without a scan, when
/// they are no more bytes than the `wal_since_redo` a scan would read;
/// otherwise the ones `truncated` (that scan) reports cut since the redo
/// point.
pub fn pages_to_log(
    loaded: &[u64],
    wal_since_redo: u64,
    truncated: impl FnOnce() -> Vec<bool>,
) -> Vec<bool> {
    if loaded.iter().sum::<u64>() <= wal_since_redo {
        vec![true; loaded.len()]
    } else {
        truncated()
    }
}

/// For each of `targets`, whether one of `truncated` (the relations whose
/// main fork a truncation record cuts, in WAL order) is it.  Stops reading
/// once every target is marked.
pub fn find_truncated<L: PartialEq>(
    targets: &[L],
    mut truncated: impl Iterator<Item = L>,
) -> Vec<bool> {
    let mut found = vec![false; targets.len()];
    while found.contains(&false) {
        let Some(t) = truncated.next() else { break };
        for (f, target) in found.iter_mut().zip(targets) {
            *f |= *target == t;
        }
    }
    found
}

/// `scan` from `redo()`; when it fails and `redo()` has moved since, the
/// failure goes to `discard` and the scan runs again from the new point.
/// A failure at an unmoved point is returned.
pub fn scan_from_redo<R, E>(
    mut redo: impl FnMut() -> u64,
    mut scan: impl FnMut(u64) -> Result<R, E>,
    mut discard: impl FnMut(E),
) -> Result<R, E> {
    let mut start = redo();
    loop {
        match scan(start) {
            Ok(r) => return Ok(r),
            Err(e) => {
                let now = redo();
                if now == start {
                    return Err(e);
                }
                discard(e);
                start = now;
            }
        }
    }
}
