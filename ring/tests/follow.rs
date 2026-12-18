use std::cell::Cell;

use ppbl_ring::follow::{follow_builds, order_builds};

type Calls = Vec<(usize, usize)>;

/// follow_builds over builds where build b is done once `wait` has been
/// called done_at[b] times: what after_build and built got, each with the
/// waits by then, and the waits when it returned.
fn follow(done_at: &[usize], order: &[usize]) -> (Calls, Calls, usize) {
    let waits = Cell::new(0);
    let mut followed = Vec::new();
    let mut built = Vec::new();
    follow_builds(
        done_at.len(),
        order.iter().copied(),
        |b| waits.get() >= done_at[b],
        || waits.set(waits.get() + 1),
        |b| followed.push((b, waits.get())),
        |b| built.push((b, waits.get())),
    );
    (followed, built, waits.get())
}

#[test]
fn each_build_of_the_order_is_followed_once_it_is_done_in_order() {
    let (followed, _, _) = follow(&[3, 1, 4], &[1, 0, 2]);
    assert_eq!(followed, vec![(1, 1), (0, 3), (2, 4)]);
}

#[test]
fn every_build_is_built_once_as_soon_as_it_is_done_in_the_order_or_not() {
    let (followed, built, _) = follow(&[4, 2, 1, 3], &[0]);
    assert_eq!(built, vec![(2, 1), (1, 2), (3, 3), (0, 4)]);
    assert_eq!(followed, vec![(0, 4)]);
}

#[test]
fn it_returns_only_once_every_build_is_done_even_with_no_order() {
    let (_, built, waits) = follow(&[1, 3], &[0]);
    assert_eq!(built, vec![(0, 1), (1, 3)]);
    assert_eq!(waits, 3);
    let (followed, built, waits) = follow(&[2, 5, 0], &[]);
    assert!(followed.is_empty());
    assert_eq!(built, vec![(2, 0), (0, 2), (1, 5)]);
    assert_eq!(waits, 5);
}

#[test]
fn order_builds_leaves_the_fixed_builds_in_their_places() {
    let order = order_builds(&[None, Some(3), None, Some(1), None]);
    assert_eq!(order, vec![0, 3, 2, 1, 4]);
}

#[test]
fn order_builds_puts_the_builds_with_fewer_ranges_first() {
    let order = order_builds(&[None, Some(4), Some(1), Some(3), Some(2)]);
    assert_eq!(order, vec![0, 2, 4, 3, 1]);
}

#[test]
fn order_builds_keeps_the_number_order_among_equal_ranges() {
    let order = order_builds(&[Some(2), Some(1), Some(2), Some(1)]);
    assert_eq!(order, vec![1, 3, 0, 2]);
}

#[test]
fn order_builds_keeps_the_order_when_every_build_is_fixed() {
    assert_eq!(order_builds(&[None, None, None]), vec![0, 1, 2]);
}
