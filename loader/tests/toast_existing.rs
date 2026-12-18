//! Two loads into the table, the OID counter put back at the first load's
//! first chunk_id before the second (other sessions took the rest of the
//! 2^32 OIDs; `pg_mock::toast::wrap_oid_counter`): the second's sweep passes
//! the first's chunk_ids in the TOAST index, so every chunk keeps a
//! (chunk_id, chunk_seq) of its own, as pg_bulkload's do.  The counter ends
//! past the second's chunk_ids, at most the windows the workers held further.

mod pg_mock;

use pg_mock::toast::{chunks, next_oid, wrap_oid_counter};
use ppbl_ring::chunk_ids::{count_steps, WINDOW_IDS};

#[test]
fn a_load_passes_the_chunk_ids_already_in_the_toast_index() {
    // one process, then a pool of two workers (pg_mock/parallel.rs)
    for (extra, workers) in [(&[][..], 0), (&["PARALLEL_WORKERS=2"][..], 2)] {
        let dir = pg_mock::file::DataDir::new();
        pg_mock::rel::set_table(pg_mock::texts::table(0));
        let start = next_oid();
        if let Err(error) = pg_mock::texts::load(extra) {
            panic!("the first load failed: {}", error.message);
        }
        let first = chunks();
        assert_eq!(first.len(), 200, "two chunks of each value");
        if workers == 0 {
            // alone and with no chunk_id in the index: the start's call, the
            // values' and the end's
            assert_eq!(next_oid(), start + 100 + 2);
        }
        let first_id = first.iter().map(|c| c.0).min().unwrap();
        wrap_oid_counter(0, first_id);
        if let Err(error) = pg_mock::texts::load(extra) {
            panic!("the second load failed: {}", error.message);
        }
        let all = chunks();
        assert_eq!(all.len(), 400, "two chunks of each value of both loads");
        let second: Vec<u32> = all.difference(&first).map(|c| c.0).collect();
        let end = count_steps(first_id, next_oid());
        assert!(
            second.iter().all(|&id| count_steps(first_id, id) < end),
            "the counter is past the second load's chunk_ids"
        );
        if workers == 0 {
            // the first load's 100 passed, the second's 100 taken
            assert_eq!(end, 200);
        } else {
            assert!(end <= 200 + workers * u64::from(WINDOW_IDS), "{end} steps");
        }
        drop(dir);
    }
    pg_mock::parallel::remove_segments();
}
