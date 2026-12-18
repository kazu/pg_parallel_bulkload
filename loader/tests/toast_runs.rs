//! A load whose sweep of the OID ring passes 2^32 - 1 (the counter put there
//! with `pg_mock::toast::wrap_oid_counter`): a process's chunk_ids grow until
//! they go on from FirstNormalObjectId.  The TOAST index's entries go to its
//! runs unsorted, in the order the values come, so the run is cut where the
//! chunk_ids go down: the index gets every chunk in (chunk_id, chunk_seq)
//! order.

mod pg_mock;

use pg_mock::index::leaf_entries_of;
use pg_mock::rel::Table;
use pg_mock::toast::{index_entry, wrap_oid_counter, TOAST_INDEXES};
use pgrx::pg_sys::{self, Oid};

#[test]
fn chunks_past_an_oid_wraparound_go_to_the_toast_index_in_order() {
    // one process, then a pool of two workers (pg_mock/parallel.rs)
    for extra in [&[][..], &["PARALLEL_WORKERS=2"][..]] {
        // the load's first chunk_id is 2^32 - 1, its second FirstNormalObjectId
        wrap_oid_counter(0, u32::MAX);
        let table = Table {
            // beside its index, a ready invalid one: the chunks go to both
            invalid_toast_index: Some(true),
            ..pg_mock::texts::table(0)
        };
        let dir = pg_mock::texts::load_and_check(table, extra);
        for oid in TOAST_INDEXES {
            let leaf = leaf_entries_of(index_entry(Oid::from(oid)).expect("a TOAST index"));
            assert_eq!(leaf.len(), 200, "index {oid} has every chunk");
            // chunk_id is an OID: unsigned
            let keys: Vec<(u32, i32)> = leaf.iter().map(|(k, _)| (k[0] as u32, k[1])).collect();
            let unordered = keys.windows(2).find(|w| w[0] >= w[1]);
            assert!(
                unordered.is_none(),
                "index {oid} is in (chunk_id, chunk_seq) order: {unordered:?}, {extra:?}"
            );
            for id in [u32::MAX, pg_sys::FirstNormalObjectId] {
                assert!(
                    keys.iter().any(|k| k.0 == id),
                    "index {oid} has the chunk_id {id}"
                );
            }
        }
        drop(dir);
    }
    pg_mock::parallel::remove_segments();
}
