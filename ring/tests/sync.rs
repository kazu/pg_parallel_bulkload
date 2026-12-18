use std::cell::{Cell, RefCell};
use std::io;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Barrier, Mutex};
use std::time::Duration;

use ppbl_ring::sync::{
    cores_busy, each_segment, end_syncs, failed_warning, flushes_at_commit, segment_name,
    segments_to_sync, sync_handed_while, sync_while, warn_then_unlink, Failed, Synced,
};

fn no_mask() -> io::Result<()> {
    Ok(())
}

#[test]
fn every_file_is_synced_in_order_and_work_returns_its_result() {
    let seen = Mutex::new(Vec::new());
    let (answer, synced) = sync_while(
        &[7, 3, 5],
        |&fd| {
            seen.lock().unwrap().push(fd);
            Ok::<(), i32>(())
        },
        || {},
        no_mask,
        || 42,
    )
    .unwrap();
    assert_eq!(answer, 42);
    assert_eq!(*seen.lock().unwrap(), vec![7, 3, 5]);
    assert!(synced.failed.is_empty());
}

#[test]
fn work_runs_while_a_sync_is_still_running() {
    // the sync waits for work: run one after the other, it would time out
    let (go, wait) = mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    let (_, synced) = sync_while(
        &[1],
        |_| match wait.lock().unwrap().recv_timeout(Duration::from_secs(10)) {
            Ok(()) => Ok(()),
            Err(_) => Err(libc::ETIMEDOUT),
        },
        || {},
        no_mask,
        || go.send(()).unwrap(),
    )
    .unwrap();
    assert!(synced.failed.is_empty());
}

#[test]
fn a_failed_sync_is_reported_with_its_errno_and_the_rest_go_on() {
    let seen = Mutex::new(Vec::new());
    let (_, synced) = sync_while(
        &[10, 11, 12, 13],
        |&fd| {
            seen.lock().unwrap().push(fd);
            if fd % 2 == 1 {
                Err(fd + 100)
            } else {
                Ok(())
            }
        },
        || {},
        no_mask,
        || (),
    )
    .unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![10, 11, 12, 13]);
    assert_eq!(synced.failed, vec![111, 113]);
}

#[test]
fn wait_is_the_time_after_work_until_the_syncs_end() {
    let (started, on_start) = mpsc::channel::<()>();
    let started = Mutex::new(started);
    let (_, synced) = sync_while(
        &[1],
        |_| {
            started.lock().unwrap().send(()).unwrap();
            std::thread::sleep(Duration::from_millis(60));
            Ok::<(), i32>(())
        },
        || {},
        no_mask,
        || on_start.recv().unwrap(),
    )
    .unwrap();
    assert!(synced.sync >= Duration::from_millis(60));
    assert!(synced.wait >= Duration::from_millis(30));
}

#[test]
fn the_mask_is_dropped_once_the_thread_is_made_and_before_work() {
    struct Mask<'a>(&'a AtomicBool);
    impl Drop for Mask<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let dropped = AtomicBool::new(false);
    let taken = Cell::new(0);
    let (dropped_before_work, _) = sync_while(
        &[1],
        |_| Ok::<(), i32>(()),
        || {},
        || {
            taken.set(taken.get() + 1);
            Ok(Mask(&dropped))
        },
        || dropped.load(Ordering::SeqCst),
    )
    .unwrap();
    assert_eq!(taken.get(), 1);
    assert!(dropped_before_work);
}

#[test]
fn a_mask_that_fails_is_the_error_and_neither_sync_nor_work_runs() {
    let synced = AtomicBool::new(false);
    let worked = Cell::new(false);
    let result = sync_while(
        &[1],
        |_| {
            synced.store(true, Ordering::SeqCst);
            Ok::<(), i32>(())
        },
        || unreachable!("the syncs never started"),
        || Err::<(), _>(io::Error::from_raw_os_error(libc::EINVAL)),
        || worked.set(true),
    );
    assert!(matches!(result, Err(ref e) if e.raw_os_error() == Some(libc::EINVAL)));
    assert!(!synced.load(Ordering::SeqCst));
    assert!(!worked.get());
}

#[test]
fn with_no_files_a_mask_that_fails_is_not_made_and_work_runs_alone() {
    let (answer, synced) = sync_while(
        &[] as &[i32],
        |_| -> Result<(), i32> { panic!("there is no file to sync") },
        || {},
        || Err::<(), _>(io::Error::from_raw_os_error(libc::EINVAL)),
        || 42,
    )
    .unwrap();
    assert_eq!(answer, 42);
    assert!(synced.failed.is_empty());
    assert_eq!((synced.sync, synced.wait), (Duration::ZERO, Duration::ZERO));
}

#[test]
fn handed_files_are_called_in_order_and_works_result_comes_back() {
    let seen = Mutex::new(Vec::new());
    let (answer, synced) = sync_handed_while(
        |&fd| {
            seen.lock().unwrap().push(fd);
            Ok::<(), i32>(())
        },
        no_mask,
        |hand| {
            [7, 3, 5].into_iter().for_each(hand);
            42
        },
    )
    .unwrap();
    assert_eq!(answer, 42);
    assert_eq!(*seen.lock().unwrap(), vec![7, 3, 5]);
    assert!(synced.failed.is_empty());
}

#[test]
fn neither_hand_nor_work_waits_for_a_call() {
    // each call waits for work's end: if hand waited for it, it would time out
    let (open, gate) = mpsc::channel::<()>();
    let gate = Mutex::new(gate);
    let events = Mutex::new(Vec::new());
    let (_, synced) = sync_handed_while(
        |_| match gate.lock().unwrap().recv_timeout(Duration::from_secs(10)) {
            Ok(()) => {
                events.lock().unwrap().push("call");
                Ok(())
            }
            Err(_) => Err(libc::ETIMEDOUT),
        },
        no_mask,
        |hand| {
            for fd in [1, 2] {
                hand(fd);
                events.lock().unwrap().push("handed");
            }
            events.lock().unwrap().push("work");
            open.send(()).unwrap();
            open.send(()).unwrap();
        },
    )
    .unwrap();
    assert!(synced.failed.is_empty());
    assert_eq!(
        *events.lock().unwrap(),
        vec!["handed", "handed", "work", "call", "call"]
    );
}

#[test]
fn a_failed_call_is_reported_with_its_errno_and_the_rest_go_on() {
    let seen = Mutex::new(Vec::new());
    let (_, synced) = sync_handed_while(
        |&fd| {
            seen.lock().unwrap().push(fd);
            if fd % 2 == 1 {
                Err(fd + 100)
            } else {
                Ok(())
            }
        },
        no_mask,
        |hand| (10..14).for_each(hand),
    )
    .unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![10, 11, 12, 13]);
    assert_eq!(synced.failed, vec![111, 113]);
}

#[test]
fn wait_is_the_time_after_work_until_every_call_ends() {
    let (started, on_start) = mpsc::channel::<()>();
    let started = Mutex::new(started);
    let (_, synced) = sync_handed_while(
        |_| {
            started.lock().unwrap().send(()).unwrap();
            std::thread::sleep(Duration::from_millis(50));
            Ok::<(), i32>(())
        },
        no_mask,
        |hand| {
            hand(1);
            hand(2);
            on_start.recv().unwrap();
        },
    )
    .unwrap();
    assert!(synced.sync >= Duration::from_millis(100));
    assert!(synced.wait >= Duration::from_millis(50));
}

#[test]
fn sync_is_the_time_in_the_calls_not_the_wait_for_a_file() {
    let (_, synced) = sync_handed_while(
        |_| {
            std::thread::sleep(Duration::from_millis(20));
            Ok::<(), i32>(())
        },
        no_mask,
        |hand| {
            std::thread::sleep(Duration::from_millis(300));
            hand(1);
        },
    )
    .unwrap();
    assert!(synced.sync >= Duration::from_millis(20));
    assert!(synced.sync < Duration::from_millis(300));
}

#[test]
fn the_mask_is_dropped_once_the_handed_thread_is_made_and_before_work() {
    struct Mask<'a>(&'a AtomicBool);
    impl Drop for Mask<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let dropped = AtomicBool::new(false);
    let taken = Cell::new(0);
    let (dropped_before_work, _) = sync_handed_while(
        |_: &i32| Ok::<(), i32>(()),
        || {
            taken.set(taken.get() + 1);
            Ok(Mask(&dropped))
        },
        |_| dropped.load(Ordering::SeqCst),
    )
    .unwrap();
    assert_eq!(taken.get(), 1);
    assert!(dropped_before_work);
}

#[test]
fn a_work_that_panics_ends_the_thread_and_the_panic_comes_out() {
    let seen = Mutex::new(Vec::new());
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        sync_handed_while(
            |&fd| {
                seen.lock().unwrap().push(fd);
                Ok::<(), i32>(())
            },
            no_mask,
            |hand| {
                hand(4);
                std::panic::resume_unwind(Box::new("work"))
            },
        )
    }));
    assert!(result.is_err());
    assert_eq!(*seen.lock().unwrap(), vec![4]);
}

#[test]
fn a_segment_is_named_as_md_names_it() {
    assert_eq!(segment_name("base/5/16384", 0), "base/5/16384");
    assert_eq!(segment_name("base/5/16384", 2), "base/5/16384.2");
}

/// `each_segment` on the segment files of `base` from `first`, of which
/// `segments` exist, with `call` and `close` failing as given: the calls made,
/// in order, and the result.
fn each_of(
    first: u32,
    segments: u32,
    open: impl Fn(&str) -> Option<i32>,
    call: impl Fn(&str) -> Option<i32>,
    close: impl Fn(&str) -> Option<i32>,
) -> (Vec<String>, Result<(), Vec<Failed>>) {
    let calls = Mutex::new(Vec::new());
    let log = |c: String| calls.lock().unwrap().push(c);
    let open_now = Cell::new(0);
    let names: Vec<String> = (0..segments).map(|n| segment_name("base", n)).collect();
    let result = each_segment(
        "base",
        first,
        |name| {
            log(format!("open {name}"));
            if let Some(errno) = open(name) {
                return Err(errno);
            }
            if !names.iter().any(|n| n == name) {
                return Err(libc::ENOENT);
            }
            open_now.set(open_now.get() + 1);
            assert_eq!(open_now.get(), 1, "one file open at a time");
            Ok(name.to_owned())
        },
        |name| {
            log(format!("call {name}"));
            call(name).map_or(Ok(()), Err)
        },
        |name| {
            log(format!("close {name}"));
            open_now.set(open_now.get() - 1);
            close(&name).map_or(Ok(()), Err)
        },
    );
    (calls.into_inner().unwrap(), result)
}

#[test]
fn each_segment_is_opened_called_and_closed_in_turn_until_one_is_missing() {
    let (calls, result) = each_of(1, 3, |_| None, |_| None, |_| None);
    assert_eq!(
        calls,
        [
            "open base.1",
            "call base.1",
            "close base.1",
            "open base.2",
            "call base.2",
            "close base.2",
            "open base.3"
        ]
    );
    assert_eq!(result, Ok(()));
}

#[test]
fn a_first_segment_that_is_missing_calls_nothing() {
    let (calls, result) = each_of(0, 0, |_| None, |_| None, |_| None);
    assert_eq!(calls, ["open base"]);
    assert_eq!(result, Ok(()));
}

#[test]
fn failed_calls_and_closes_are_reported_and_the_rest_go_on() {
    let (calls, result) = each_of(
        0,
        3,
        |_| None,
        |name| (name == "base").then_some(libc::EIO),
        |name| (name == "base.1").then_some(libc::EBADF),
    );
    assert_eq!(calls.len(), 10);
    assert_eq!(
        result,
        Err(vec![Failed::Call(libc::EIO), Failed::Close(libc::EBADF)])
    );
}

#[test]
fn another_failure_to_open_ends_the_segments_and_is_reported_with_the_path() {
    let (calls, result) = each_of(
        0,
        5,
        |name| (name == "base.2").then_some(libc::EMFILE),
        |_| None,
        |_| None,
    );
    assert_eq!(calls.last().map(String::as_str), Some("open base.2"));
    assert_eq!(calls.len(), 7);
    assert_eq!(
        result,
        Err(vec![Failed::Open("base.2".into(), libc::EMFILE)])
    );
}

#[test]
fn every_file_is_synced_before_the_loadstatus_goes() {
    let calls = Mutex::new(Vec::new());
    let call = |c: String| calls.lock().unwrap().push(c);
    let files = [0, 1, 2];
    warn_then_unlink(
        files.iter().filter_map(|n| {
            call(format!("sync {n}"));
            (*n == 1).then_some(5)
        }),
        |errno| call(format!("warn {errno}")),
        || call("unlink".into()),
    );
    assert_eq!(
        calls.into_inner().unwrap(),
        ["sync 0", "sync 1", "warn 5", "sync 2", "unlink"]
    );
}

#[test]
fn the_cores_busy_leave_out_the_seconds_only_waited() {
    assert_eq!(cores_busy(8.0, Duration::from_secs(4), 0.0), 2.0);
    assert_eq!(cores_busy(8.0, Duration::from_secs(4), 2.0), 4.0);
    assert!(cores_busy(1.0, Duration::ZERO, 0.0).is_finite());
}

#[test]
fn the_files_are_unlinked_once_synced_while_work_goes_on() {
    // the merge after its last build, as the reindex of an index that is not
    // a B-tree: the syncs end while work runs on, and work waits to see the
    // loadstatus files go before it returns
    let started = Barrier::new(2);
    let (unlink, unlinked) = mpsc::channel();
    let (gone, _) = sync_while(
        &[1, 2],
        |&f| {
            if f == 1 {
                started.wait();
            }
            Ok::<(), i32>(())
        },
        move || unlink.send(()).unwrap(),
        no_mask,
        || {
            started.wait();
            unlinked.recv_timeout(Duration::from_secs(5)).is_ok()
        },
    )
    .unwrap();
    assert!(gone, "the loadstatus files stayed until work returned");
}

#[test]
fn then_runs_once_every_file_is_synced() {
    let seen = Mutex::new(Vec::new());
    let (_, synced) = sync_while(
        &[1, 2, 3],
        |&f| {
            seen.lock().unwrap().push(f);
            Err::<(), i32>(5)
        },
        || seen.lock().unwrap().push(0),
        no_mask,
        || {},
    )
    .unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![1, 2, 3, 0]);
    assert_eq!(synced.failed, [5, 5, 5]);
}

#[test]
fn with_no_files_then_runs_before_work() {
    let unlinked = AtomicBool::new(false);
    sync_while(
        &[] as &[i32],
        |_| Ok::<(), i32>(()),
        || unlinked.store(true, Ordering::SeqCst),
        no_mask,
        || assert!(unlinked.load(Ordering::SeqCst)),
    )
    .unwrap();
}

#[test]
fn the_segments_to_sync_begin_at_the_file_of_the_first_block() {
    let started = [("a", 0), ("b", 131071), ("c", 131072)];
    assert_eq!(
        segments_to_sync(started, 131072, true),
        [("a", 0), ("b", 0), ("c", 1)]
    );
}

#[test]
fn with_fsync_off_no_segment_is_synced() {
    assert!(segments_to_sync([("a", 5)], 131072, false).is_empty());
}

#[test]
fn each_failure_is_warned_with_its_errno_and_words() {
    let open = Failed::Open("base/5/1.2".into(), libc::EMFILE);
    let warned = |message: &str| message.to_owned();
    assert_eq!(
        failed_warning(&open, "sync"),
        (
            libc::EMFILE,
            warned("could not open data file \"base/5/1.2\"")
        )
    );
    assert_eq!(
        failed_warning(&Failed::Call(libc::EIO), "flush"),
        (libc::EIO, warned("could not flush data file"))
    );
    assert_eq!(
        failed_warning(&Failed::Close(libc::EBADF), "sync"),
        (libc::EBADF, warned("could not close data file"))
    );
}

#[test]
fn only_a_ranged_build_off_the_wal_with_fsync_on_flushes_at_commit() {
    let mut flushing = Vec::new();
    for ranged in [false, true] {
        for needs_wal in [false, true] {
            for fsync_enabled in [false, true] {
                if flushes_at_commit(ranged, needs_wal, fsync_enabled) {
                    flushing.push((ranged, needs_wal, fsync_enabled));
                }
            }
        }
    }
    assert_eq!(flushing, vec![(true, false, true)]);
}

type Done = Option<io::Result<(Result<(), &'static str>, Synced<i32>)>>;

fn synced(failed: &[i32]) -> Synced<i32> {
    Synced {
        failed: failed.to_vec(),
        sync: Duration::ZERO,
        wait: Duration::ZERO,
    }
}

fn unstarted() -> io::Error {
    io::Error::from_raw_os_error(libc::EAGAIN)
}

type Failures = Option<Option<Vec<i32>>>;

/// end_syncs over `done`, each closure noting what it got: the notes, and
/// the failures of what came back (none when a closure raised).
fn end(done: Done) -> (Vec<String>, Failures) {
    let notes = RefCell::new(Vec::new());
    let note = |s: String| notes.borrow_mut().push(s);
    let ended = catch_unwind(AssertUnwindSafe(|| {
        end_syncs(
            done,
            |e| {
                note(format!("handed unstarted {}", e.raw_os_error().unwrap()));
                resume_unwind(Box::new(()))
            },
            |failed| note(format!("warn handed {failed:?}")),
            |caught| {
                note(format!("rethrow {caught}"));
                resume_unwind(Box::new(()))
            },
        )
    }));
    let ended = ended.ok().map(|handed| handed.map(|h| h.failed));
    (notes.into_inner(), ended)
}

#[test]
fn a_merge_that_ends_warns_of_the_handed_files() {
    let (notes, ended) = end(Some(Ok((Ok(()), synced(&[5])))));
    assert_eq!(notes, vec!["warn handed [5]"]);
    assert_eq!(ended, Some(Some(vec![5])));
}

#[test]
fn a_merge_that_failed_is_raised_again_once_the_handed_files_are_warned() {
    let (notes, ended) = end(Some(Ok((Err("merge"), synced(&[])))));
    assert_eq!(notes, vec!["warn handed []", "rethrow merge"]);
    assert_eq!(ended, None);
}

#[test]
fn with_no_handed_thread_nothing_is_ended() {
    let (notes, ended) = end(None);
    assert!(notes.is_empty());
    assert_eq!(ended, Some(None));
}

#[test]
fn a_handed_thread_that_cannot_be_made_is_raised() {
    let (notes, ended) = end(Some(Err(unstarted())));
    assert_eq!(notes, vec![format!("handed unstarted {}", libc::EAGAIN)]);
    assert_eq!(ended, None);
}
