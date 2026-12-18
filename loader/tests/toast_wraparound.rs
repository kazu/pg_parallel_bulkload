//! A load during which other sessions take the rest of the 2^32 OIDs, and
//! the counter comes back to just before the first one the load took
//! (`pg_mock::toast::wrap_oid_counter`): the load's new TOAST values keep
//! chunk_ids of their own, as pg_bulkload's do.  The TOAST index has none of
//! the load's values until its end.

mod pg_mock;

use std::sync::atomic::Ordering;

use pg_mock::filter::{CALLS, FILTER};
use pg_mock::toast::{chunks, next_oid, wrap_oid_counter};

#[test]
fn a_loads_chunk_ids_stay_distinct_past_an_oid_wraparound() {
    // one process, then a pool of two workers (pg_mock/parallel.rs), then the
    // two with a FILTER the leader runs as it forms the rows (pg_mock/filter.rs)
    for extra in [
        &[][..],
        &["PARALLEL_WORKERS=2"][..],
        &[FILTER, "PARALLEL_WORKERS=2"][..],
    ] {
        // after 10 of the load's 100 values
        wrap_oid_counter(10, next_oid() - 1);
        let dir = pg_mock::file::DataDir::new();
        pg_mock::rel::set_table(pg_mock::texts::table(0));
        let loaded = pg_mock::texts::load(extra);
        assert_eq!(chunks().len(), 200, "two chunks of each value");
        if let Err(error) = loaded {
            panic!("the load failed: {}", error.message);
        }
        drop(dir);
    }
    assert_eq!(
        CALLS.load(Ordering::Relaxed),
        100,
        "the leader ran the FILTER on every row"
    );
    pg_mock::parallel::remove_segments();
}
