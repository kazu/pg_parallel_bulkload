//! A load into a table whose TOAST table has, beside its index, the invalid
//! index a failed REINDEX CONCURRENTLY of it leaves, ready or not
//! (`Table::invalid_toast_index`, pg_mock/toast.rs), as pg_bulkload loads
//! it: the load ends without an ERROR, neither index is rebuilt (index.c
//! refuses to reindex the invalid one), and toast_save_datum puts each chunk
//! into every ready index of the TOAST table, the invalid one too
//! (toast_internals.c); one not ready keeps its file as it was.

mod pg_mock;

use pg_mock::index::{has_file, leaf_entries_of, reindexed};
use pg_mock::rel::Table;
use pg_mock::toast::{index_entry, TOAST_INDEXES, TOAST_INDEX_CCNEW};
use pgrx::pg_sys::Oid;

fn assert_not_rebuilt() {
    let rebuilt = reindexed();
    for oid in TOAST_INDEXES {
        assert!(!rebuilt.contains(&oid), "index {oid} is not rebuilt");
    }
}

#[test]
fn each_ready_toast_index_gets_the_chunks_as_pg_bulkload_puts_them() {
    // one process, then a pool of two workers (pg_mock/parallel.rs); the
    // invalid index not ready (the REINDEX failed before building it), then ready
    for (extra, ready) in [&[][..], &["PARALLEL_WORKERS=2"][..]]
        .into_iter()
        .flat_map(|extra| [false, true].map(|ready| (extra, ready)))
    {
        let table = Table {
            invalid_toast_index: Some(ready),
            ..pg_mock::texts::table(0)
        };
        let dir = pg_mock::texts::load_and_check(table, extra);
        assert_not_rebuilt();
        // each chunk's (chunk_id, chunk_seq) and TID, in the indexes' order
        let mut chunks = Vec::new();
        for (block, page) in pg_mock::toast::pages().iter().enumerate() {
            for (i, data) in pg_mock::page::tuple_data(page).into_iter().enumerate() {
                let int = |at: usize| i32::from_ne_bytes(data[at..at + 4].try_into().unwrap());
                chunks.push((vec![int(0), int(4)], (block as u32, i as u16 + 1)));
            }
        }
        chunks.sort();
        for oid in TOAST_INDEXES {
            let index = index_entry(Oid::from(oid)).expect("a TOAST index");
            if oid == TOAST_INDEX_CCNEW && !ready {
                // none before the load in the mock, as PostgreSQL's 0 bytes
                assert!(!has_file(index), "index {oid} keeps its file");
            } else {
                assert_eq!(
                    leaf_entries_of(index),
                    chunks,
                    "index {oid} has every chunk"
                );
            }
        }
        drop(dir);

        // values that stay in the table (numbers.csv's into a text column): no chunk
        let short = Table {
            toasted: true,
            invalid_toast_index: Some(ready),
            ..pg_mock::numbers::table(0)
        };
        pg_mock::numbers::load_and_check(short, extra);
        assert_not_rebuilt();
    }
    pg_mock::parallel::remove_segments();
}
