//! A load of tests/data/numbers.csv.seek.zst, the rows 1 to 1000 in four
//! frames (`1..1000 | each {|i| $"($i)"} | zstdsep save --records-per-frame 250
//! numbers.csv.seek.zst`, nushell's zstdsep plugin), into a table of one int4
//! column, and the check of the pages it wrote against pg_bulkload's DIRECT
//! writer (lib/writer_direct.c): every row, xmin the load's transaction ID
//! and not frozen, xmax invalid, no PD_ALL_VISIBLE, and no page of the
//! visibility map or the free space map.

use pgrx::pg_sys;

use super::rel::Table;

/// The table `numbers`; `created_subid`: the subtransaction that created it.
pub fn table(created_subid: u32) -> Table {
    Table {
        oid: 16384,
        name: "numbers".into(),
        columns: vec!["n".into()],
        created_subid,
        new_relfilenumber_subid: 0,
        relfilenumber: 16384,
        persistence: pg_sys::RELPERSISTENCE_PERMANENT,
        indexed: false,
        unique: false,
        include: false,
        toasted: false,
        invalid_toast_index: None,
    }
}

/// `SELECT ppbl_load(ARRAY['OUTPUT=public.numbers', 'INPUT=...', ...extra])`
/// into the table of `set_table`.
pub fn load(extra: &[&str]) -> Result<pg_sys::Datum, super::elog::Report> {
    let input = format!(
        "{}/tests/data/numbers.csv.seek.zst",
        env!("CARGO_MANIFEST_DIR")
    );
    load_input(&input, extra)
}

/// `load` of INPUT `input`.
fn load_input(input: &str, extra: &[&str]) -> Result<pg_sys::Datum, super::elog::Report> {
    let input = format!("INPUT={input}");
    let mut options = vec!["OUTPUT=public.numbers", input.as_str(), "TYPE=CSV"];
    if !extra.iter().any(|e| e.starts_with("PARALLEL_WORKERS=")) {
        options.push("PARALLEL_WORKERS=1");
    }
    options.extend_from_slice(extra);
    super::call::ppbl_load(&options)
}

/// `load` into `table`, and the check of every page it wrote; the data
/// directory, the process's until it is dropped.
pub fn load_and_check(table: Table, extra: &[&str]) -> super::file::DataDir {
    let input = format!(
        "{}/tests/data/numbers.csv.seek.zst",
        env!("CARGO_MANIFEST_DIR")
    );
    load_input_and_check(table, &input, extra)
}

/// `load_and_check` of INPUT `input`, the same 1000 rows.
pub fn load_input_and_check(table: Table, input: &str, extra: &[&str]) -> super::file::DataDir {
    let dir = super::file::DataDir::new();
    super::rel::set_table(table);
    if let Err(error) = load_input(input, extra) {
        panic!("the load failed: {}", error.message);
    }
    let pages = dir.heap_pages();
    assert!(pages.len() > 1, "the rows take more than one page");
    let mut rows = 0;
    for page in &pages {
        let header = super::page::header(page);
        assert_eq!(
            header.pd_flags & pg_sys::PD_ALL_VISIBLE as u16,
            0,
            "PD_ALL_VISIBLE is not set"
        );
        for tuple in super::page::tuples(page) {
            let infomask = tuple.t_infomask as u32;
            assert_ne!(
                infomask & pg_sys::HEAP_XMIN_FROZEN,
                pg_sys::HEAP_XMIN_FROZEN,
                "xmin is not frozen"
            );
            assert_eq!(
                infomask & pg_sys::HEAP_XMAX_INVALID,
                pg_sys::HEAP_XMAX_INVALID
            );
            // SAFETY: a heap tuple header's xmin.
            let xmin = unsafe { tuple.t_choice.t_heap.t_xmin };
            assert_eq!(xmin, super::xact::XID, "xmin is the load's transaction ID");
            rows += 1;
        }
    }
    assert_eq!(rows, 1000);
    assert_eq!(
        super::buffer::map_writes(),
        Vec::<String>::new(),
        "no visibility map or free space map page"
    );
    dir
}
