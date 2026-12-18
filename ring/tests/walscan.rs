use std::cell::{Cell, RefCell};

use ppbl_ring::walscan::{find_truncated, pages_to_log, scan_from_redo};

/// `pages_to_log` with a scan that reports `cut`; whether the scan ran.
fn decide(loaded: &[u64], wal_since_redo: u64, cut: Vec<bool>) -> (Vec<bool>, bool) {
    let scanned = Cell::new(false);
    let out = pages_to_log(loaded, wal_since_redo, || {
        scanned.set(true);
        cut
    });
    (out, scanned.get())
}

#[test]
fn pages_to_log_logs_every_relation_without_scanning_when_the_pages_are_fewer_than_the_wal() {
    assert_eq!(
        decide(&[8192, 16384], 100_000, vec![false, false]),
        (vec![true, true], false)
    );
}

#[test]
fn pages_to_log_logs_without_scanning_when_the_pages_are_as_many_bytes_as_the_wal() {
    assert_eq!(
        decide(&[8192, 8192], 16384, vec![false, false]),
        (vec![true, true], false)
    );
}

#[test]
fn pages_to_log_logs_the_relations_the_scan_finds_cut_when_the_pages_outnumber_the_wal() {
    assert_eq!(
        decide(&[8192, 16384], 16384, vec![false, true]),
        (vec![false, true], true)
    );
    assert_eq!(
        decide(&[1 << 30], 1 << 20, vec![false]),
        (vec![false], true)
    );
}

#[test]
fn find_truncated_marks_each_target_a_record_cuts() {
    let found = find_truncated(&[1, 2, 3], [7, 3, 7, 1].into_iter());
    assert_eq!(found, vec![true, false, true]);
}

#[test]
fn find_truncated_is_all_false_without_records() {
    let found = find_truncated(&[1, 2], std::iter::empty());
    assert_eq!(found, vec![false, false]);
}

#[test]
fn find_truncated_stops_reading_once_every_target_is_marked() {
    let read = RefCell::new(0);
    let records = [2, 1, 9, 9]
        .into_iter()
        .inspect(|_| *read.borrow_mut() += 1);
    let found = find_truncated(&[1, 2], records);
    assert_eq!(found, vec![true, true]);
    assert_eq!(*read.borrow(), 2);
}

/// `scan_from_redo` over a redo point that reads `redo` in turn (the last
/// value repeats) and a scan that returns `results` in turn; the starts the
/// scan got and the failures it dropped.
fn run(
    redo: &[u64],
    results: Vec<Result<bool, &'static str>>,
) -> (Result<bool, &'static str>, Vec<u64>, Vec<&'static str>) {
    let redo_reads = RefCell::new(0);
    let starts = RefCell::new(Vec::new());
    let dropped = RefCell::new(Vec::new());
    let mut results = results.into_iter();
    let out = scan_from_redo(
        || {
            let mut n = redo_reads.borrow_mut();
            let v = redo[(*n).min(redo.len() - 1)];
            *n += 1;
            v
        },
        |start| {
            starts.borrow_mut().push(start);
            results.next().unwrap()
        },
        |e| dropped.borrow_mut().push(e),
    );
    (out, starts.into_inner(), dropped.into_inner())
}

#[test]
fn scan_from_redo_returns_the_first_scan() {
    let (out, starts, dropped) = run(&[100], vec![Ok(true)]);
    assert_eq!(out, Ok(true));
    assert_eq!(starts, vec![100]);
    assert!(dropped.is_empty());
}

#[test]
fn scan_from_redo_fails_when_the_redo_point_did_not_move() {
    let (out, starts, dropped) = run(&[100], vec![Err("gone")]);
    assert_eq!(out, Err("gone"));
    assert_eq!(starts, vec![100]);
    assert!(dropped.is_empty());
}

#[test]
fn scan_from_redo_rescans_from_a_moved_redo_point() {
    let (out, starts, dropped) = run(&[100, 300], vec![Err("gone"), Ok(false)]);
    assert_eq!(out, Ok(false));
    assert_eq!(starts, vec![100, 300]);
    assert_eq!(dropped, vec!["gone"]);
}

#[test]
fn scan_from_redo_fails_when_a_rescan_fails_at_the_same_point() {
    let (out, starts, dropped) = run(&[100, 300], vec![Err("gone"), Err("bad")]);
    assert_eq!(out, Err("bad"));
    assert_eq!(starts, vec![100, 300]);
    assert_eq!(dropped, vec!["gone"]);
}
