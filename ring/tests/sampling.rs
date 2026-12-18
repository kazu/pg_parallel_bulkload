use ppbl_ring::sampling::{
    first_positions, index_bytes, largest_range_bytes, put_pivots, quantiles, ranges_of, wait_all,
    zero_ranges,
};

fn index_ranges(sampled: usize, size: usize, record_bytes: usize, range_bytes: usize) -> usize {
    ranges_of(index_bytes(sampled, size, record_bytes), range_bytes)
}
use std::cell::Cell;

/// bench.packed's six indexes (PK, ts, key15, key14, key20, n1): 40, 40,
/// 56, 56, 72 and 32 bytes of run per row
fn packed(rows: f64) -> [f64; 6] {
    [40.0, 40.0, 56.0, 56.0, 72.0, 32.0].map(|b| b * rows)
}

fn total_ranges(bytes: &[f64], range_bytes: usize) -> usize {
    bytes.iter().map(|&b| ranges_of(b, range_bytes)).sum()
}

#[test]
fn the_largest_range_size_that_gives_the_jobs_their_ranges() {
    const MIB64: usize = 64 << 20;
    // 1 GiB of bench.packed: 7 ranges at 64 MiB for 16 processes
    let gib1 = packed(1_196_063.0);
    assert_eq!(total_ranges(&gib1, MIB64), 7);
    // just under key20 / 3: key20 takes its fourth range, 16 in all
    let size = largest_range_bytes(&gib1, 16);
    assert_eq!(size, 28_705_511);
    assert_eq!(total_ranges(&gib1, size), 16);
    assert_eq!(total_ranges(&gib1, size + 1), 15);
    // 8 GiB: 44 at 64 MiB already; the size for 16 is above 64 MiB
    let gib8 = packed(9_559_859.0);
    assert_eq!(total_ranges(&gib8, MIB64), 44);
    assert!(largest_range_bytes(&gib8, 16) > MIB64);
}

#[test]
fn one_range_each_or_one_byte_each_bound_the_range_size() {
    // as many indexes as jobs: no limit
    assert_eq!(largest_range_bytes(&[10.0, 20.0], 2), usize::MAX);
    assert_eq!(largest_range_bytes(&[10.0, 20.0], 1), usize::MAX);
    assert_eq!(largest_range_bytes(&[], 0), usize::MAX);
    // fewer bytes than jobs: one byte a range
    assert_eq!(largest_range_bytes(&[2.0, 3.0], 16), 1);
    // an index with no bytes keeps its one range
    assert_eq!(largest_range_bytes(&[0.0, 100.0], 5), 33);
    assert_eq!(total_ranges(&[0.0, 100.0], 33), 5);
    assert_eq!(total_ranges(&[0.0, 100.0], 34), 4);
}

#[test]
fn each_index_gets_the_ranges_its_own_bytes_fill() {
    // sampled 100 bytes of entries from 10 bytes of records, of 1000 input bytes
    assert_eq!(index_ranges(100, 1000, 10, 2500), 4);
    assert_eq!(index_ranges(100, 1000, 10, 2499), 5);
    // a small index of the same table: its own count, no floor from the large one
    assert_eq!(index_ranges(5, 1000, 10, 2500), 1);
    assert_eq!(index_ranges(30, 1000, 10, 2500), 2);
    // no sampled entries, or no sampled records: one range
    assert_eq!(index_ranges(0, 1000, 10, 2500), 1);
    assert_eq!(index_ranges(100, 1000, 0, 2500), 1);
}

#[test]
fn supplied_record_ends_preserve_sample_positions_including_zero() {
    for data in [&b"a\nbb\nccc\n"[..], &b"a\nbb"[..], &b"one"[..]] {
        let mut ends: Vec<_> = data
            .iter()
            .enumerate()
            .filter_map(|(i, &b)| (b == b'\n').then_some(i + 1))
            .collect();
        if ends.last().copied() != Some(data.len()) {
            ends.push(data.len());
        }
        for offset in 0..data.len() {
            assert_eq!(
                ppbl_ring::sampling::record_after(&ends, offset).map(|(start, _)| start),
                ppbl_ring::csv::record_start_after(data, offset),
            );
        }
    }
}

#[test]
fn sample_budget_is_divided_between_workers_and_bounded_by_the_first_frame() {
    assert_eq!(first_positions(0, 8, 4096, 256), 0);
    assert_eq!(first_positions(1 << 20, 1, 4096, 256), 256);
    assert_eq!(first_positions(1 << 20, 8, 4096, 256), 32);
    assert_eq!(first_positions(17, 8, 4096, 256), 1);
    assert_eq!(first_positions(1 << 20, 3, 4096, 256), 86);
}

#[test]
fn index_comparison_and_pivot_formation_are_delegated() {
    let mut keys = [2, 9, 1, 7, 5, 3, 8, 4];
    let copied = Cell::new(0);
    let pivots = quantiles(
        &mut keys,
        4,
        |a, b| b.cmp(a),
        |_| 1,
        |key| {
            copied.set(copied.get() + 1);
            format!("pivot:{key}")
        },
    );
    assert_eq!(pivots, ["pivot:7", "pivot:4", "pivot:2"]);
    assert_eq!(copied.get(), 3);
    assert_eq!(
        quantiles(&mut [5, 5], 4, i32::cmp, |_| 1, |k| *k),
        [5, 5, 5]
    );
    let none = quantiles(
        &mut [] as &mut [i32],
        8,
        i32::cmp,
        |_| 1,
        |_| panic!("no entry"),
    );
    assert!(none.is_empty());
}

#[test]
fn pivots_cut_the_entries_bytes_into_equal_shares() {
    // keys 0..10 whose entries are 3 bytes below 5 and 1 byte from 5: 20 bytes
    let bytes = |k: &u32| if *k < 5 { 3 } else { 1 };
    let mut keys: Vec<u32> = (0..10).rev().collect();
    // two ranges: below 3 (9 bytes) and from 3 (11); by count, 5 (15 and 5)
    assert_eq!(quantiles(&mut keys, 2, u32::cmp, bytes, |k| *k), [3]);
    // four ranges: each cut at the last entry the bytes before which do not
    // pass k × 20 / 4 (5, 10, 15): 3, 6, 6 and 5 bytes; by count 2, 5, 7
    let shares = quantiles(&mut keys, 4, u32::cmp, bytes, |k| *k);
    assert_eq!(shares, [1, 3, 5]);
}

#[test]
fn coordinator_waits_for_every_worker_and_checks_failures() {
    let ready = Cell::new(0);
    let checks = Cell::new(0);
    wait_all(
        3,
        |i| i < ready.get(),
        || checks.set(checks.get() + 1),
        || ready.set(ready.get() + 1),
    );
    assert_eq!(checks.get(), 3);
    let failed = std::panic::catch_unwind(|| {
        wait_all(
            2,
            |i| i == 0,
            || panic!("worker failed"),
            || panic!("must report failure before waiting"),
        );
    })
    .unwrap_err();
    assert_eq!(failed.downcast_ref::<&str>(), Some(&"worker failed"));
}

/// put_pivots of `images` into 4 slots of 3 bytes' room, each 7s and length
/// 7 before: the slots after
fn pivot_slots(images: &[&[u8]]) -> Vec<(u32, Vec<u8>)> {
    let mut slots = vec![(7, vec![7; 3]); 4];
    let mut each: Vec<_> = slots
        .iter_mut()
        .map(|(len, room)| Some((len, room.as_mut_slice())))
        .collect();
    put_pivots(images.iter().copied(), |k| {
        each[k].take().expect("each slot once")
    });
    slots
}

#[test]
fn pivots_go_into_their_slots_with_their_lengths() {
    assert_eq!(
        pivot_slots(&[b"a", b"bcd"]),
        [
            (1, vec![b'a', 7, 7]),
            (3, b"bcd".to_vec()),
            (7, vec![7; 3]),
            (7, vec![7; 3])
        ]
    );
}

#[test]
fn a_pivot_longer_than_its_slot_is_not_written_and_ends_them() {
    assert_eq!(
        pivot_slots(&[b"a", b"bcde", b"f"]),
        [
            (1, vec![b'a', 7, 7]),
            (7, vec![7; 3]),
            (7, vec![7; 3]),
            (7, vec![7; 3])
        ]
    );
}

#[test]
fn the_ranges_segment_is_zeroed_over_what_a_freed_one_left() {
    let mut segment = [7u8; 5];
    zero_ranges(&mut segment);
    assert_eq!(segment, [0; 5]);
}
