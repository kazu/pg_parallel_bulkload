//! Loads into a table with an INCLUDE index (pg_mock/index.rs, `Table::include`).
//! The index merge can crash the server when it has a root page or is unique
//! with DUPLICATE_ERRORS above 0. These loads must be refused before a row is
//! read. Allowed CSV loads complete and build the index; FUNCTION and TUPLE
//! inputs stop at source setup in the mocks.

mod pg_mock;

use pg_mock::call::FUNCTION_SOURCE_BEGUN;
use pg_mock::elog::Report;
use pg_mock::file::DataDir;
use pg_mock::index::INDEX;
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
    let dir = DataDir::new();
    let indexed = table.indexed;
    if indexed {
        write_index(root);
    }
    pg_mock::rel::set_table(table);
    // BINARY writes a file, so give it a real absolute path in this test's
    // temporary data directory. Table writers still receive a relation name.
    let output = if extra.contains(&"WRITER=BINARY") {
        format!(
            "OUTPUT={}",
            std::env::current_dir()
                .unwrap()
                .join("numbers.bin")
                .display()
        )
    } else {
        "OUTPUT=public.numbers".to_owned()
    };
    let mut options = vec![output.as_str(), input];
    options.extend_from_slice(extra);
    pg_mock::heap::inserted();
    let raised = pg_mock::call::ppbl_load(&options).err();
    let heap_inserted = pg_mock::heap::inserted();
    // DIRECT writes heap pages without calling heap_insert. Count the tuples
    // in this case's data file, keeping the index assertion on real rows.
    let rows = if raised.is_none() && extra.contains(&"WRITER=DIRECT") {
        assert_eq!(heap_inserted, 0, "DIRECT must write pages directly");
        dir.heap_pages()
            .iter()
            .map(|page| pg_mock::page::tuples(page).len())
            .sum()
    } else {
        heap_inserted
    };
    if raised.is_none() && indexed && !extra.contains(&"WRITER=BINARY") {
        assert_eq!(
            pg_mock::index::leaf_entries().len(),
            rows,
            "every loaded row must have an index entry"
        );
    }
    (raised, rows)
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

/// `load` of a function's rows, TYPE = FUNCTION: refused before the function
/// is looked up, or stopped when the Rust source resolves its function name.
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

fn stopped_before_row(loaded: (Option<Report>, usize)) -> String {
    assert_eq!(loaded.1, 0, "source setup must not insert rows");
    spooled(loaded)
}

fn accepted_csv(loaded: (Option<Report>, usize), case: &str) {
    assert!(
        loaded.0.is_none(),
        "{case}: unexpected error: {:?}",
        loaded.0
    );
    assert_eq!(loaded.1, 1000, "{case}: all CSV rows must be loaded");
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
    // TYPE = FUNCTION: DIRECT (the default, including MULTI_PROCESS) and
    // BUFFERED use the same unsafe index merge cases.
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
    accepted_csv(
        load_csv(include(false), false, &[buffered]),
        "nonunique-empty",
    );
    accepted_csv(load_csv(include(true), false, &[buffered]), "unique-empty");
    accepted_csv(load_csv(plain_index(), true, &with_dups), "plain-index");
    let (error, rows) = load_csv(table(0), false, &[buffered]);
    assert!(error.is_none(), "{error:?}");
    assert_eq!(rows, 1000, "no index: every row loaded");
    // TYPE = FUNCTION reaches source name resolution: no root page, and not unique or
    // DUPLICATE_ERRORS unset or 0; TRUNCATE = YES (the index is empty when
    // the writer opens it); no INCLUDE column; or WRITER = BINARY, a file.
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
            stopped_before_row(load_function(table, root, extra)),
            FUNCTION_SOURCE_BEGUN,
            "{extra:?}"
        );
    }
    // TYPE = TUPLE: preflight accepts this index, then queue key validation
    // rejects the synthetic :queue input before attaching shared memory.
    let tuple = ["TYPE=TUPLE", "WRITER=DIRECT"];
    assert_eq!(
        stopped_before_row(load(include(false), true, "INPUT=:queue", &tuple)),
        "invalid shmem key format: :queue"
    );
    // An index built anew rather than merged: invalid, or non-B-tree.
    for (valid, am) in [(false, pg_sys::BTREE_AM_OID), (true, pg_sys::GIST_AM_OID)] {
        assert_eq!(load_unspooled(valid, am), FUNCTION_SOURCE_BEGUN, "{am:?}");
    }

    // ppbl's own WRITER = DIRECT builds the index itself: not refused
    let (error, _) = load_csv(include(false), true, &["WRITER=DIRECT"]);
    assert!(error.is_none(), "{error:?}");
    pg_mock::parallel::remove_segments();
}
