//! A DIRECT load whose backend pg_terminate_backend ends with FATAL once the
//! load has written a page (pg_mock/elog.rs, `terminate_when`), then a crash
//! of the cluster and `ppbl -r` before it starts again (ring/src/recovery.rs).
//! The FATAL leaves out the load's catch.  The loadstatus file of a load into
//! a table stays, for `ppbl -r` to empty the pages it covers.  That of a load
//! into a temporary table stays as well, as pg_bulkload's does, but covers
//! none (`create_cnt` 0): PostgreSQL removes the table's files as the backend
//! exits (namespace.c, RemoveTempRelationsCallback), and `ppbl -r` leaves the
//! pages of a table of the same relfilenumber as they are.

mod pg_mock;

use pg_mock::file::{table_file, DataDir};
use pg_mock::numbers::table;
use pg_mock::rel::Table;
use pgrx::pg_sys;

const BLCKSZ: usize = pg_sys::BLCKSZ as usize;

/// Whether the table's file has a page: the load's first extent is written.
fn a_page_written() -> bool {
    std::fs::metadata(table_file()).is_ok_and(|m| m.len() >= BLCKSZ as u64)
}

/// The load of the numbers into `table`, in a backend of its own (a forked
/// process) that pg_terminate_backend ends once a page is written.
fn terminated_load(table: Table) {
    pg_mock::rel::set_table(table);
    // SAFETY: the child loads and exits.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork failed");
    if pid == 0 {
        pg_mock::elog::terminate_when(a_page_written);
        let input = format!(
            "INPUT={}/tests/data/numbers.csv.seek.zst",
            env!("CARGO_MANIFEST_DIR")
        );
        let options = [
            "OUTPUT=public.numbers",
            input.as_str(),
            "TYPE=CSV",
            "PARALLEL_WORKERS=1",
            "EXTENT_BLOCKS=1",
        ];
        let code = if pg_mock::call::ppbl_load(&options).is_ok() {
            0
        } else {
            2
        };
        // SAFETY: the end of the backend's process, without the test's atexit.
        unsafe { libc::_exit(code) }
    }
    let mut status = 0;
    // SAFETY: a child of this process.
    unsafe { libc::waitpid(pid, &mut status, 0) };
    assert!(
        libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 1,
        "the backend ends with FATAL: status {status:#x}"
    );
}

/// The loadstatus files in the data directory (beside the load's log).
fn loadstatus_files() -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir("pg_bulkload")
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".loadstatus"))
        .collect();
    names.sort();
    names
}

/// `ppbl -r` on the data directory after the cluster crashed (pg_control
/// still in production).
fn recover() {
    let mut control = vec![0u8; 8192];
    control[16..20].copy_from_slice(&4i32.to_ne_bytes()); // DB_IN_PRODUCTION
    std::fs::create_dir_all("global").unwrap();
    std::fs::write("global/pg_control", control).unwrap();
    let dir = std::env::current_dir().unwrap();
    ppbl_ring::recovery::recover(&dir, |_| {}).unwrap();
}

/// A page of rows a load committed: initialised, LSN 0 as a DIRECT load
/// leaves it.
fn committed_page() -> Vec<u8> {
    let mut p = vec![0u8; BLCKSZ];
    p[12..14].copy_from_slice(&24u16.to_ne_bytes()); // pd_lower
    p[14..16].copy_from_slice(&(BLCKSZ as u16).to_ne_bytes()); // pd_upper
    p[16..18].copy_from_slice(&(BLCKSZ as u16).to_ne_bytes()); // pd_special
    p[18..20].copy_from_slice(&(BLCKSZ as u16 | 4).to_ne_bytes()); // pd_pagesize_version
    p[100] = 0xab; // a tuple's byte
    p
}

#[test]
fn ppbl_r_after_a_terminated_load_empties_only_the_loads_pages() {
    {
        let _dir = DataDir::new();
        terminated_load(table(0));
        let left = loadstatus_files();
        assert_eq!(
            left,
            ["5.16384.loadstatus"],
            "the load's loadstatus file stays"
        );
        let ls = std::fs::read(format!("pg_bulkload/{}", left[0])).unwrap();
        assert!(ls[20..24] != [0; 4], "it covers the page written");
        recover();
        assert_eq!(loadstatus_files(), Vec::<String>::new());
    }

    let _dir = DataDir::new();
    // a table's committed pages, of the relfilenumber the temporary table has
    let committed = committed_page().repeat(4);
    std::fs::write("base/5/16384", &committed).unwrap();
    terminated_load(Table {
        persistence: pg_sys::RELPERSISTENCE_TEMP,
        ..table(0)
    });
    assert_eq!(table_file(), "base/5/t0_16384");
    // the backend's exit removes its temporary tables' files
    std::fs::remove_file(table_file()).unwrap();
    let left = loadstatus_files();
    assert_eq!(
        left,
        ["5.16384.loadstatus"],
        "the load's loadstatus file stays"
    );
    let ls = std::fs::read(format!("pg_bulkload/{}", left[0])).unwrap();
    assert_eq!(ls[20..24], [0; 4], "it covers no page");
    recover();
    let after = std::fs::read("base/5/16384").unwrap();
    let changed: Vec<_> = (0..4)
        .filter(|b| after.chunks(BLCKSZ).nth(*b) != committed.chunks(BLCKSZ).nth(*b))
        .collect();
    assert_eq!(
        changed,
        Vec::<usize>::new(),
        "the table's blocks changed (loadstatus files left: {left:?})"
    );
    assert_eq!(loadstatus_files(), Vec::<String>::new());
}
