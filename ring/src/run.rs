//! Input ranges of runs made from consecutive seek.zst frames, and whether
//! a sorted run follows the one before it in key order.

use std::num::NonZeroUsize;
use std::ops::Range;

#[derive(Debug, PartialEq, Eq)]
pub struct Run {
    pub frames: Range<usize>,
    pub records: Range<u64>,
}

/// The frames holding `records` rows at `per_frame` rows a frame, at least one:
/// RUN_RECORDS resolved.
pub fn frames_for_records(records: u64, per_frame: u64) -> NonZeroUsize {
    NonZeroUsize::new((records.div_ceil(per_frame.max(1)) as usize).max(1))
        .expect("at least one frame per run")
}

/// The frames of a run when RUN_RECORDS is unset: the sort budget over the
/// largest frame's decoded bytes, at least one.
pub fn choose_run_frames(budget: usize, frame_bytes: usize) -> NonZeroUsize {
    NonZeroUsize::new((budget / frame_bytes.max(1)).max(1)).expect("at least one frame per run")
}

/// Partition a worker's frames into runs, with zero-based record ranges.
pub fn plan_runs(
    frames: Range<usize>,
    per_frame: u64,
    total_records: u64,
    frames_per_run: NonZeroUsize,
) -> impl Iterator<Item = Run> {
    let end = frames.end;
    let k = frames_per_run.get();
    frames.step_by(k).map(move |start| {
        let end = start.saturating_add(k).min(end);
        Run {
            frames: start..end,
            records: crate::frames::first_record(start, per_frame).min(total_records)
                ..crate::frames::first_record(end, per_frame).min(total_records),
        }
    })
}

/// Whether an index's sorted run follows the process's run of it before in
/// key order, so a merge can read the two as one input: `order` is that
/// run's last entry against this one's first (key, then TID), `equal_keys`
/// whether their keys are equal.  A unique index's runs do not follow at
/// equal keys: the merge checks equal keys only between its inputs.
pub fn follows(order: std::cmp::Ordering, unique: bool, equal_keys: bool) -> bool {
    order.is_lt() && !(unique && equal_keys)
}
