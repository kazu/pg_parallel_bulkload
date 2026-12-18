//! The records of a merge's run files read on a thread of their own while
//! the merge returns the entries it read before: each ask's as
//! `RunReader::read_records` reads them, into a buffer of the asker's.

use std::ops::Range;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;

use crate::runfile::RunReader;

/// What an ask read: its `key`, the frames of the file left after the
/// records, their bytes at the head of `buf`, or the error reading them.
pub struct Ahead {
    pub key: usize,
    pub frames: Range<usize>,
    pub buf: Vec<u8>,
    pub read: anyhow::Result<usize>,
}

/// An ask's `key`, `file`, `frames` and `buf`.
struct Ask(usize, usize, Range<usize>, Vec<u8>);

/// A thread reading what it is asked of the files it was given, in the
/// order asked, until it gives them back.
pub struct ReadAhead {
    to: Option<Sender<Ask>>,
    from: Receiver<Ahead>,
    thread: Option<JoinHandle<Vec<RunReader>>>,
}

impl ReadAhead {
    /// The thread started with the `files` it reads; the error when it
    /// cannot be made.
    pub fn start(mut files: Vec<RunReader>) -> std::io::Result<ReadAhead> {
        let (to, asks) = mpsc::channel::<Ask>();
        let (back, from) = mpsc::channel();
        let named = std::thread::Builder::new().name("ppbl read ahead".into());
        let thread = named.spawn(move || {
            for Ask(key, file, mut frames, mut buf) in asks {
                let reader = &mut files[file];
                // its first record whatever its size, as read_records takes it
                buf.resize(buf.len().max(reader.record_bytes(frames.start)), 0);
                let read = reader.read_records(&mut frames, &mut buf);
                // the receiver is dropped only after the thread is joined
                let _ = back.send(Ahead {
                    key,
                    frames,
                    buf,
                    read,
                });
            }
            files
        })?;
        Ok(ReadAhead {
            to: Some(to),
            from,
            thread: Some(thread),
        })
    }

    /// The records of `frames` (not empty) of the `file`th file that fit
    /// `buf` (its length; its first one whatever its size), read for `key`.
    pub fn ask(&self, key: usize, file: usize, frames: Range<usize>, buf: Vec<u8>) {
        let ask = Ask(key, file, frames, buf);
        // a thread gone is told by `next`
        let _ = self.to.as_ref().expect("reading").send(ask);
    }

    /// What the earliest ask not taken yet read, once it has; `None` when
    /// the thread is gone (it panicked).
    pub fn next(&self) -> Option<Ahead> {
        self.from.recv().ok()
    }

    /// The files given back once what was asked is read; `None` when the
    /// thread panicked.
    pub fn finish(mut self) -> Option<Vec<RunReader>> {
        self.to = None;
        self.thread.take()?.join().ok()
    }
}

impl Drop for ReadAhead {
    /// Unfinished (an ERROR unwinding), the thread told to stop once it
    /// has read what it was asked, and joined.
    fn drop(&mut self) {
        self.to = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
