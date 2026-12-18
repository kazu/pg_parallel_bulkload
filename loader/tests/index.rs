//! Loads into a table with a B-tree index on its column (pg_mock/index.rs):
//! the loader gives the index a new relfilenumber and builds it by ranges
//! from the runs (merge.rs, link.rs).
//!
//! Into a permanent table, the index's pages go to WAL (`btree::needs_wal`).
//! Into a temporary table, none does; the index's file is the leader's
//! backend's (`btree::backend_of`), and nothing writes it back before the
//! commit, as PostgreSQL never fsyncs it (md.c).  Into an unlogged table, the
//! loader starts the write-back of the index's file (load.rs, `hand_built`).

mod pg_mock;

use pg_mock::index::{leaf_entries, INDEX};
use pg_mock::numbers::{load_and_check, table};
use pg_mock::rel::Table;
use pgrx::pg_sys;

fn indexed(persistence: u8) -> Table {
    Table {
        indexed: true,
        persistence,
        ..table(0)
    }
}

/// The index holds the rows' keys 1 to 1000 in order, each with its row's
/// heap TID, which follow the rows' order.
fn check_entries() {
    let entries = leaf_entries();
    let keys: Vec<i32> = entries.iter().map(|&(key, _)| key).collect();
    assert_eq!(keys, (1..=1000).collect::<Vec<_>>());
    assert!(entries.windows(2).all(|w| w[0].1 < w[1].1), "{entries:?}");
}

#[test]
fn an_index_is_logged_or_synced_as_its_table() {
    let new_index = INDEX + 1;
    pg_mock::xlog::logged_blocks();
    {
        let _dir = load_and_check(indexed(pg_sys::RELPERSISTENCE_PERMANENT), &[]);
        check_entries();
    }
    let logged: Vec<_> = pg_mock::xlog::logged_blocks()
        .into_iter()
        .filter(|&(relfilenumber, _)| relfilenumber == new_index)
        .collect();
    assert!(!logged.is_empty(), "the index's pages are in WAL");

    pg_mock::file::relation_paths();
    pg_mock::file::written_back();
    {
        let _dir = load_and_check(indexed(pg_sys::RELPERSISTENCE_TEMP), &[]);
        check_entries();
    }
    let logged: Vec<_> = pg_mock::xlog::logged_blocks()
        .into_iter()
        .filter(|&(relfilenumber, _)| relfilenumber == new_index)
        .collect();
    assert_eq!(logged, Vec::new(), "no page of a temporary index in WAL");
    let paths: Vec<_> = pg_mock::file::relation_paths()
        .into_iter()
        .filter(|&(relfilenumber, _)| relfilenumber == new_index)
        .collect();
    assert!(!paths.is_empty());
    assert!(paths.iter().all(|&(_, proc)| proc == 0), "{paths:?}");
    assert_eq!(
        pg_mock::file::written_back(),
        Vec::<String>::new(),
        "no write-back of a temporary index's file"
    );

    {
        let _dir = load_and_check(indexed(pg_sys::RELPERSISTENCE_UNLOGGED), &[]);
        check_entries();
    }
    assert_eq!(
        pg_mock::file::written_back(),
        [new_index.to_string()],
        "the write-back of an unlogged index's file"
    );
}
