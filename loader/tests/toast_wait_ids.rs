//! A load out of free chunk_ids on the OID ring (the probe feature's entry
//! point `probe_leave_chunk_ids(0)`) waits as GetNewOidWithIndex does
//! (toast_writer.rs `wait_for_free_chunk_ids`): one LOG, `still searching for
//! an unused OID in relation "<the TOAST table>"`, then it waits on until the
//! backend is cancelled or terminated (pg_mock/elog.rs), in a backend of its
//! own (a forked process).  The leader of a pool out of them logs the same
//! once and goes on serving its workers (load.rs `serve_requests`): the ERROR
//! of a worker in the meantime is the load's.
#![cfg(feature = "probe")]

mod pg_mock;

use std::sync::atomic::{AtomicUsize, Ordering};

use pg_mock::elog::take_searches;
use pg_mock::parallel::in_own_backend;
use pgrx::{pg_sys, PgSqlErrorCode};

/// The CHECK_FOR_INTERRUPTS of the wait so far.
static CHECKS: AtomicUsize = AtomicUsize::new(0);

/// The signal, once the wait has gone round three times; the LOGs of the
/// search so far go to the file `reports` for the test to read.
fn after_three_waits() -> bool {
    if CHECKS.fetch_add(1, Ordering::Relaxed) < 3 {
        return false;
    }
    std::fs::write("reports", take_searches()).unwrap();
    true
}

/// In worker 1 (its number in `bgw_extra`, worker_pool.rs `worker_main`),
/// once it has gone round its wait for chunk_ids a while.
fn worker_1_waited() -> bool {
    // SAFETY: set in a worker's process (pg_mock/parallel.rs), null in the
    // leader's.
    let worker = unsafe { pg_sys::MyBgworkerEntry.as_ref() };
    worker.is_some_and(|w| w.bgw_extra[..4] == 1i32.to_ne_bytes().map(|b| b as std::ffi::c_char))
        && CHECKS.fetch_add(1, Ordering::Relaxed) >= 100
}

#[test]
fn a_load_out_of_chunk_ids_logs_once_and_waits_for_an_interrupt_or_an_error() {
    pg_mock::rel::set_table(pg_mock::texts::table(0));
    let log = format!(
        "{} still searching for an unused OID in relation \"pg_toast_16384\"",
        pg_sys::LOG
    );
    let cancelled = PgSqlErrorCode::ERRCODE_QUERY_CANCELED as i32;
    // the exit code: 1 for the FATAL, 3 for the cancel's ERROR, 2 for anything
    // else
    for (signal, code) in [
        (pg_mock::elog::terminate_when as fn(fn() -> bool), 1),
        (pg_mock::elog::cancel_when, 3),
    ] {
        // a directory each: the terminated load's loadstatus file stays
        let _dir = pg_mock::file::DataDir::new();
        let ended = in_own_backend(|| {
            signal(after_three_waits);
            let called = pg_mock::texts::load_leaving(0, &[]);
            2 + i32::from(called.is_err_and(|e| e.code == cancelled))
        });
        assert_eq!(ended, code, "the wait ends by the interrupt");
        assert_eq!(std::fs::read_to_string("reports").unwrap(), log);
    }
    // a load of two workers out of chunk_ids at their first value, worker 1
    // cancelled while it waits: the load's ERROR and the leader's LOGs
    let _dir = pg_mock::file::DataDir::new();
    let ended = in_own_backend(|| {
        pg_mock::elog::cancel_when(worker_1_waited);
        let called = pg_mock::texts::load_leaving(0, &["PARALLEL_WORKERS=2"]);
        pg_mock::parallel::remove_segments();
        std::fs::write("reports", take_searches()).unwrap();
        2 + i32::from(called.is_err_and(|e| {
            e.code == cancelled && e.message == "canceling statement due to user request"
        }))
    });
    assert_eq!(ended, 3, "worker 1's ERROR, as it raised it");
    assert_eq!(std::fs::read_to_string("reports").unwrap(), log);
}
