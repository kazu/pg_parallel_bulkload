//! The start of a pool of worker processes: as many registered as there is
//! room for, and the gate each waits at until the leader has set what
//! depends on how many run.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Workers 0.. registered with `register` until it has no room (false) or
/// all `n` are: how many.  Nothing is asked of `register` past its first
/// refusal.
pub fn register_prefix(n: usize, mut register: impl FnMut(usize) -> bool) -> usize {
    (0..n).take_while(|&i| register(i)).count()
}

/// The workers that load of `registered` processes when `requested` were
/// asked to load: the first of them, all asked for when there was room.
pub fn loading(requested: usize, registered: usize) -> usize {
    requested.min(registered)
}

/// A worker's gate, in shared memory: all zero is closed with no latch.
#[repr(C)]
#[derive(Default)]
pub struct StartGate {
    latch: AtomicU64,
    go: AtomicU32,
}

impl StartGate {
    /// The leader: open the gate and `set` the worker's latch when it has
    /// published one; otherwise the worker finds the gate open.
    pub fn open(&self, set: impl FnOnce(u64)) {
        self.go.store(1, Ordering::SeqCst);
        let latch = self.latch.load(Ordering::SeqCst);
        if latch != 0 {
            set(latch);
        }
    }

    /// The worker: publish its `latch` (not 0), then `wait` on it until the
    /// gate is open.
    pub fn pass(&self, latch: u64, mut wait: impl FnMut()) {
        self.latch.store(latch, Ordering::SeqCst);
        while self.go.load(Ordering::SeqCst) == 0 {
            wait();
        }
    }
}

/// The start of a later phase, in shared memory: the leader lets the
/// processes go with a handle for them, which is not 0; 0 is not yet.
#[repr(C)]
#[derive(Default)]
pub struct Handover(AtomicU32);

impl Handover {
    /// The leader: let the processes go with `handle` (not 0).
    pub fn open(&self, handle: u32) {
        self.0.store(handle, Ordering::Release);
    }

    /// Get the handle once the leader has opened the gate.
    pub fn get(&self) -> Option<u32> {
        let handle = self.0.load(Ordering::Acquire);
        (handle != 0).then_some(handle)
    }

    /// A process: `wait` until the leader lets it go; the handle it gave.
    pub fn pass(&self, mut wait: impl FnMut()) -> u32 {
        while self.0.load(Ordering::Acquire) == 0 {
            wait();
        }
        self.0.load(Ordering::Acquire)
    }
}
