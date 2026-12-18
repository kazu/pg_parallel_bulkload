//! Two loads into the table, the OID counter put at 2^32 - 1 before each
//! (other sessions took the rest of the 2^32 OIDs;
//! `pg_mock::toast::wrap_oid_counter`): the second's sweep starts at the
//! first's chunk_id 2^32 - 1 in the TOAST index and goes on from
//! FirstNormalObjectId past the first's other chunk_ids, so every chunk_id is
//! an OID of the ring and every chunk keeps a (chunk_id, chunk_seq) of its
//! own, as pg_bulkload's do.

mod pg_mock;

use pg_mock::toast::{chunks, wrap_oid_counter};
use ppbl_ring::chunk_ids::FIRST_NORMAL_OID;

#[test]
fn a_load_passes_the_chunk_ids_in_the_toast_index_up_to_2_32() {
    // one process, then a pool of two workers (pg_mock/parallel.rs)
    for extra in [&[][..], &["PARALLEL_WORKERS=2"][..]] {
        let dir = pg_mock::file::DataDir::new();
        pg_mock::rel::set_table(pg_mock::texts::table(0));
        for load in ["first", "second"] {
            wrap_oid_counter(0, u32::MAX);
            if let Err(error) = pg_mock::texts::load(extra) {
                panic!("the {load} load failed: {}", error.message);
            }
        }
        let all = chunks();
        assert_eq!(all.len(), 400, "two chunks of each value of both loads");
        let least = all.iter().map(|c| c.0).min().unwrap();
        assert!(least >= FIRST_NORMAL_OID, "the least chunk_id {least}");
        drop(dir);
    }
    pg_mock::parallel::remove_segments();
}
