//! A single backend's DIRECT heap writer, using the parallel writer's page
//! assembly and the same loadstatus, WAL, and file-sync ordering.

use pgrx::pg_sys;

use crate::direct::{open_segment, relation_path, BlockAllocator, DirectWriter, Stamp};
use crate::loadstatus::LoadStatusFile;
use crate::pg::error;
use crate::pg::fd::{self, Fd};
use crate::pg::relation::{BlockNumber, Rel, RelFileLocator};
use crate::pg::tuple::Tuple;
use crate::pg::{xact, xlog};

pub struct LocalDirectWriter {
    writer: Option<DirectWriter<'static>>,
    locator: RelFileLocator,
    backend: pg_sys::ProcNumber,
    first_block: BlockNumber,
    needs_wal: bool,
    finished: bool,
}

impl LocalDirectWriter {
    /// The caller holds an exclusive relation lock until close or abort.
    pub fn open(rel: &Rel, extent_blocks: u32) -> LocalDirectWriter {
        let first_block = rel.number_of_blocks();
        let locator = rel.locator();
        let needs_wal = rel.needs_wal();
        let log_first_page =
            rel.persistence() == pg_sys::RELPERSISTENCE_PERMANENT && !rel.is_local();
        let stamp = Stamp {
            xid: xact::current_xid(),
            cid: xact::current_cid(true),
        };
        let alloc = BlockAllocator::local(first_block, extent_blocks, log_first_page);
        if log_first_page {
            xlog::insert_noop_and_flush();
        }
        let mut writer = DirectWriter::open_owned(rel, locator, stamp, alloc);
        // The LSF's create method cleans up on its own write failure. After
        // it succeeds, no PostgreSQL operation can ERROR before the caller
        // receives this owner and can invoke abort.
        let lsf = Box::new(LoadStatusFile::create(rel.oid(), locator, first_block));
        writer.set_owned_loadstatus(lsf);
        LocalDirectWriter {
            writer: Some(writer),
            locator,
            backend: rel.get_backend(),
            first_block,
            needs_wal,
            finished: false,
        }
    }

    /// The inserted tuple's t_self is set for the caller's index spool.
    pub fn add(&mut self, tuple: Tuple) {
        self.writer
            .as_mut()
            .expect("an open DIRECT writer")
            .add(tuple);
    }

    /// Flush pages, protect against WAL-replayed truncation, sync the data,
    /// then remove the loadstatus file. A caught ERROR can still call abort.
    pub fn close(&mut self) -> BlockNumber {
        let writer = self.writer.as_mut().expect("an open DIRECT writer");
        let end_block = writer.written_end();
        writer.finish();
        self.protect_appended_pages(end_block);
        if end_block > self.first_block {
            self.sync_segments();
        }
        self.writer
            .as_ref()
            .expect("an open DIRECT writer")
            .owned_loadstatus()
            .unlink_retry();
        self.writer = None;
        self.finished = true;
        end_block
    }

    /// Called by the outer PostgreSQL ERROR catch. Repeated calls are safe.
    pub fn abort(&mut self) {
        if self.finished {
            return;
        }
        if let Some(writer) = self.writer.as_mut() {
            writer.abort();
        }
        self.sync_segments();
        if let Some(writer) = self.writer.as_ref() {
            writer.owned_loadstatus().unlink_retry();
        }
        self.writer = None;
        self.finished = true;
    }

    fn protect_appended_pages(&self, end_block: BlockNumber) {
        if end_block <= self.first_block || !self.needs_wal {
            return;
        }
        let bytes = u64::from(end_block - self.first_block) * pg_sys::BLCKSZ as u64;
        let log = ppbl_ring::walscan::pages_to_log(&[bytes], xlog::wal_since_redo(), || {
            xlog::truncated_since_redo(std::iter::once(self.locator))
        });
        if log[0] {
            xlog::log_written_pages(self.locator, self.first_block, end_block);
        }
    }

    fn sync_segments(&self) {
        // The old DIRECT writer fsyncs even a temporary relation's open
        // segment. Its backend-specific path differs from permanent files.
        let started =
            std::iter::once((relation_path(self.locator, self.backend), self.first_block));
        let segments =
            ppbl_ring::sync::segments_to_sync(started, pg_sys::RELSEG_SIZE, fd::fsync_enabled());
        for (base, first) in segments {
            if let Err(failed) = ppbl_ring::sync::each_segment(
                &base,
                first,
                open_segment,
                |fd| fd.fsync(),
                Fd::close,
            ) {
                for failure in failed {
                    let (errno, message) = ppbl_ring::sync::failed_warning(&failure, "sync");
                    error::warn_file(errno, message);
                }
            }
        }
    }
}
