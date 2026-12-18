//! The fsync(2)s of the table files a load wrote, made on a thread of their
//! own: the writers leave the write-back to the kernel, and the leader starts
//! the fsyncs once every worker has written its rows and runs and goes on
//! with the merge meanwhile; the thread unlinks the loadstatus files as soon
//! as the fsyncs are done (git_task 021).  Another thread starts the
//! write-back of each index written outside the WAL (`flushes_at_commit`)
//! once its build is done, beside the rest of the merge, so that a later
//! fsync finds its pages written.

use std::convert::Infallible;
use std::io;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// What the syncing thread did, once `sync_while` or `sync_handed_while`
/// has waited for it.
#[derive(Default)]
pub struct Synced<E> {
    /// the error of each call that failed
    pub failed: Vec<E>,
    /// the thread's time in the calls
    pub sync: Duration,
    /// how long the caller waited for the thread once `work` was done
    pub wait: Duration,
}

/// Run `work` on this thread while another calls `sync` on each of `files`
/// in order and then `then`; returns `work`'s result and what the other
/// thread did, once it is done.  The thread is made between `mask()` and the
/// drop of what it returned, so a signal mask set there is the new thread's
/// and no longer this thread's while `work` runs.  The error when the mask or
/// the thread cannot be made; neither `then` nor `work` has run then.  With
/// no `files`, neither is made: `then`, then `work`, on this thread.
pub fn sync_while<T: Sync, E: Send + Default, G, R>(
    files: &[T],
    sync: impl Fn(&T) -> Result<(), E> + Sync,
    then: impl FnOnce() + Send,
    mask: impl FnOnce() -> io::Result<G>,
    work: impl FnOnce() -> R,
) -> io::Result<(R, Synced<E>)> {
    if files.is_empty() {
        then();
        return Ok((work(), Synced::default()));
    }
    std::thread::scope(|scope| {
        let masked = mask()?;
        let sync = &sync;
        let thread = std::thread::Builder::new().spawn_scoped(scope, move || {
            let started = Instant::now();
            let failed = files.iter().filter_map(|f| sync(f).err()).collect();
            let sync = started.elapsed();
            then();
            (failed, sync)
        })?;
        drop(masked);
        let result = work();
        let waiting = Instant::now();
        let (failed, sync) = thread.join().expect("the syncing thread does not panic");
        let wait = waiting.elapsed();
        Ok((result, Synced { failed, sync, wait }))
    })
}

/// Run `work` on this thread while another calls `call` on each file `work`
/// hands it, in the order handed, until `work` is done and every file handed
/// has had its call; then `work`'s result and what the other thread did.
/// `work` hands a file to the function it is given, which does not wait; a
/// thread that has panicked drops the file, and `sync_handed_while` panics
/// once `work` is done.  The thread is made between `mask()` and the drop of
/// what it returned, as in `sync_while`; the error when the mask or the
/// thread cannot be made, `work` has not run then.
pub fn sync_handed_while<T: Send, E: Send, G, R>(
    call: impl Fn(&T) -> Result<(), E> + Send,
    mask: impl FnOnce() -> io::Result<G>,
    work: impl FnOnce(&dyn Fn(T)) -> R,
) -> io::Result<(R, Synced<E>)> {
    std::thread::scope(|scope| {
        let masked = mask()?;
        let (handoff, handed) = mpsc::channel();
        let thread = std::thread::Builder::new().spawn_scoped(scope, move || {
            let mut failed = Vec::new();
            let mut sync = Duration::ZERO;
            for f in handed {
                let started = Instant::now();
                failed.extend(call(&f).err());
                sync += started.elapsed();
            }
            (failed, sync)
        })?;
        drop(masked);
        let result = work(&|f: T| {
            let _ = handoff.send(f);
        });
        drop(handoff);
        let waiting = Instant::now();
        let (failed, sync) = thread.join().expect("the syncing thread does not panic");
        let wait = waiting.elapsed();
        Ok((result, Synced { failed, sync, wait }))
    })
}

/// Whether an index build's files are written back while the merge goes on:
/// a B-tree the loader builds by ranges (`ranged`), not in the WAL
/// (`needs_wal`), with the `fsync` setting on.  COMMIT then fsyncs such an
/// index, or writes it to the WAL when it is smaller than
/// `wal_skip_threshold`; an unlogged one waits for a checkpoint instead.
pub fn flushes_at_commit(ranged: bool, needs_wal: bool, fsync_enabled: bool) -> bool {
    ranged && !needs_wal && fsync_enabled
}

/// How a load ends the thread its work handed files to, given its work's
/// `sync_handed_while` result (none when the work made no such thread), with
/// the merge's result inside: `warn_handed` with the failed calls on the
/// files handed, then `rethrow` with the merge's error; returns what the
/// thread did.  When the thread could not be made, `handed_unstarted`.
/// `handed_unstarted` and `rethrow` do not return.
#[allow(clippy::type_complexity)]
pub fn end_syncs<C, E>(
    handed: Option<io::Result<(Result<(), C>, Synced<E>)>>,
    handed_unstarted: impl FnOnce(io::Error) -> Infallible,
    warn_handed: impl FnOnce(&[E]),
    rethrow: impl FnOnce(C) -> Infallible,
) -> Option<Synced<E>> {
    handed.map(|handed| {
        let Ok((merged, flushed)) = handed.map_err(handed_unstarted);
        warn_handed(&flushed.failed);
        let Ok(()) = merged.map_err(rethrow);
        flushed
    })
}

/// The path of segment file `segno` of the relation whose first segment file
/// is `base`, as md.c names it.
pub fn segment_name(base: &str, segno: u32) -> String {
    if segno > 0 {
        format!("{base}.{segno}")
    } else {
        base.to_owned()
    }
}

/// A segment file `each_segment` could not open (its path), or its call or
/// close that failed, with the errno.
#[derive(Debug, PartialEq)]
pub enum Failed {
    Open(String, i32),
    Call(i32),
    Close(i32),
}

/// Call `call` on the segment files of the relation at `base` numbered
/// `first` on, one at a time: each opened by its path with `open`, and
/// closed with `close` before the next opens, until one does not exist
/// (`Err(ENOENT)`): the segment files from the one a load began in to its
/// end (the inactive, empty segments md.c may keep after them included).
/// Any other failure to open ends the files too; the failures, in order, are
/// the error.
pub fn each_segment<F>(
    base: &str,
    first: u32,
    mut open: impl FnMut(&str) -> Result<F, i32>,
    mut call: impl FnMut(&F) -> Result<(), i32>,
    mut close: impl FnMut(F) -> Result<(), i32>,
) -> Result<(), Vec<Failed>> {
    let mut failed = Vec::new();
    for segno in first..=u32::MAX {
        let name = segment_name(base, segno);
        let file = match open(&name) {
            Ok(file) => file,
            Err(libc::ENOENT) => break,
            Err(errno) => {
                failed.push(Failed::Open(name, errno));
                break;
            }
        };
        failed.extend(call(&file).err().map(Failed::Call));
        failed.extend(close(file).err().map(Failed::Close));
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(failed)
    }
}

/// How a load's syncs end: `warn` with each of `failed`, then `unlink` the
/// loadstatus files, which go only once every sync is done.  A `failed` that
/// syncs as it is drawn has run all its syncs before `unlink`.
pub fn warn_then_unlink<F>(
    failed: impl Iterator<Item = F>,
    warn: impl FnMut(F),
    unlink: impl FnOnce(),
) {
    failed.for_each(warn);
    unlink();
}

/// The cores busy over `wall` that used `cpu` seconds of CPU, leaving out the
/// `waited` seconds in it that the leader only waited for the threads above.
pub fn cores_busy(cpu: f64, wall: Duration, waited: f64) -> f64 {
    cpu / (wall.as_secs_f64() - waited).max(1e-9)
}

/// The segment files to sync of the relations a load wrote, each given with
/// the block the load began at: the relation and the number of the segment
/// file holding that block (`relseg_size` blocks a file), for
/// `each_segment`; none with the `fsync` setting off, as `pg_fsync` syncs
/// nothing then.
pub fn segments_to_sync<F>(
    started: impl IntoIterator<Item = (F, u32)>,
    relseg_size: u32,
    fsync_enabled: bool,
) -> Vec<(F, u32)> {
    started
        .into_iter()
        .filter(|_| fsync_enabled)
        .map(|(file, block)| (file, block / relseg_size))
        .collect()
}

/// The errno and message of the WARNING for `failed`, `call` naming the call
/// on the segment file ("sync", "flush").
pub fn failed_warning(failed: &Failed, call: &str) -> (i32, String) {
    match failed {
        Failed::Open(name, errno) => (*errno, format!("could not open data file \"{name}\"")),
        Failed::Call(errno) => (*errno, format!("could not {call} data file")),
        Failed::Close(errno) => (*errno, "could not close data file".to_owned()),
    }
}
