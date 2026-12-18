//! WAL records used by a DIRECT load, and the checksum setting.

use pgrx::pg_sys;

pub use pg_sys::{RelFileLocator, XLogRecPtr};

/// `log_newpage(&locator, MAIN_FORKNUM, blkno, page, true)`.
pub fn log_newpage(
    locator: RelFileLocator,
    blkno: pg_sys::BlockNumber,
    page: &mut [u8],
) -> XLogRecPtr {
    assert_eq!(page.len(), pg_sys::BLCKSZ as usize);
    let mut locator = locator;
    // SAFETY: a BLCKSZ page (log_newpage may set its LSN) and a locator on the stack.
    unsafe {
        pg_sys::log_newpage(
            &mut locator,
            pg_sys::ForkNumber::MAIN_FORKNUM,
            blkno,
            page.as_mut_ptr().cast(),
            true,
        )
    }
}

/// `log_newpages(&locator, MAIN_FORKNUM, n, blknos, pages, true)`: the
/// pages' LSNs are set.
pub fn log_newpages(
    locator: RelFileLocator,
    blknos: &[pg_sys::BlockNumber],
    pages: &[pg_sys::Page],
) {
    assert_eq!(blknos.len(), pages.len());
    let mut locator = locator;
    // SAFETY: as many block numbers as BLCKSZ pages; a locator on the stack.
    unsafe {
        pg_sys::log_newpages(
            &mut locator,
            pg_sys::ForkNumber::MAIN_FORKNUM,
            blknos.len() as i32,
            blknos.as_ptr() as *mut _,
            pages.as_ptr() as *mut _,
            true,
        )
    }
}

/// `XLogFlush(lsn)`.
pub fn flush(lsn: XLogRecPtr) {
    // SAFETY: plain call.
    unsafe { pg_sys::XLogFlush(lsn) }
}

/// `XLogFlush(XLogInsert(RM_XLOG_ID, XLOG_NOOP))`: the transaction's XID
/// reaches WAL before any page of the load reaches the data file.
pub fn insert_noop_and_flush() {
    // SAFETY: plain calls inside a transaction that has an XID.
    unsafe {
        pg_sys::XLogBeginInsert();
        let lsn = pg_sys::XLogInsert(0 /* RM_XLOG_ID */, pg_sys::XLOG_NOOP as u8);
        pg_sys::XLogFlush(lsn);
    }
}

/// `DataChecksumsEnabled()`.
pub fn data_checksums_enabled() -> bool {
    // SAFETY: plain call.
    unsafe { pg_sys::DataChecksumsEnabled() }
}

/// For each of `locators`, whether WAL from the redo point of the last
/// completed checkpoint to the flushed end holds an `XLOG_SMGR_TRUNCATE` of
/// its main fork.  Crash recovery replays such a cut after any page written
/// past it without WAL.  A checkpoint that completes under the scan moves the
/// redo point (and may remove the WAL being read); the scan then starts over
/// from the new point (ppbl_ring::walscan).
pub fn truncated_since_redo(locators: impl Iterator<Item = RelFileLocator>) -> Vec<bool> {
    let targets: Vec<_> = locators.map(|l| (l.spcOid, l.dbOid, l.relNumber)).collect();
    // SAFETY: plain call; a null TLI pointer is allowed.
    let end = unsafe { pg_sys::GetFlushRecPtr(std::ptr::null_mut()) };
    ppbl_ring::walscan::scan_from_redo(
        last_checkpoint_redo,
        |start| {
            super::pgtry::try_pg(|| {
                ppbl_ring::walscan::find_truncated(&targets, Truncations::open(start, end))
            })
        },
        |caught| caught.flush(),
    )
    .unwrap_or_else(|caught| caught.rethrow())
}

/// Bytes of WAL from the redo point of the last completed checkpoint to the
/// flushed end: what `truncated_since_redo` reads.
pub fn wal_since_redo() -> u64 {
    // SAFETY: plain call; a null TLI pointer is allowed.
    let end = unsafe { pg_sys::GetFlushRecPtr(std::ptr::null_mut()) };
    end.saturating_sub(last_checkpoint_redo())
}

/// Logs in full the pages `first..end` of the main fork of `locator`, a
/// permanent relation's, read back from the file: crash recovery restores
/// them after replaying any earlier truncation of the relation.  The
/// transaction's commit record, which follows them, flushes them.
pub fn log_written_pages(
    locator: RelFileLocator,
    first: pg_sys::BlockNumber,
    end: pg_sys::BlockNumber,
) {
    const BATCH: usize = pg_sys::XLR_MAX_BLOCK_ID as usize;
    let smgr = super::smgr::Smgr::open(locator, pg_sys::INVALID_PROC_NUMBER);
    let mut blocks = vec![super::page::Block([0; pg_sys::BLCKSZ as usize]); BATCH];
    let mut blkno = first;
    while blkno < end {
        let n = ((end - blkno) as usize).min(BATCH);
        smgr.read_blocks(blkno, &mut blocks[..n]);
        let blknos: Vec<_> = (0..n).map(|j| blkno + j as pg_sys::BlockNumber).collect();
        let pages: Vec<pg_sys::Page> = blocks[..n]
            .iter_mut()
            .map(|b| b.0.as_mut_ptr() as pg_sys::Page)
            .collect();
        log_newpages(locator, &blknos, &pages);
        blkno += n as pg_sys::BlockNumber;
    }
    smgr.close();
}

/// `GetOldestRestartPoint`: the redo point crash recovery would start from.
fn last_checkpoint_redo() -> u64 {
    let mut redo: XLogRecPtr = 0;
    let mut tli: pg_sys::TimeLineID = 0;
    // SAFETY: two out-parameters on the stack.
    unsafe { pg_sys::GetOldestRestartPoint(&mut redo, &mut tli) };
    redo
}

/// The relations, as (tablespace, database, relfilenumber), whose main fork
/// an `XLOG_SMGR_TRUNCATE` cuts, in WAL order from `start` to `end`; read by
/// a WAL reader over the local `pg_wal` that does not wait for more WAL.
struct Truncations {
    reader: *mut pg_sys::XLogReaderState,
    // the reader's page_read callback sets end_of_wal here
    private: Box<pg_sys::ReadLocalXLogPageNoWaitPrivate>,
    end: XLogRecPtr,
}

impl Truncations {
    fn open(start: XLogRecPtr, end: XLogRecPtr) -> Truncations {
        let mut private = Box::new(pg_sys::ReadLocalXLogPageNoWaitPrivate { end_of_wal: false });
        let mut routine = pg_sys::XLogReaderRoutine {
            page_read: Some(super::raw::read_local_xlog_page_no_wait),
            segment_open: Some(super::raw::wal_segment_open),
            segment_close: Some(super::raw::wal_segment_close),
        };
        // SAFETY: XLogReaderAllocate copies the routine; the private struct
        // is boxed and outlives the reader, which Drop frees.
        let reader = unsafe {
            pg_sys::XLogReaderAllocate(
                pg_sys::wal_segment_size,
                std::ptr::null(),
                &mut routine,
                (&mut *private as *mut pg_sys::ReadLocalXLogPageNoWaitPrivate).cast(),
            )
        };
        if reader.is_null() {
            super::error::raise(
                pgrx::PgSqlErrorCode::ERRCODE_OUT_OF_MEMORY,
                "out of memory while allocating a WAL reading processor",
            );
        }
        let out = Truncations {
            reader,
            private,
            end,
        };
        // SAFETY: a reader just allocated; a redo point starts a record.
        unsafe { pg_sys::XLogBeginRead(out.reader, start) };
        out
    }
}

impl Iterator for Truncations {
    type Item = (pg_sys::Oid, pg_sys::Oid, pg_sys::RelFileNumber);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let mut errormsg: *mut std::ffi::c_char = std::ptr::null_mut();
            // SAFETY: the reader, positioned by XLogBeginRead.
            let record = unsafe { pg_sys::XLogReadRecord(self.reader, &mut errormsg) };
            if record.is_null() {
                if self.private.end_of_wal {
                    return None;
                }
                let msg = if errormsg.is_null() {
                    Default::default()
                } else {
                    // SAFETY: a NUL-terminated message in the reader's buffer.
                    unsafe { std::ffi::CStr::from_ptr(errormsg) }.to_string_lossy()
                };
                super::error::internal(format_args!("could not read WAL: {msg}"));
            }
            // SAFETY: the record XLogReadRecord just decoded; its main data is
            // an xl_smgr_truncate when the header says so.
            unsafe {
                if (*self.reader).ReadRecPtr >= self.end {
                    return None;
                }
                let decoded = &*(*self.reader).record;
                let info = decoded.header.xl_info & !(pg_sys::XLR_INFO_MASK as u8);
                if u32::from(decoded.header.xl_rmid) == pg_sys::RmgrIds::RM_SMGR_ID
                    && info == pg_sys::XLOG_SMGR_TRUNCATE as u8
                {
                    let xlrec = &*decoded.main_data.cast::<pg_sys::xl_smgr_truncate>();
                    if xlrec.flags & pg_sys::SMGR_TRUNCATE_HEAP as i32 != 0 {
                        let l = xlrec.rlocator;
                        return Some((l.spcOid, l.dbOid, l.relNumber));
                    }
                }
            }
        }
    }
}

impl Drop for Truncations {
    fn drop(&mut self) {
        // SAFETY: the reader open allocated; it closes its open segment.
        unsafe { pg_sys::XLogReaderFree(self.reader) }
    }
}
