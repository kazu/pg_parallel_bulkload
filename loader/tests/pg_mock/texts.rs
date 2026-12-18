//! A load of tests/data/texts.csv.seek.zst, rows of a number from 1 to 100
//! and 3000 random letters and digits in four frames (`1..100 | each {|i|
//! $"($i),(random chars --length 3000)"} | zstdsep save --records-per-frame
//! 25 texts.csv.seek.zst`, nushell's zstdsep plugin), into a table of an
//! int4 and a text column, whose texts go to its TOAST table (toast.rs).

use pgrx::pg_sys;

use super::rel::Table;
use super::toast::TOAST;

/// The table `texts`; `created_subid`: the subtransaction that created it.
pub fn table(created_subid: u32) -> Table {
    Table {
        oid: 16384,
        name: "texts".into(),
        columns: vec!["n".into(), "t".into()],
        created_subid,
        new_relfilenumber_subid: 0,
        relfilenumber: 16384,
        persistence: pg_sys::RELPERSISTENCE_PERMANENT,
        indexed: false,
        unique: false,
        include: false,
        toasted: true,
        invalid_toast_index: None,
    }
}

/// `SELECT ppbl_load(ARRAY['OUTPUT=public.texts', 'INPUT=...', ...extra])`
/// into the table of `set_table`.
pub fn load(extra: &[&str]) -> Result<pg_sys::Datum, super::elog::Report> {
    let input = format!(
        "INPUT={}/tests/data/texts.csv.seek.zst",
        env!("CARGO_MANIFEST_DIR")
    );
    let mut options = vec!["OUTPUT=public.texts", input.as_str(), "TYPE=CSV"];
    if !extra.iter().any(|e| e.starts_with("PARALLEL_WORKERS=")) {
        options.push("PARALLEL_WORKERS=1");
    }
    options.extend_from_slice(extra);
    super::call::ppbl_load(&options)
}

/// `load` after `probe.leave_chunk_ids(n)`: the OID ring swept but for its
/// last `n` free chunk_ids.
pub fn load_leaving(n: usize, extra: &[&str]) -> Result<pg_sys::Datum, super::elog::Report> {
    super::call::probe(c"probe_leave_chunk_ids", &[pg_sys::Datum::from(n)])
        .and_then(|_| load(extra))
}

/// The xmin of a tuple's header.
fn xmin(header: &pg_sys::HeapTupleHeaderData) -> pg_sys::TransactionId {
    // SAFETY: a heap tuple header's xmin.
    unsafe { header.t_choice.t_heap.t_xmin }
}

/// `load` into `table`, and the check of every page it wrote: each row's
/// text an on-disk TOAST pointer (its 3000 bytes do not compress), and the
/// TOAST table holding two chunks of each (TOAST_MAX_CHUNK_SIZE is 1996),
/// every tuple the load's.  The data directory, the process's until it is
/// dropped.
pub fn load_and_check(table: Table, extra: &[&str]) -> super::file::DataDir {
    let dir = super::file::DataDir::new();
    super::rel::set_table(table);
    if let Err(error) = load(extra) {
        panic!("the load failed: {}", error.message);
    }
    let mut rows = 0;
    for page in &dir.heap_pages() {
        for header in super::page::tuples(page) {
            assert_eq!(xmin(&header), super::xact::XID);
        }
        for data in super::page::tuple_data(page) {
            // n, then t unaligned: a 1-byte header, VARTAG_ONDISK
            assert_eq!(&data[4..6], &[0x01, 18], "a TOAST pointer");
            rows += 1;
        }
    }
    assert_eq!(rows, 100);
    let toast = super::toast::pages();
    assert!(toast.len() > 1, "the chunks take more than one page");
    let mut chunks = 0;
    for page in &toast {
        for header in super::page::tuples(page) {
            assert_eq!(xmin(&header), super::xact::XID);
            chunks += 1;
        }
    }
    assert_eq!(chunks, 200, "two chunks of each text in {TOAST}");
    dir
}
