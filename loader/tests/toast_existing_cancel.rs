//! A load cancelled while it passes a run of chunk_ids already in the TOAST
//! index (toast_existing.rs: the OID counter put back at the first load's
//! first chunk_id) ends there with the cancel's ERROR, as GetNewOidWithIndex
//! does at its next candidate: the sweeps of the leader (`IdPool::cut`) and
//! of the window (`ChunkIds::advance`) check for interrupts at every page of
//! the TOAST index they read, the close's catch-up of the OID counter
//! (`ChunkIdSource::close`) at every OID.

mod pg_mock;

use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::Mutex;

use pg_mock::heap::index_reads;
use pg_mock::parallel::in_own_backend;
use pg_mock::toast::{chunks, next_oid, wrap_oid_counter};
use pgrx::PgSqlErrorCode;
use ppbl_ring::chunk_ids::count_steps;

/// The first load's first chunk_id.
static FIRST: AtomicU32 = AtomicU32::new(0);
/// What the cancel waits for: a measure at a value.
static CANCEL_AT: Mutex<(fn() -> u64, u64)> = Mutex::new((index_reads as fn() -> u64, 0));

/// The OID counter's steps from the first load's first chunk_id.
fn counter_steps() -> u64 {
    count_steps(FIRST.load(Relaxed), next_oid())
}

fn reached() -> bool {
    let (measure, at) = *CANCEL_AT.lock().unwrap();
    measure() >= at
}

#[test]
fn a_load_is_cancelled_while_it_passes_the_chunk_ids_in_the_toast_index() {
    let cancelled = PgSqlErrorCode::ERRCODE_QUERY_CANCELED as i32;
    // the first loads, on an empty TOAST index, read none of its pages;
    // the second load's sweep reads 102 pages (two to open the index, one for
    // each of the 100 chunk_ids it passes), its window's 102 more; its 100
    // values take the counter to 101 steps, its close to 102, the catch-up
    // to 200
    let cases = [
        (index_reads as fn() -> u64, 50),
        (index_reads, 150),
        (counter_steps, 150),
    ];
    let mut ends = Vec::new();
    for (measure, at) in cases {
        let _dir = pg_mock::file::DataDir::new();
        pg_mock::rel::set_table(pg_mock::texts::table(0));
        if let Err(error) = pg_mock::texts::load(&[]) {
            panic!("the first load failed: {}", error.message);
        }
        let first_id = chunks().iter().map(|c| c.0).min().unwrap();
        FIRST.store(first_id, Relaxed);
        wrap_oid_counter(0, first_id);
        *CANCEL_AT.lock().unwrap() = (measure, at);
        let ended = in_own_backend(|| {
            pg_mock::elog::cancel_when(reached);
            let called = pg_mock::texts::load(&[]);
            std::fs::write("reports", measure().to_string()).unwrap();
            // 3 for the cancel's ERROR, 2 for anything else
            2 + i32::from(called.is_err_and(|e| e.code == cancelled))
        });
        ends.push((ended, std::fs::read_to_string("reports").unwrap()));
    }
    let want: Vec<_> = cases.iter().map(|&(_, at)| (3, at.to_string())).collect();
    assert_eq!(ends, want, "the exit code, and the measure at the cancel");
}
