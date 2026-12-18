use std::cell::Cell;
use std::sync::Arc;
use std::thread;

use ppbl_ring::pool::{loading, register_prefix, Handover, StartGate};

#[test]
fn every_worker_is_registered_while_there_is_room() {
    let mut asked = Vec::new();
    let all = register_prefix(4, |i| {
        asked.push(i);
        true
    });
    assert_eq!(all, 4);
    assert_eq!(asked, vec![0, 1, 2, 3]);
}

#[test]
fn registering_stops_at_the_first_worker_there_is_no_room_for() {
    let mut asked = Vec::new();
    let some = register_prefix(8, |i| {
        asked.push(i);
        i < 3
    });
    assert_eq!(some, 3);
    // nothing asked past the refusal: the workers stay 0..k
    assert_eq!(asked, vec![0, 1, 2, 3]);
    assert_eq!(register_prefix(8, |_| false), 0);
}

#[test]
fn all_registered_keep_the_counts_asked_for() {
    // N loading of a pool of P = max(N, M) processes
    assert_eq!(loading(16, 16), 16);
    assert_eq!(loading(4, 16), 4);
    // fewer registered: the first of them load, no merge-only process is left
    assert_eq!(loading(16, 9), 9);
    assert_eq!(loading(4, 3), 3);
}

#[test]
fn a_gate_opened_first_lets_the_worker_through_without_waiting() {
    let gate = StartGate::default();
    let set = Cell::new(None);
    gate.open(|l| set.set(Some(l)));
    assert_eq!(set.get(), None);
    gate.pass(7, || panic!("waited at an open gate"));
}

#[test]
fn a_worker_waiting_first_is_woken_through_its_latch() {
    let gate = StartGate::default();
    let set = Cell::new(None);
    let waits = Cell::new(0);
    gate.pass(7, || {
        waits.set(waits.get() + 1);
        // the leader opens while the worker waits
        gate.open(|l| set.set(Some(l)));
    });
    assert_eq!(waits.get(), 1);
    assert_eq!(set.get(), Some(7));
}

#[test]
fn a_worker_thread_always_passes_once_the_leader_opens() {
    // either the leader sees the latch and wakes the worker, or the worker
    // sees the gate open: never neither, whichever runs first
    for _ in 0..500 {
        let gate = Arc::new(StartGate::default());
        let worker = {
            let gate = gate.clone();
            thread::spawn(move || gate.pass(1, thread::park))
        };
        gate.open(|_| worker.thread().unpark());
        worker.join().expect("the worker passed");
    }
}

#[test]
fn a_handover_opened_first_gives_its_handle_without_waiting() {
    let handover = Handover::default();
    handover.open(7);
    assert_eq!(handover.pass(|| panic!("waited at an open handover")), 7);
}

#[test]
fn a_process_waits_until_the_leader_gives_the_handle() {
    let handover = Handover::default();
    let waits = Cell::new(0);
    let handle = handover.pass(|| {
        waits.set(waits.get() + 1);
        if waits.get() == 3 {
            handover.open(42);
        }
    });
    assert_eq!((handle, waits.get()), (42, 3));
}

#[test]
fn a_process_thread_always_gets_the_handle_given_with_go() {
    for i in 1..=500 {
        let handover = Arc::new(Handover::default());
        let process = {
            let handover = handover.clone();
            thread::spawn(move || handover.pass(thread::yield_now))
        };
        handover.open(i);
        assert_eq!(process.join().expect("the process passed"), i);
    }
}
