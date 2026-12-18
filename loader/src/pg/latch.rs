//! Latches: waking another process and waiting for one's own.

use pgrx::pg_sys;

/// Another process's latch, by the address shared memory gives it (the
/// same in every PostgreSQL process).  Kept in shared memory as a number.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
#[repr(transparent)]
pub struct LatchAddr(usize);

impl LatchAddr {
    /// `&proc->procLatch` of a PGPROC.
    pub fn of_proc(proc: super::xact::ProcAddr) -> LatchAddr {
        // SAFETY: the PGPROC is in shared memory for the cluster's life; only
        // the field's address is taken.
        let latch = unsafe { &raw mut (*(proc.raw() as *mut pg_sys::PGPROC)).procLatch };
        LatchAddr(latch as usize)
    }
}

impl LatchAddr {
    /// For shared memory: the address as a number, 0 when unset.
    pub fn to_usize(self) -> usize {
        self.0
    }

    pub fn from_usize(v: usize) -> LatchAddr {
        LatchAddr(v)
    }
}

/// `MyLatch`, for another process to set.
pub fn mine() -> LatchAddr {
    // SAFETY: a global the backend always has set.
    LatchAddr(unsafe { pg_sys::MyLatch } as usize)
}

/// `SetLatch(latch)`.
pub fn set(latch: LatchAddr) {
    // SAFETY: the address of a PGPROC's latch in shared memory, valid for
    // the life of the cluster; SetLatch tolerates a process that is gone.
    unsafe { super::raw::SetLatch(latch.0 as *mut pg_sys::Latch) }
}

/// Wait on `MyLatch` (or `timeout_ms`), reset it, and check for interrupts:
/// the three steps every wait loop of the loader performs.
pub fn wait_mine(timeout_ms: Option<i64>) {
    let mut events = pg_sys::WL_LATCH_SET | pg_sys::WL_EXIT_ON_PM_DEATH;
    if timeout_ms.is_some() {
        events |= pg_sys::WL_TIMEOUT;
    }
    // SAFETY: MyLatch is this process's own latch.
    unsafe {
        pg_sys::WaitLatch(
            pg_sys::MyLatch,
            events as i32,
            timeout_ms.unwrap_or(0),
            pg_sys::PG_WAIT_EXTENSION,
        );
        pg_sys::ResetLatch(pg_sys::MyLatch);
    }
    pgrx::check_for_interrupts!();
}
