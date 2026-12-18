//! The writes of a batch of index pages: runs of consecutive blocks within
//! one segment file, each written in one call.

use std::ops::Range;

/// For each run of the `n` sorted blocks (`block(k)`) that are consecutive
/// within one segment file of `segment_blocks`: `write(its first block, its
/// positions)`.
pub fn write_runs(
    n: usize,
    block: impl Fn(usize) -> u32,
    segment_blocks: u32,
    mut write: impl FnMut(u32, Range<usize>),
) {
    let mut i = 0;
    while i < n {
        let start = block(i);
        let mut j = i + 1;
        while j < n
            && block(j) == start + (j - i) as u32
            && !block(j).is_multiple_of(segment_blocks)
        {
            j += 1;
        }
        write(start, i..j);
        i = j;
    }
}
