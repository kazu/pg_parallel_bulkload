//! The WAL of a DIRECT load, as pg_bulkload's (lib/writer_direct.c,
//! flush_pages): into a permanent table not local to the transaction, the
//! leader logs the first page the load adds, and before any writer runs a
//! no-op record that puts the load's XID in WAL; into an unlogged table,
//! nothing (pg_mock/xlog.rs records what is inserted).

mod pg_mock;

use std::collections::BTreeSet;

use pg_mock::numbers::{load_and_check, table};
use pg_mock::texts::table as texts;
use pg_mock::xlog::{inserted_records, logged_blocks};
use pgrx::pg_sys;

#[test]
fn the_first_page_and_xid_are_logged_as_pg_bulkload_logs_them() {
    let xlog = pg_sys::RmgrIds::RM_XLOG_ID as pg_sys::RmgrId;
    inserted_records();
    load_and_check(table(0), &[]);
    assert_eq!(
        inserted_records(),
        [
            (xlog, pg_sys::XLOG_NOOP as u8),
            (xlog, pg_sys::XLOG_FPI as u8)
        ]
    );

    let unlogged = pg_mock::rel::Table {
        persistence: pg_sys::RELPERSISTENCE_UNLOGGED,
        ..table(0)
    };
    load_and_check(unlogged, &[]);
    assert_eq!(
        inserted_records(),
        Vec::new(),
        "no WAL for an unlogged table"
    );

    // the TOAST table's first page too, as its table's
    logged_blocks();
    pg_mock::texts::load_and_check(texts(0), &[]);
    // its index's new relfilenumber (pg_mock/index.rs RelationSetNewRelfilenumber)
    let toast_index = pg_mock::toast::TOAST_INDEX + 1;
    let (index, heaps): (Vec<_>, Vec<_>) = logged_blocks()
        .into_iter()
        .partition(|&(rel, _)| rel == toast_index);
    assert_eq!(
        heaps,
        [(16384, 0), (pg_mock::toast::TOAST, 0)],
        "the first page of the table and of its TOAST table"
    );
    let index: BTreeSet<_> = index.into_iter().map(|(_, block)| block).collect();
    assert_eq!(
        index,
        BTreeSet::from([0, 1]),
        "every page of the TOAST table's index, as its build logs them: its metapage and its leaf"
    );
    let unlogged = pg_mock::rel::Table {
        persistence: pg_sys::RELPERSISTENCE_UNLOGGED,
        ..texts(0)
    };
    pg_mock::texts::load_and_check(unlogged, &[]);
    assert_eq!(
        logged_blocks(),
        Vec::new(),
        "no WAL for an unlogged table's TOAST table"
    );
}
