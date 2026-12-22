//! xloginsert.c, latch.c and ipc.c as a single backend sees them: WAL records
//! take increasing LSNs and are flushed at once, a latch wait sleeps out its
//! timeout, and exit callbacks are never run (the test process does not exit
//! through proc_exit).

use std::collections::VecDeque;
use std::ffi::{c_int, c_long, CStr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use pgrx::pg_sys;

static NEXT_LSN: AtomicU64 = AtomicU64::new(0x0100_0000);
/// The last checkpoint's redo point; `None`: the WAL flushed so far.
static REDO: Mutex<Option<pg_sys::XLogRecPtr>> = Mutex::new(None);
/// The records from the redo point, which XLogReadRecord gives in order.
static RECORDS: Mutex<VecDeque<Record>> = Mutex::new(VecDeque::new());
/// The pages log_newpages logged, as they were given: (block, page).
static LOGGED: Mutex<Vec<(pg_sys::BlockNumber, Vec<u8>)>> = Mutex::new(Vec::new());

/// A record of the WAL since the redo point.
pub enum Record {
    /// A record of resource manager `rmid` with `xl_info` `info`, its main
    /// data an xl_smgr_truncate of `locator` with `flags` (an
    /// `XLOG_SMGR_TRUNCATE`'s, or another record's bytes that read as one),
    /// read at the redo point or past the flushed end.
    Truncate {
        rmid: pg_sys::RmgrId,
        info: u8,
        locator: pg_sys::RelFileLocator,
        flags: u32,
        past_end: bool,
    },
    /// One XLogReadRecord fails to read, with this message.
    Invalid(&'static CStr),
    /// A checkpoint completes as this record is read: the redo point moves on
    /// (still before the flushed end) and the WAL segment being read is
    /// removed, so the read fails as wal_segment_open fails, with an ERROR.
    /// The records after it are the WAL from the new redo point.
    Checkpoint,
}

/// `bytes` of WAL since the last checkpoint's redo point, holding `records`;
/// no page logged yet.
pub fn set_wal_since_redo(bytes: u64, records: Vec<Record>) {
    *REDO.lock().unwrap() = Some(NEXT_LSN.load(Ordering::Relaxed) - bytes);
    *RECORDS.lock().unwrap() = records.into();
    LOGGED.lock().unwrap().clear();
}

/// The `wal_level` setting, replica as `xact::start_backend` leaves it.
pub fn set_wal_level(level: pg_sys::WalLevel::Type) {
    // SAFETY: the variable's storage (mod.rs), written before the load runs.
    unsafe { pg_sys::wal_level = level as c_int };
}

/// The pages log_newpages logged since `set_wal_since_redo`.
pub fn logged_pages() -> Vec<(pg_sys::BlockNumber, Vec<u8>)> {
    std::mem::take(&mut LOGGED.lock().unwrap())
}

/// The records `set_wal_since_redo` gave that XLogReadRecord has not read.
pub fn unread_records() -> usize {
    RECORDS.lock().unwrap().len()
}

fn next_lsn() -> pg_sys::XLogRecPtr {
    NEXT_LSN.fetch_add(0x100, Ordering::Relaxed)
}

fn set_lsn(page: pg_sys::Page, lsn: pg_sys::XLogRecPtr) {
    // SAFETY: a page header.
    unsafe {
        let h = page.cast::<pg_sys::PageHeaderData>();
        (*h).pd_lsn = pg_sys::PageXLogRecPtr {
            lsn: if cfg!(target_endian = "little") {
                lsn.rotate_left(32)
            } else {
                lsn
            },
        };
    }
}

#[no_mangle]
pub extern "C-unwind" fn XLogBeginInsert() {}

/// The (rmgr, info) of each record this process inserted, log_newpage's
/// full-page image among them.
static INSERTED: Mutex<Vec<(pg_sys::RmgrId, u8)>> = Mutex::new(Vec::new());

/// The records inserted since the last call.
pub fn inserted_records() -> Vec<(pg_sys::RmgrId, u8)> {
    std::mem::take(&mut INSERTED.lock().unwrap())
}

#[no_mangle]
pub extern "C-unwind" fn XLogInsert(rmid: pg_sys::RmgrId, info: u8) -> pg_sys::XLogRecPtr {
    INSERTED.lock().unwrap().push((rmid, info));
    next_lsn()
}

#[no_mangle]
pub extern "C-unwind" fn XLogFlush(_record: pg_sys::XLogRecPtr) {}

/// The (relfilenumber, block) of each page this process logged in full.
static LOGGED_BLOCKS: Mutex<Vec<(u32, pg_sys::BlockNumber)>> = Mutex::new(Vec::new());

/// The pages logged in full since the last call, as (relfilenumber, block).
pub fn logged_blocks() -> Vec<(u32, pg_sys::BlockNumber)> {
    std::mem::take(&mut LOGGED_BLOCKS.lock().unwrap())
}

/// log_newpage: one full-page image, the page stamped with its LSN.
#[no_mangle]
pub unsafe extern "C-unwind" fn log_newpage(
    rlocator: *mut pg_sys::RelFileLocator,
    _fork_num: pg_sys::ForkNumber::Type,
    blkno: pg_sys::BlockNumber,
    page: pg_sys::Page,
    _page_std: bool,
) -> pg_sys::XLogRecPtr {
    // SAFETY: a locator.
    let relfilenumber = unsafe { (*rlocator).relNumber.to_u32() };
    LOGGED_BLOCKS.lock().unwrap().push((relfilenumber, blkno));
    let lsn = XLogInsert(
        pg_sys::RmgrIds::RM_XLOG_ID as pg_sys::RmgrId,
        pg_sys::XLOG_FPI as u8,
    );
    set_lsn(page, lsn);
    lsn
}

#[no_mangle]
pub unsafe extern "C-unwind" fn log_newpages(
    rlocator: *mut pg_sys::RelFileLocator,
    _fork_num: pg_sys::ForkNumber::Type,
    num_pages: c_int,
    blknos: *mut pg_sys::BlockNumber,
    pages: *mut pg_sys::Page,
    _page_std: bool,
) {
    let lsn = next_lsn();
    let mut logged = LOGGED.lock().unwrap();
    for i in 0..num_pages as usize {
        // SAFETY: a locator, and `num_pages` block numbers and pages of
        // BLCKSZ bytes.
        unsafe {
            let relfilenumber = (*rlocator).relNumber.to_u32();
            LOGGED_BLOCKS
                .lock()
                .unwrap()
                .push((relfilenumber, *blknos.add(i)));
            let page = *pages.add(i);
            let bytes = std::slice::from_raw_parts(page.cast::<u8>(), pg_sys::BLCKSZ as usize);
            logged.push((*blknos.add(i), bytes.to_vec()));
            set_lsn(page, lsn);
        }
    }
}

/// The redo point of the last checkpoint (`set_wal_since_redo`), by default
/// the WAL flushed so far, so that no WAL written since it holds a truncation.
#[no_mangle]
pub unsafe extern "C-unwind" fn GetOldestRestartPoint(
    oldrecptr: *mut pg_sys::XLogRecPtr,
    oldtli: *mut pg_sys::TimeLineID,
) {
    let redo = REDO
        .lock()
        .unwrap()
        .unwrap_or(NEXT_LSN.load(Ordering::Relaxed));
    // SAFETY: out-pointers.
    unsafe {
        *oldrecptr = redo;
        *oldtli = 1;
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn GetFlushRecPtr(
    insert_tli: *mut pg_sys::TimeLineID,
) -> pg_sys::XLogRecPtr {
    if !insert_tli.is_null() {
        // SAFETY: an out-pointer.
        unsafe { *insert_tli = 1 };
    }
    NEXT_LSN.load(Ordering::Relaxed)
}

/// xlogreader.c over the records of `set_wal_since_redo` (by default none):
/// the read after them finds the end, as read_local_xlog_page_no_wait
/// reports it.
#[no_mangle]
pub unsafe extern "C-unwind" fn XLogReaderAllocate(
    _wal_segment_size: c_int,
    _waldir: *const std::ffi::c_char,
    _routine: *mut pg_sys::XLogReaderRoutine,
    private_data: *mut std::ffi::c_void,
) -> *mut pg_sys::XLogReaderState {
    // SAFETY: room for a reader.
    unsafe {
        let r =
            libc::calloc(1, size_of::<pg_sys::XLogReaderState>()).cast::<pg_sys::XLogReaderState>();
        (*r).private_data = private_data;
        r
    }
}

#[no_mangle]
pub extern "C-unwind" fn XLogBeginRead(
    _state: *mut pg_sys::XLogReaderState,
    _rec_ptr: pg_sys::XLogRecPtr,
) {
}

#[no_mangle]
pub unsafe extern "C-unwind" fn XLogReadRecord(
    state: *mut pg_sys::XLogReaderState,
    errormsg: *mut *mut std::ffi::c_char,
) -> *mut pg_sys::XLogRecord {
    let next = RECORDS.lock().unwrap().pop_front();
    // SAFETY: a reader of XLogReaderAllocate over read_local_xlog_page_no_wait's
    // state; the record and its main data are left for the reader to keep.
    unsafe {
        *errormsg = std::ptr::null_mut();
        match next {
            None => {
                (*(*state)
                    .private_data
                    .cast::<pg_sys::ReadLocalXLogPageNoWaitPrivate>())
                .end_of_wal = true;
                std::ptr::null_mut()
            }
            Some(Record::Invalid(message)) => {
                *errormsg = message.as_ptr().cast_mut();
                std::ptr::null_mut()
            }
            Some(Record::Checkpoint) => {
                if let Some(redo) = REDO.lock().unwrap().as_mut() {
                    *redo += 1;
                }
                super::elog::throw(
                    pgrx::PgSqlErrorCode::ERRCODE_UNDEFINED_FILE,
                    "requested WAL segment pg_wal/000000010000000000000001 has already been removed"
                        .into(),
                )
            }
            Some(Record::Truncate {
                rmid,
                info,
                locator,
                flags,
                past_end,
            }) => {
                let xlrec = Box::leak(Box::new(pg_sys::xl_smgr_truncate {
                    blkno: 0,
                    rlocator: locator,
                    flags: flags as c_int,
                }));
                let d = libc::calloc(1, size_of::<pg_sys::DecodedXLogRecord>())
                    .cast::<pg_sys::DecodedXLogRecord>();
                (*d).header.xl_rmid = rmid;
                (*d).header.xl_info = info;
                (*d).main_data = (xlrec as *mut pg_sys::xl_smgr_truncate).cast();
                (*d).main_data_len = size_of::<pg_sys::xl_smgr_truncate>() as u32;
                (*state).record = d;
                (*state).ReadRecPtr = if past_end {
                    pg_sys::XLogRecPtr::MAX
                } else {
                    REDO.lock().unwrap().unwrap_or(0)
                };
                &mut (*d).header
            }
        }
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn XLogReaderFree(state: *mut pg_sys::XLogReaderState) {
    // SAFETY: a reader of XLogReaderAllocate.
    unsafe { libc::free(state.cast()) }
}

#[no_mangle]
pub extern "C-unwind" fn WaitLatch(
    _latch: *mut pg_sys::Latch,
    wake_events: c_int,
    timeout: c_long,
    _wait_event_info: u32,
) -> c_int {
    super::steps::record(super::steps::Step::Waited);
    super::mq::diagnostic_latch_wait(wake_events);
    std::thread::sleep(std::time::Duration::from_millis(timeout.clamp(1, 10) as u64));
    wake_events & pg_sys::WL_TIMEOUT as c_int
}

#[no_mangle]
pub extern "C-unwind" fn ResetLatch(latch: *mut pg_sys::Latch) {
    if !latch.is_null() {
        unsafe { (&raw mut (*latch).is_set).write_volatile(0) };
    }
}

#[no_mangle]
pub extern "C-unwind" fn SetLatch(latch: *mut pg_sys::Latch) {
    super::steps::record(super::steps::Step::Woke);
    super::mq::diagnostic_latch_wake(latch);
    if !latch.is_null() {
        unsafe { (&raw mut (*latch).is_set).write_volatile(1) };
    }
}

/// The callbacks before_shmem_exit registered in this process and their
/// arguments: a worker's process runs them when it ends (parallel.rs
/// `run_worker`), as shmem_exit does.
pub static SHMEM_EXIT: Mutex<Vec<(pg_sys::pg_on_exit_callback, usize)>> = Mutex::new(Vec::new());

#[no_mangle]
pub extern "C-unwind" fn before_shmem_exit(
    function: pg_sys::pg_on_exit_callback,
    arg: pg_sys::Datum,
) {
    SHMEM_EXIT.lock().unwrap().push((function, arg.value()));
}

#[no_mangle]
pub extern "C-unwind" fn pgstat_report_tempfile(_filesize: usize) {}
