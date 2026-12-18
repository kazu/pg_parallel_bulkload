//! A load through pg_bulkload's writer into a table with an INCLUDE index
//! (pg_mock/index.rs, `Table::include`): WRITER = BUFFERED, and TYPE =
//! FUNCTION with either of pg_bulkload's writers.  pg_bulkload's index build
//! at the writer's close merges into the index when it has a root page, or is
//! unique and DUPLICATE_ERRORS is above 0 (lib/pg_btree.c `_bt_mergebuild`),
//! and that merge can crash the server; the load is refused then with an
//! ERROR before a row is read.  Otherwise it goes on into pg_bulkload's
//! spool, or its RunBulkLoad, where pg_mock stops it (`SPOOL_BEGUN`,
//! `RUN_BULK_LOAD_BEGUN`).  A table without an INCLUDE
//! index, and ppbl's own WRITER = DIRECT into one with entries, are loaded.

mod pg_mock;

use pg_mock::call::RUN_BULK_LOAD_BEGUN;
use pg_mock::elog::Report;
use pg_mock::file::DataDir;
use pg_mock::index::{INDEX, SPOOL_BEGUN};
use pg_mock::numbers::table;
use pg_mock::rel::{Table, DATABASE};
use pgrx::{pg_sys, PgSqlErrorCode};

const BLCKSZ: usize = pg_sys::BLCKSZ as usize;

/// The index's file: its metapage, and when `root`, the root, an empty leaf
/// page, after it (else the metapage names no root).
fn write_index(root: bool) {
    let mut pages = vec![0u8; if root { 2 * BLCKSZ } else { BLCKSZ }];
    let (meta, leaf) = pages.split_at_mut(BLCKSZ);
    // SAFETY: pages of BLCKSZ bytes, the leaf's special space a B-tree's.
    unsafe {
        let rootbknum = if root { 1 } else { pg_sys::P_NONE };
        pg_mock::index::_bt_initmetapage(meta.as_mut_ptr().cast(), rootbknum, 0, true);
        if root {
            let page: pg_sys::Page = leaf.as_mut_ptr().cast();
            pg_mock::index::_bt_pageinit(page, BLCKSZ);
            let special = (*page.cast::<pg_sys::PageHeaderData>()).pd_special as usize;
            let opaque = page
                .cast::<u8>()
                .add(special)
                .cast::<pg_sys::BTPageOpaqueData>();
            (*opaque).btpo_flags = (pg_sys::BTP_LEAF | pg_sys::BTP_ROOT) as u16;
        }
    }
    std::fs::write(format!("base/{DATABASE}/{INDEX}"), pages).unwrap();
}

/// A load into `table` with `input` (the numbers' file, or a function) and
/// `extra` options, its index's file written first (`write_index(root)`): the
/// ERROR it raised, if any, and the rows it inserted with heap_insert.
fn load(table: Table, root: bool, input: &str, extra: &[&str]) -> (Option<Report>, usize) {
    let _dir = DataDir::new();
    if table.indexed {
        write_index(root);
    }
    pg_mock::rel::set_table(table);
    let mut options = vec!["OUTPUT=public.numbers", input];
    options.extend_from_slice(extra);
    pg_mock::heap::inserted();
    let raised = pg_mock::call::ppbl_load(&options).err();
    (raised, pg_mock::heap::inserted())
}

/// `load` of the numbers' file, TYPE = CSV.
fn load_csv(table: Table, root: bool, extra: &[&str]) -> (Option<Report>, usize) {
    let input = format!(
        "INPUT={}/tests/data/numbers.csv.seek.zst",
        env!("CARGO_MANIFEST_DIR")
    );
    let mut options = vec!["TYPE=CSV", "PARALLEL_WORKERS=1"];
    options.extend_from_slice(extra);
    load(table, root, &input, &options)
}

/// `load` of a function's rows, TYPE = FUNCTION (pg_bulkload's RunBulkLoad,
/// which knows no PARALLEL_WORKERS): refused before the function is looked
/// up, or stopped where RunBulkLoad begins (`RUN_BULK_LOAD_BEGUN`).
fn load_function(table: Table, root: bool, extra: &[&str]) -> (Option<Report>, usize) {
    let mut options = vec!["TYPE=FUNCTION"];
    options.extend_from_slice(extra);
    load(table, root, "INPUT=public.numbers_rows()", &options)
}

fn include(unique: bool) -> Table {
    Table {
        indexed: true,
        unique,
        include: true,
        ..table(0)
    }
}

/// An index without an INCLUDE column.
fn plain_index() -> Table {
    Table {
        indexed: true,
        ..table(0)
    }
}

const BUFFERED: &str = "WRITER = BUFFERED";
const FUNCTION: &str = "TYPE = FUNCTION";
const ROOT: &str = "the index has a root page";
const UNIQUE: &str = "a unique index with DUPLICATE_ERRORS above 0";

/// The ERROR's code, message and hint, and the rows inserted, of a load by
/// `load` refused for `why`, its index `unique` or not.
fn refused(load: &str, unique: bool, why: &str) -> (i32, String, Option<String>, usize) {
    let hint = if load == BUFFERED {
        "WRITER = DIRECT loads the table."
    } else if unique {
        "Replace the index with a unique one without INCLUDE columns for the load, \
         and create it again after it."
    } else {
        "Drop the INCLUDE index before the load and create it again after it."
    };
    (
        PgSqlErrorCode::ERRCODE_FEATURE_NOT_SUPPORTED as i32,
        format!(
            "{load} cannot load table \"numbers\": pg_bulkload's index build \
             merges into its INCLUDE index \"numbers_n_idx\" ({why}), which can crash the server"
        ),
        Some(hint.into()),
        0,
    )
}

/// The ERROR's code, message and hint, and the rows inserted.
fn raised((report, rows): (Option<Report>, usize)) -> (i32, String, Option<String>, usize) {
    let r = report.expect("an ERROR");
    (r.code, r.message, r.hint, rows)
}

/// The message of the ERROR that stopped a load not refused.
fn spooled(loaded: (Option<Report>, usize)) -> String {
    loaded.0.expect("pg_mock's ERROR").message
}

/// `load_function` into the INCLUDE index with a root page, made `valid` or
/// not, and of the access method `am`, in its relcache entry: the message of
/// the ERROR that stopped it.
fn load_unspooled(valid: bool, am: pg_sys::Oid) -> String {
    let _dir = DataDir::new();
    write_index(true);
    pg_mock::rel::set_table(include(false));
    // the table's entry first, as table_open makes it before index_open: the
    // index's, built holding the table, would wait for it
    pg_mock::rel::entry();
    let index = pg_mock::index::entry();
    // SAFETY: pg_mock's relcache entry of the index, the one the load opens.
    unsafe {
        (*(*index).rd_index).indisvalid = valid;
        (*(*index).rd_rel).relam = am;
    }
    let options = [
        "OUTPUT=public.numbers",
        "INPUT=public.numbers_rows()",
        "TYPE=FUNCTION",
    ];
    spooled((pg_mock::call::ppbl_load(&options).err(), 0))
}

#[test]
fn only_the_loads_pg_bulkload_merges_into_an_include_index_are_refused() {
    let buffered = "WRITER=BUFFERED";
    let with_dups = ["WRITER=BUFFERED", "DUPLICATE_ERRORS=1"];

    // refused before any row: the index has a root page, or is unique with
    // DUPLICATE_ERRORS above 0
    assert_eq!(
        raised(load_csv(include(false), true, &[buffered])),
        refused(BUFFERED, false, ROOT)
    );
    assert_eq!(
        raised(load_csv(include(true), false, &with_dups)),
        refused(BUFFERED, true, UNIQUE)
    );
    // TYPE = FUNCTION: pg_bulkload's DIRECT writer (the default, and in a
    // second backend with MULTI_PROCESS) builds the indexes as BUFFERED does
    let direct: [&[&str]; 3] = [&[], &["MULTI_PROCESS=YES"], &["WRITER=PARALLEL"]];
    for extra in direct {
        assert_eq!(
            raised(load_function(include(false), true, extra)),
            refused(FUNCTION, false, ROOT),
            "{extra:?}"
        );
    }
    // a unique index: the HINT keeps one that rejects duplicates
    assert_eq!(
        raised(load_function(include(true), false, &with_dups)),
        refused(FUNCTION, true, UNIQUE)
    );
    assert_eq!(
        raised(load_function(include(true), true, &[])),
        refused(FUNCTION, true, ROOT)
    );

    // not refused: no root page, and not unique or DUPLICATE_ERRORS = 0 (the
    // build anew, `_bt_load`), or no INCLUDE column
    assert_eq!(
        spooled(load_csv(include(false), false, &[buffered])),
        SPOOL_BEGUN
    );
    assert_eq!(
        spooled(load_csv(include(true), false, &[buffered])),
        SPOOL_BEGUN
    );
    assert_eq!(
        spooled(load_csv(plain_index(), true, &with_dups)),
        SPOOL_BEGUN
    );
    let (error, rows) = load_csv(table(0), false, &[buffered]);
    assert!(error.is_none(), "{error:?}");
    assert_eq!(rows, 1000, "no index: every row loaded");
    // TYPE = FUNCTION handed to RunBulkLoad: no root page, and not unique or
    // DUPLICATE_ERRORS unset or 0; TRUNCATE = YES (the index is empty when
    // the writer opens it); no INCLUDE column; or WRITER = BINARY, a file
    let truncated = ["WRITER=BUFFERED", "TRUNCATE=YES"];
    for (table, root, extra) in [
        (include(false), false, &[][..]),
        (include(true), false, &[][..]),
        (include(true), false, &["DUPLICATE_ERRORS=0"][..]),
        (include(false), true, &truncated[..]),
        (plain_index(), true, &with_dups[..]),
        (include(false), true, &["WRITER=BINARY"][..]),
    ] {
        assert_eq!(
            spooled(load_function(table, root, extra)),
            RUN_BULK_LOAD_BEGUN,
            "{extra:?}"
        );
    }
    // TYPE = TUPLE, MULTI_PROCESS's second backend, whose first one checked
    let tuple = ["TYPE=TUPLE", "WRITER=DIRECT"];
    assert_eq!(
        spooled(load(include(false), true, "INPUT=:queue", &tuple)),
        RUN_BULK_LOAD_BEGUN
    );
    // an index pg_bulkload builds anew, not spooled (lib/pg_btree.c
    // `IndexSpoolBegin`): not valid, or not a B-tree (GiST has INCLUDE too)
    for (valid, am) in [(false, pg_sys::BTREE_AM_OID), (true, pg_sys::GIST_AM_OID)] {
        assert_eq!(load_unspooled(valid, am), RUN_BULK_LOAD_BEGUN, "{am:?}");
    }

    // ppbl's own WRITER = DIRECT builds the index itself: not refused
    let (error, _) = load_csv(include(false), true, &["WRITER=DIRECT"]);
    assert!(error.is_none(), "{error:?}");
    pg_mock::parallel::remove_segments();
}
