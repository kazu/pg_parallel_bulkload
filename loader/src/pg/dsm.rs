//! Dynamic shared memory segments.

use std::ptr::NonNull;

use pgrx::pg_sys;

pub use pg_sys::dsm_handle as Handle;

/// A segment this process has mapped.  Detached explicitly (`detach`) or by
/// the transaction's resource owner on abort; never by drop.
pub struct Segment(NonNull<pg_sys::dsm_segment>);

impl Segment {
    /// `dsm_create(size, 0)`.
    pub fn create(size: usize) -> Segment {
        // SAFETY: plain call; dsm_create raises instead of returning NULL.
        let p = unsafe { pg_sys::dsm_create(size, 0) };
        Segment(NonNull::new(p).expect("dsm_create returned NULL"))
    }

    /// `dsm_attach(handle)`; `None` when the segment is gone.
    pub fn attach(handle: Handle) -> Option<Segment> {
        // SAFETY: plain call.
        NonNull::new(unsafe { pg_sys::dsm_attach(handle) }).map(Segment)
    }

    pub fn handle(&self) -> Handle {
        // SAFETY: a mapped segment.
        unsafe { pg_sys::dsm_segment_handle(self.0.as_ptr()) }
    }

    /// Describe the mapping without borrowing bytes another thread may write.
    pub fn region(&self) -> crate::shm::Region {
        // SAFETY: live DSM mapping; individual ranges are borrowed only under
        // the input protocol's publication/ownership rules.
        unsafe {
            crate::shm::Region::from_raw(
                pg_sys::dsm_segment_address(self.0.as_ptr()).cast(),
                pg_sys::dsm_segment_map_length(self.0.as_ptr()),
            )
        }
    }

    /// The mapped bytes.  Other processes write to them too: what they write
    /// is read only after an atomic in the segment says it is there.
    pub fn data(&self) -> &[u8] {
        // SAFETY: a mapped segment; the address and length are its mapping's.
        unsafe {
            std::slice::from_raw_parts(
                pg_sys::dsm_segment_address(self.0.as_ptr()) as *const u8,
                pg_sys::dsm_segment_map_length(self.0.as_ptr()),
            )
        }
    }

    /// The mapped bytes, to write.
    pub fn data_mut(&mut self) -> &mut [u8] {
        // SAFETY: as `data`, through the unique reference.
        unsafe {
            std::slice::from_raw_parts_mut(
                pg_sys::dsm_segment_address(self.0.as_ptr()) as *mut u8,
                pg_sys::dsm_segment_map_length(self.0.as_ptr()),
            )
        }
    }

    pub fn raw(&self) -> *mut pg_sys::dsm_segment {
        self.0.as_ptr()
    }

    /// A second handle to a mapped segment (for a worker's context); only the
    /// owner detaches.
    pub fn from_raw(p: *mut pg_sys::dsm_segment) -> Segment {
        Segment(NonNull::new(p).expect("a NULL dsm_segment"))
    }

    /// `dsm_detach`: unmap, running the detach callbacks.
    pub fn detach(self) {
        // SAFETY: a mapped segment the caller gives up.
        unsafe { pg_sys::dsm_detach(self.0.as_ptr()) }
    }

    /// Run `f` on `state` when the segment is detached (by `detach` or by
    /// the transaction abort).  The state is heap-allocated for the callback
    /// and freed after it; the returned reference is valid until then, so the
    /// caller must not use it after the segment may have been detached.
    pub fn on_detach<T>(&self, state: T, f: fn(&mut T)) -> &'static mut T {
        let hook = Box::leak(Box::new(Hook { state, f }));
        // SAFETY: the trampoline turns the Datum back into the Box it came
        // from, exactly once, when PostgreSQL runs the callback.
        unsafe {
            pg_sys::on_dsm_detach(
                self.0.as_ptr(),
                Some(detach_trampoline::<T>),
                pg_sys::Datum::from(hook as *mut Hook<T> as usize),
            )
        };
        &mut hook.state
    }
}

struct Hook<T> {
    state: T,
    f: fn(&mut T),
}

unsafe extern "C-unwind" fn detach_trampoline<T>(
    _seg: *mut pg_sys::dsm_segment,
    arg: pg_sys::Datum,
) {
    // SAFETY: `arg` is the Box `on_detach` leaked, and callbacks run once.
    let mut hook = unsafe { Box::from_raw(arg.value() as *mut Hook<T>) };
    (hook.f)(&mut hook.state);
}

static mut WORKER_SEGMENT: *mut pg_sys::dsm_segment = std::ptr::null_mut();

/// Worker: detach `seg` on process exit while pgstat is still alive (a
/// shared sort's file set is deleted by the last detacher, which reports to
/// pgstat, and proc_exit shuts pgstat down before it detaches the
/// segments).  Runs on every exit, including a FATAL, which no guard sees.
/// The exit hook then owns the detach: the caller keeps using the segment
/// but must never detach it itself.
pub fn detach_at_exit(seg: &Segment) {
    // SAFETY: one segment per worker process; the hook runs in this process.
    unsafe {
        WORKER_SEGMENT = seg.0.as_ptr();
        pg_sys::before_shmem_exit(Some(detach_worker_segment), pg_sys::Datum::from(0usize));
    }
}

unsafe extern "C-unwind" fn detach_worker_segment(_code: i32, _arg: pg_sys::Datum) {
    // SAFETY: set by `detach_at_exit` in this process; cleared so a second
    // run (not expected) does nothing.
    unsafe {
        if !WORKER_SEGMENT.is_null() {
            pg_sys::dsm_detach(WORKER_SEGMENT);
            WORKER_SEGMENT = std::ptr::null_mut();
        }
    }
}
