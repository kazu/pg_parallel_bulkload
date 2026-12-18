//! A pool of workers on the last free chunk_ids of the OID ring (the probe
//! feature's entry point `probe_leave_chunk_ids`): a worker out of its window
//! waits for what another leaves of its own (toast_writer.rs `drop_taken`,
//! `close`), which the leader grants it (load.rs `serve_requests`), and the
//! load's 100 values take the 100 ids left without the LOG of a search.
#![cfg(feature = "probe")]

mod pg_mock;

use pg_mock::filter::FILTER;
use pg_mock::parallel::in_own_backend;
use pg_mock::toast::{chunks, next_oid, wrap_oid_counter};

#[test]
fn a_pools_workers_share_the_last_free_chunk_ids() {
    let _dir = pg_mock::file::DataDir::new();
    pg_mock::rel::set_table(pg_mock::texts::table(0));
    // a worker never granted the ids left would wait on
    let ended = in_own_backend(|| {
        // other sessions took the OIDs of the ring swept: after the sweep's
        // start, the counter is further below it than the load's values take
        // it on, and the load's close catches it up to just below it
        wrap_oid_counter(1, next_oid() - 1000);
        let loaded = pg_mock::texts::load_leaving(100, &[FILTER, "PARALLEL_WORKERS=2"]);
        pg_mock::parallel::remove_segments();
        let error = loaded.err().map_or_else(String::new, |e| e.message);
        std::fs::write("reports", pg_mock::elog::take_searches() + &error).unwrap();
        0
    });
    assert_eq!(ended, 0, "the backend's exit code");
    assert_eq!(
        std::fs::read_to_string("reports").unwrap(),
        "",
        "the LOG of a search, the load's ERROR"
    );
    assert_eq!(chunks().len(), 200, "two chunks of each value");
}
