//! First-frame sampling rules, independent of PostgreSQL.

/// Sample at byte zero, or at the next record after a nonzero byte offset.
/// The returned index identifies the sampled record's end in `ends`.
pub fn record_after(ends: &[usize], offset: usize) -> Option<(usize, usize)> {
    if offset == 0 {
        return (!ends.is_empty()).then_some((0, 0));
    }
    let index = ends.partition_point(|&end| end <= offset);
    ends.get(index + 1)?;
    Some((ends[index], index + 1))
}

pub fn first_positions(frame_bytes: usize, workers: usize, block: usize, budget: usize) -> usize {
    frame_bytes
        .div_ceil(block)
        .min(budget.div_ceil(workers.max(1)))
}

/// The bytes the runs write of an index: its `sampled` entries' bytes scaled
/// by the input's `size` over the sampled records' `record_bytes` (none
/// without sampled records).
pub fn index_bytes(sampled: usize, size: usize, record_bytes: usize) -> f64 {
    if record_bytes == 0 {
        return 0.0;
    }
    sampled as f64 * size as f64 / record_bytes as f64
}

/// The key ranges that hold `bytes` in `range_bytes` each, at least one.
pub fn ranges_of(bytes: f64, range_bytes: usize) -> usize {
    (bytes / range_bytes as f64).ceil().max(1.0) as usize
}

/// The largest range size at which the indexes of `bytes` get at least
/// `jobs` ranges between them (`ranges_of` each): `usize::MAX` when one
/// range each is that many already, 1 when no size gets that many.
pub fn largest_range_bytes(bytes: &[f64], jobs: usize) -> usize {
    let count =
        |range_bytes: usize| -> usize { bytes.iter().map(|&b| ranges_of(b, range_bytes)).sum() };
    if count(usize::MAX) >= jobs {
        return usize::MAX;
    }
    if count(1) < jobs {
        return 1;
    }
    // count(lo) >= jobs > count(hi): above the largest index, one range each
    let (mut lo, mut hi) = (1, bytes.iter().fold(0.0f64, |a, &b| a.max(b)) as usize + 1);
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if count(mid) >= jobs {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo
}

/// The `ranges` - 1 pivots that cut the sorted `entries` into shares of
/// equal `bytes` (what the runs write of each): pivot k is the last entry
/// the bytes before which do not pass k / `ranges` of them all.
/// Comparison and pivot construction belong to the caller's index semantics.
pub fn quantiles<T, P>(
    entries: &mut [T],
    ranges: usize,
    compare: impl FnMut(&T, &T) -> std::cmp::Ordering,
    bytes: impl FnMut(&T) -> usize,
    mut pivot: impl FnMut(&T) -> P,
) -> Vec<P> {
    assert!(ranges > 0);
    if entries.is_empty() {
        return Vec::new();
    }
    entries.sort_unstable_by(compare);
    // before[i]: the bytes of the entries before entry i
    let before: Vec<u128> = std::iter::once(0)
        .chain(entries.iter().map(bytes).scan(0, |sum, b| {
            *sum += b as u128;
            Some(*sum)
        }))
        .collect();
    let all = before[entries.len()];
    (1..ranges)
        .map(|k| {
            let share = k as u128 * all;
            let at = before.partition_point(|&b| b * ranges as u128 <= share) - 1;
            pivot(&entries[at.min(entries.len() - 1)])
        })
        .collect()
}

/// An index's pivot `images` into its slots, `slot(k)` giving slot k's
/// length and the room for its image.  A pivot longer than its room is not
/// written and ends them, nor are the later slots: they read as none, zeroed
/// (`zero_ranges`), and the index has the ranges of the pivots before it.
/// Such an entry is longer than a B-tree takes, so its row, loaded, ends the
/// load at the index build.
pub fn put_pivots<'i, 's>(
    images: impl IntoIterator<Item = &'i [u8]>,
    mut slot: impl FnMut(usize) -> (&'s mut u32, &'s mut [u8]),
) {
    for (k, image) in images.into_iter().enumerate() {
        let (len, room) = slot(k);
        let Some(room) = room.get_mut(..image.len()) else {
            return;
        };
        *len = image.len() as u32;
        room.copy_from_slice(image);
    }
}

/// Zero the `bytes` of the segment the leader lays the first frame's ranges
/// out in, before anything else: one carved from the
/// `min_dynamic_shared_memory` area keeps what a freed one left there, and
/// what the leader does not write (a slot past an index's last pivot, a
/// build no index starts) reads as none only when zero.
pub fn zero_ranges(bytes: &mut [u8]) {
    bytes.fill(0);
}

/// Check failed producers during the wait. The caller supplies pool checks
/// and latch waits; a producer failure must not leave the consumer waiting.
pub fn wait_all(
    workers: usize,
    mut ready: impl FnMut(usize) -> bool,
    mut check: impl FnMut(),
    mut wait: impl FnMut(),
) {
    while (0..workers).any(|i| !ready(i)) {
        check();
        wait();
    }
}
