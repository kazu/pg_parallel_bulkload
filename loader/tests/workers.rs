//! Loads with two workers, each a process forked from the test as the
//! postmaster forks a background worker (pg_mock/parallel.rs).
//!
//! The first goes into a table created in the loading transaction and
//! truncated in it (TRUNCATE=YES): its pg_class row is the transaction's
//! own, and its old version has a combo command ID.  Once the workers have
//! loaded, the leader updates the row again, as the indexes' new
//! relfilenumbers update theirs.  A worker opens the table as it starts and
//! again in the merge phase: it sees the row only in the leader's
//! transaction, and only with the leader's combo command IDs of that time
//! (pg_mock/rel.rs, `check_visible`); and it must not commit that
//! transaction.
//!
//! The second goes into a temporary table: its file is the leader's
//! backend's, which a worker writes only as the leader's (its
//! ParallelLeaderProcNumber).
//!
//! The third goes into a table after more WAL since the last checkpoint's
//! redo point than its pages take: once every worker has loaded, the leader
//! logs in full the pages they wrote, read back from the file (truncation.rs
//! has the same guard in a single process).

mod pg_mock;

use pg_mock::numbers::{load_and_check, table};

#[test]
fn workers_load_in_the_leaders_transaction_and_backend() {
    pg_mock::rel::change_row_at_merge();
    load_and_check(
        table(pg_mock::xact::SUBXID),
        &["TRUNCATE=YES", "PARALLEL_WORKERS=2"],
    );
    pg_mock::parallel::remove_segments();

    let temp = pg_mock::rel::Table {
        persistence: pgrx::pg_sys::RELPERSISTENCE_TEMP,
        ..table(0)
    };
    pg_mock::file::relation_paths();
    load_and_check(temp, &["PARALLEL_WORKERS=2"]);
    pg_mock::parallel::remove_segments();
    // the leader's paths of the file are its backend's (PGPROC 0)
    let paths: Vec<_> = pg_mock::file::relation_paths()
        .into_iter()
        .filter(|&(relfilenumber, _)| relfilenumber == 16384)
        .collect();
    assert!(!paths.is_empty());
    assert!(paths.iter().all(|&(_, proc)| proc == 0), "{paths:?}");

    pg_mock::xlog::set_wal_since_redo(8 << 20, vec![]);
    let dir = load_and_check(table(0), &["PARALLEL_WORKERS=2"]);
    pg_mock::parallel::remove_segments();
    let pages = dir.heap_pages();
    let logged = pg_mock::xlog::logged_pages();
    let blocks: Vec<_> = logged.iter().map(|&(b, _)| b).collect();
    assert_eq!(blocks, (0..pages.len() as u32).collect::<Vec<_>>());
    for ((_, image), page) in logged.iter().zip(&pages) {
        assert_eq!(image, page, "the file's page as the workers wrote it");
    }
}
