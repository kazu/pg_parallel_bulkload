//! Duplicates of a unique index (DUPLICATE_ERRORS, ON_DUPLICATE_KEEP,
//! DUPLICATE_BADFILE), resolved as pg_bulkload's _bt_mergeload does but in
//! two places (notes/T5.md 7): a range's job merges every entry into its
//! subtree and hands each group of entries with equal keys, in the order it
//! merged them, to a `GroupSink`; the leader replays the group as
//! _bt_mergeload would have seen it, with the new entries (from the runs)
//! and the old ones (from the old index) as its two inputs: a row already
//! gone is skipped, else the loser (ON_DUPLICATE_KEEP between old and new,
//! the later one between new and new) is deleted from the heap, written to
//! the bad file and counted; more than DUPLICATE_ERRORS of them is an ERROR.
//! The leader's own process resolves a group at once; a pool's worker writes
//! it to its file for the leader, which resolves an index's groups once all
//! its jobs are done.

use std::ffi::CString;
use std::mem::size_of;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::bl::{self, OnDuplicate};
use crate::pg::btree::{self, IndexRel, ItemPointerData};
use crate::pg::error;
use crate::pg::fd::{self, Stream};
use crate::pg::fileset::{File, SharedFileSet};
use crate::pg::relation::Rel;
use crate::shm::{self, Pod};

/// pg_bulkload's Spooler fields about duplicates.
pub struct Duplicates {
    pub on_duplicate: OnDuplicate,
    pub max_dup_errors: i64,
    /// existing rows deleted
    pub dup_old: i64,
    /// loaded rows deleted
    pub dup_new: i64,
    /// None: not written
    pub dup_badfile: Option<String>,
    pub dup_fp: Option<Stream>,
}

impl Duplicates {
    pub fn new(
        on_duplicate: OnDuplicate,
        max_dup_errors: i64,
        dup_badfile: Option<String>,
    ) -> Duplicates {
        Duplicates {
            on_duplicate,
            max_dup_errors,
            dup_old: 0,
            dup_new: 0,
            dup_badfile,
            dup_fp: None,
        }
    }

    fn too_many(&self) -> bool {
        self.dup_old + self.dup_new > self.max_dup_errors
    }

    /// One group of entries with equal keys of `index`, `new` in TID order
    /// and `old` in the old index's order: `_bt_mergeload`'s resolution.
    pub fn resolve_group(
        &mut self,
        heap: &Rel,
        index: IndexRel,
        new: &[ItemPointerData],
        old: &[ItemPointerData],
    ) {
        let (mut news, mut olds) = (new.iter().copied(), old.iter().copied());
        let (mut itup, mut itup2) = (news.next(), olds.next());
        loop {
            if self.too_many() {
                too_many_duplicates();
            }
            match (itup, itup2) {
                // the old entries left stay in the index as they are
                (None, _) => return,
                (Some(t1), Some(t2)) => {
                    // a row already gone (an earlier index's duplicate) is skipped
                    if !btree::heap_is_visible(heap, t1) {
                        itup = news.next();
                    } else if !btree::heap_is_visible(heap, t2) {
                        itup2 = olds.next();
                    } else if self.on_duplicate == OnDuplicate::KeepNew {
                        self.dup_old += 1;
                        self.remove(heap, t2, index);
                        itup2 = olds.next();
                    } else {
                        self.dup_new += 1;
                        self.remove(heap, t1, index);
                        itup = news.next();
                    }
                }
                (Some(t1), None) => {
                    // among the new rows the first stays, unless it is gone
                    let mut kept = t1;
                    for n in news.by_ref() {
                        if !btree::heap_is_visible(heap, n) {
                            continue;
                        }
                        if !btree::heap_is_visible(heap, kept) {
                            kept = n;
                            continue;
                        }
                        self.dup_new += 1;
                        self.remove(heap, n, index);
                        if self.too_many() {
                            too_many_duplicates();
                        }
                    }
                    return;
                }
            }
        }
    }

    /// Delete the heap row at `tid`, write it to the bad file and report it (`remove_duplicate`).
    fn remove(&mut self, heap: &Rel, tid: ItemPointerData, index: IndexRel) {
        if let Some(text) = btree::delete_heap_row(heap, tid) {
            if let Some(path) = &self.dup_badfile {
                if self.dup_fp.is_none() {
                    let cpath = CString::new(path.as_str()).expect("no NUL in the path");
                    match Stream::allocate(&cpath, c"w") {
                        Ok(fp) => self.dup_fp = Some(fp),
                        Err(errno) => error::raise_file(
                            errno,
                            format!("could not open duplicate bad file \"{path}\""),
                        ),
                    }
                }
                let fp = self.dup_fp.as_ref().expect("an open bad file");
                if !fp.write_all(text.as_bytes()) || !fp.put_byte(b'\n') || !fp.flush() {
                    error::raise_file(
                        fd::last_errno(),
                        format!("could not write parse badfile \"{path}\""),
                    );
                }
            }
        }
        bl::logger::log(
            pgrx::pg_sys::WARNING as i32,
            &format!(
                "Duplicate error Record {}: Rejected - duplicate key value violates unique constraint \"{}\"\n",
                self.dup_old + self.dup_new,
                btree::relation_name(index)
            ),
        );
    }
}

fn too_many_duplicates() -> ! {
    error::internal("Maximum duplicate error count exceeded")
}

/// Where a job hands a group: `(build, new, old)`.
pub type GroupSink<'a> = dyn FnMut(usize, &[ItemPointerData], &[ItemPointerData]) + 'a;

/// A group in a worker's file: the header, then `nnew + nold` TIDs.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct GroupHeader {
    pub build: u32,
    pub nnew: u32,
    pub nold: u32,
    _pad: u32,
}

// SAFETY: repr(C), all-zero valid.
unsafe impl Pod for GroupHeader {}

/// A TID in a worker's file, padded to 8 bytes.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Tid {
    pub tid: ItemPointerData,
    _pad: u16,
}

// SAFETY: repr(C), all-zero valid.
unsafe impl Pod for Tid {}

fn file_name(w: usize) -> CString {
    CString::new(format!("dup{w}")).expect("a short name")
}

/// A worker's groups, written to its file of the pool's set, each one
/// counted in `groups` for the leader as soon as it is on disk.
pub struct GroupLog<'a> {
    file: File,
    offset: u64,
    buf: Vec<u8>,
    groups: &'a AtomicU64,
}

impl<'a> GroupLog<'a> {
    pub fn create(set: &SharedFileSet, w: usize, groups: &'a AtomicU64) -> GroupLog<'a> {
        GroupLog {
            file: set.create(&file_name(w)),
            offset: 0,
            buf: Vec::new(),
            groups,
        }
    }

    pub fn push(&mut self, build: usize, new: &[ItemPointerData], old: &[ItemPointerData]) {
        let header = GroupHeader {
            build: build as u32,
            nnew: new.len() as u32,
            nold: old.len() as u32,
            _pad: 0,
        };
        self.buf.clear();
        self.buf.extend_from_slice(
            &shm::view_slice_bytes::<GroupHeader, { size_of::<GroupHeader>() }>(&[header])[0],
        );
        for &tid in new.iter().chain(old) {
            let t = Tid { tid, _pad: 0 };
            self.buf
                .extend_from_slice(&shm::view_slice_bytes::<Tid, { size_of::<Tid>() }>(&[t])[0]);
        }
        if let Err(errno) = self.file.write_at(&self.buf, self.offset) {
            error::raise_file(errno, "could not write the duplicates file".to_string());
        }
        self.offset += self.buf.len() as u64;
        self.groups.fetch_add(1, Ordering::Release);
    }

    pub fn close(self) {
        self.file.close();
    }
}

/// The leader's side of the workers' files: a reader per worker, opened
/// when the worker has written a group.
pub struct GroupLogs<'a> {
    set: SharedFileSet,
    files: Vec<Option<File>>,
    /// per worker: the next group's offset and the groups read so far
    next: Vec<(u64, u64)>,
    /// per worker: its count of groups written
    groups: Vec<&'a AtomicU64>,
}

impl<'a> GroupLogs<'a> {
    pub fn open(set: SharedFileSet, groups: Vec<&'a AtomicU64>) -> GroupLogs<'a> {
        GroupLogs {
            set,
            files: (0..groups.len()).map(|_| None).collect(),
            next: vec![(0, 0); groups.len()],
            groups,
        }
    }

    /// Every worker's groups of `build` (all written: its jobs are done),
    /// in worker order, resolved.
    pub fn resolve(&mut self, build: usize, heap: &Rel, index: IndexRel, dups: &mut Duplicates) {
        let mut tids: Vec<Tid> = Vec::new();
        let mut plain: Vec<ItemPointerData> = Vec::new();
        for w in 0..self.files.len() {
            let written = self.groups[w].load(Ordering::Acquire);
            while self.next[w].1 < written {
                let file = self.files[w].get_or_insert_with(|| self.set.open(&file_name(w)));
                let (offset, _) = self.next[w];
                let mut header = [GroupHeader::default()];
                read_exact(
                    file,
                    shm::view_slice_bytes_mut::<GroupHeader, { size_of::<GroupHeader>() }>(
                        &mut header,
                    ),
                    offset,
                );
                let h = header[0];
                if h.build as usize != build {
                    // a later build's group: the worker is past this build
                    break;
                }
                let n = (h.nnew + h.nold) as usize;
                tids.clear();
                tids.resize(n, Tid::default());
                read_exact(
                    file,
                    shm::view_slice_bytes_mut::<Tid, { size_of::<Tid>() }>(&mut tids),
                    offset + size_of::<GroupHeader>() as u64,
                );
                plain.clear();
                plain.extend(tids.iter().map(|t| t.tid));
                let (new, old) = plain.split_at(h.nnew as usize);
                dups.resolve_group(heap, index, new, old);
                self.next[w] = (
                    offset + (size_of::<GroupHeader>() + n * size_of::<Tid>()) as u64,
                    self.next[w].1 + 1,
                );
            }
        }
    }

    pub fn close(self) {
        for f in self.files.into_iter().flatten() {
            f.close();
        }
    }
}

fn read_exact<const N: usize>(file: &File, buf: &mut [[u8; N]], offset: u64) {
    let bytes = buf.as_flattened_mut();
    match file.read_at(bytes, offset) {
        Ok(n) if n == bytes.len() => {}
        Ok(_) => error::internal("short read of the duplicates file"),
        Err(errno) => error::raise_file(errno, "could not read the duplicates file".to_string()),
    }
}
