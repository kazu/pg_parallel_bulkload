//! The ways into a visibility map or free space map page through the buffer
//! manager (visibilitymap.c, bufmgr.c).  A load must not take them: each one
//! is recorded and raises an ERROR.

use std::ffi::c_void;
use std::sync::Mutex;

use pgrx::pg_sys;

static WRITES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The map pages the loads asked for, emptied.
pub fn map_writes() -> Vec<String> {
    std::mem::take(&mut *WRITES.lock().unwrap())
}

fn refuse(what: String) -> ! {
    WRITES.lock().unwrap().push(what.clone());
    super::elog::throw(
        pgrx::PgSqlErrorCode::ERRCODE_INTERNAL_ERROR,
        format!("pg_mock: the load reached {what}"),
    )
}

fn fork(f: pg_sys::ForkNumber::Type) -> &'static str {
    match f {
        pg_sys::ForkNumber::FSM_FORKNUM => "the free space map",
        pg_sys::ForkNumber::VISIBILITYMAP_FORKNUM => "the visibility map",
        _ => "a fork",
    }
}

#[no_mangle]
pub extern "C-unwind" fn visibilitymap_pin(
    _rel: pg_sys::Relation,
    heap_blk: pg_sys::BlockNumber,
    _vmbuf: *mut c_void,
) {
    refuse(format!("the visibility map at heap block {heap_blk}"))
}

#[no_mangle]
pub extern "C-unwind" fn ExtendBufferedRelTo(
    _bmr: pg_sys::BufferManagerRelation,
    fork_num: pg_sys::ForkNumber::Type,
    _strategy: *mut c_void,
    _flags: u32,
    extend_to: pg_sys::BlockNumber,
    _mode: pg_sys::ReadBufferMode::Type,
) -> pg_sys::Buffer {
    refuse(format!("{} up to block {extend_to}", fork(fork_num)))
}

#[no_mangle]
pub extern "C-unwind" fn ReadBufferExtended(
    _reln: pg_sys::Relation,
    fork_num: pg_sys::ForkNumber::Type,
    block_num: pg_sys::BlockNumber,
    _mode: pg_sys::ReadBufferMode::Type,
    _strategy: *mut c_void,
) -> pg_sys::Buffer {
    refuse(format!("{} block {block_num}", fork(fork_num)))
}
