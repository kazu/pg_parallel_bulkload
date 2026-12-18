use std::cell::RefCell;

use ppbl_ring::loadstatus::{write_then_sync, Failed};

/// `write_then_sync` over steps that log their names and return `write` / `fsync`.
fn run(
    sync: bool,
    write: Result<(), i32>,
    fsync: Result<(), i32>,
) -> (Result<(), Failed>, Vec<&'static str>) {
    let log = RefCell::new(Vec::new());
    let out = write_then_sync(
        sync,
        || {
            log.borrow_mut().push("write");
            write
        },
        || {
            log.borrow_mut().push("fsync");
            fsync
        },
    );
    (out, log.into_inner())
}

#[test]
fn a_synced_write_fsyncs_after_the_write() {
    assert_eq!(run(true, Ok(()), Ok(())), (Ok(()), vec!["write", "fsync"]));
}

#[test]
fn an_unsynced_write_never_fsyncs() {
    assert_eq!(run(false, Ok(()), Ok(())), (Ok(()), vec!["write"]));
}

#[test]
fn a_failed_write_is_not_fsynced() {
    assert_eq!(
        run(true, Err(5), Ok(())),
        (Err(Failed::Write(5)), vec!["write"])
    );
    assert_eq!(
        run(false, Err(5), Ok(())),
        (Err(Failed::Write(5)), vec!["write"])
    );
}

#[test]
fn a_failed_fsync_is_its_own_error() {
    assert_eq!(
        run(true, Ok(()), Err(28)),
        (Err(Failed::Fsync(28)), vec!["write", "fsync"])
    );
}

#[test]
fn an_unsynced_write_ignores_the_fsync_it_never_makes() {
    assert_eq!(run(false, Ok(()), Err(28)), (Ok(()), vec!["write"]));
}
