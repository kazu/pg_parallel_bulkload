//! Dynamic background workers, lock groups and the shm_toc that hands a
//! worker its leader's state.

use std::ffi::{c_void, CStr};
use std::ptr::NonNull;

use pgrx::pg_sys;

use super::dsm::Segment;
use super::xact::{Oid, ProcAddr};

pub const MAXLEN: usize = pg_sys::BGW_MAXLEN as usize;
pub const EXTRALEN: usize = pg_sys::BGW_EXTRALEN as usize;

/// A registered worker's handle.  Allocated by PostgreSQL in the memory
/// context current at registration.
#[derive(Clone, Copy)]
pub struct Handle(NonNull<pg_sys::BackgroundWorkerHandle>);

/// What a worker needs besides the TOC: its number, in `bgw_extra`.
fn write_cstr(dst: &mut [i8], s: &str) {
    assert!(
        s.len() < dst.len(),
        "{s:?} does not fit {} bytes",
        dst.len()
    );
    for (d, b) in dst.iter_mut().zip(s.bytes().chain(std::iter::once(0))) {
        *d = b as i8;
    }
}

/// `RegisterDynamicBackgroundWorker` for a database-connected worker that
/// starts at a consistent state and is never restarted.  `None`: no slot
/// (max_worker_processes).
pub fn register(
    library: &str,
    function: &str,
    name: &str,
    type_: &str,
    main_arg: u32,
    extra: &[u8],
    notify_pid: i32,
) -> Option<Handle> {
    // SAFETY: a zeroed BackgroundWorker is the C code's `memset(&worker, 0)`;
    // every string is written NUL-terminated within its array.
    let mut worker: pg_sys::BackgroundWorker = unsafe { std::mem::zeroed() };
    worker.bgw_flags =
        (pg_sys::BGWORKER_SHMEM_ACCESS | pg_sys::BGWORKER_BACKEND_DATABASE_CONNECTION) as i32;
    worker.bgw_start_time = pg_sys::BgWorkerStartTime::BgWorkerStart_ConsistentState;
    worker.bgw_restart_time = pg_sys::BGW_NEVER_RESTART;
    write_cstr(&mut worker.bgw_library_name, library);
    write_cstr(&mut worker.bgw_function_name, function);
    write_cstr(&mut worker.bgw_type, type_);
    write_cstr(&mut worker.bgw_name, name);
    assert!(extra.len() <= EXTRALEN);
    for (d, b) in worker.bgw_extra.iter_mut().zip(extra) {
        *d = *b as i8;
    }
    worker.bgw_main_arg = pg_sys::Datum::from(main_arg);
    worker.bgw_notify_pid = notify_pid;
    let mut handle: *mut pg_sys::BackgroundWorkerHandle = std::ptr::null_mut();
    // SAFETY: `worker` is filled as above; `handle` is an out-pointer to a local.
    let ok = unsafe { pg_sys::RegisterDynamicBackgroundWorker(&mut worker, &mut handle) };
    if ok {
        Some(Handle(
            NonNull::new(handle).expect("registered worker without a handle"),
        ))
    } else {
        None
    }
}

/// `GetBackgroundWorkerPid`: whether the worker's process has stopped.
pub fn is_stopped(handle: Handle) -> bool {
    let mut pid = 0;
    // SAFETY: a handle `register` returned, still allocated.
    let status = unsafe { pg_sys::GetBackgroundWorkerPid(handle.0.as_ptr(), &mut pid) };
    status == pg_sys::BgwHandleStatus::BGWH_STOPPED
}

/// `TerminateBackgroundWorker`.
pub fn terminate(handle: Handle) {
    // SAFETY: a handle `register` returned.
    unsafe { pg_sys::TerminateBackgroundWorker(handle.0.as_ptr()) }
}

/// `WaitForBackgroundWorkerShutdown`.
pub fn wait_for_shutdown(handle: Handle) {
    // SAFETY: a handle `register` returned.
    unsafe { pg_sys::WaitForBackgroundWorkerShutdown(handle.0.as_ptr()) };
}

/// Leader: `BecomeLockGroupLeader()`, so the workers can open the relations it holds.
pub fn become_lock_group_leader() {
    // SAFETY: plain call.
    unsafe { pg_sys::BecomeLockGroupLeader() }
}

/// Worker: `BecomeLockGroupMember(leader, pid)`.
pub fn become_lock_group_member(leader: ProcAddr, leader_pid: i32) -> bool {
    // SAFETY: the leader's PGPROC is in shared memory for the cluster's life.
    unsafe { pg_sys::BecomeLockGroupMember(leader.raw() as *mut pg_sys::PGPROC, leader_pid) }
}

pub fn set_temp_relation_owner(leader: ProcAddr) {
    // SAFETY: the leader's PGPROC is an element of the shared allProcs array.
    unsafe {
        let leader = leader.raw() as *const pg_sys::PGPROC;
        let all = (*pg_sys::ProcGlobal).allProcs;
        pg_sys::ParallelLeaderProcNumber = leader.offset_from(all) as pg_sys::ProcNumber;
    }
}

/// Worker start: `pqsignal(SIGTERM, die)` and `BackgroundWorkerUnblockSignals()`.
pub fn die_on_sigterm_and_unblock_signals() {
    // SAFETY: pqsignal() of libpgport (not in pg_sys): a sigaction with an
    // empty mask and SA_RESTART, handler `die`; then the unblock, at the
    // start of a worker's main.
    unsafe {
        let mut act: libc::sigaction = std::mem::zeroed();
        act.sa_sigaction = pg_sys::die as *const () as libc::sighandler_t;
        libc::sigemptyset(&mut act.sa_mask);
        act.sa_flags = libc::SA_RESTART;
        libc::sigaction(libc::SIGTERM, &act, std::ptr::null_mut());
        pg_sys::BackgroundWorkerUnblockSignals();
    }
}

/// Worker: this process's `bgw_extra`.
pub fn my_extra() -> [u8; EXTRALEN] {
    let mut out = [0u8; EXTRALEN];
    // SAFETY: MyBgworkerEntry is set in every background worker.
    let entry = unsafe { &*pg_sys::MyBgworkerEntry };
    for (o, b) in out.iter_mut().zip(entry.bgw_extra.iter()) {
        *o = *b as u8;
    }
    out
}

/// Worker: `BackgroundWorkerInitializeConnectionByOid` bypassing
/// `datallowconn` and the role's login check, as the leader is connected already.
pub fn initialize_connection_by_oid(database: Oid, user: Oid) {
    // SAFETY: plain call, once per worker.
    unsafe {
        pg_sys::BackgroundWorkerInitializeConnectionByOid(
            database,
            user,
            pg_sys::BGWORKER_BYPASS_ALLOWCONN | pg_sys::BGWORKER_BYPASS_ROLELOGINCHECK,
        )
    }
}

/// The context handed to a pool's entry point, by pointer across
/// `load_external_function`.
#[repr(C)]
pub struct WorkerContext {
    pub worker_number: i32,
    pub nworkers: i32,
    /// the leader's transaction ID and command ID, for stamping
    pub xid: pg_sys::TransactionId,
    pub cid: pg_sys::CommandId,
    extra: *mut u8,
    extra_len: usize,
    /// the pool's segment, for shared tuplesorts
    seg: *mut pg_sys::dsm_segment,
}

impl WorkerContext {
    pub fn new(
        worker_number: i32,
        nworkers: i32,
        xid: pg_sys::TransactionId,
        cid: pg_sys::CommandId,
        extra: &mut [u8],
        seg: &Segment,
    ) -> WorkerContext {
        WorkerContext {
            worker_number,
            nworkers,
            xid,
            cid,
            extra: extra.as_mut_ptr(),
            extra_len: extra.len(),
            seg: seg.raw(),
        }
    }

    /// The caller-owned shared area (empty when the pool has none), as the
    /// leader laid it out; the worker writes its own parts of it.
    pub fn extra(&self) -> crate::shm::Region {
        crate::shm::Region::from_raw(self.extra, self.extra_len)
    }

    /// The pool's segment (a handle; the exit hook detaches it).
    pub fn segment(&self) -> Segment {
        Segment::from_raw(self.seg)
    }
}

/// An entry point: `void entry(WorkerContext *)` found by name in a library.
pub type Entry = unsafe extern "C-unwind" fn(*mut WorkerContext);

/// `load_external_function(library, function, true, NULL)` as an entry point.
pub fn load_entry(library: &CStr, function: &CStr) -> Entry {
    // SAFETY: NUL-terminated names; signalNotFound raises instead of
    // returning NULL; the function behind the name has the Entry signature
    // (it is one of this crate's exported entry points).
    unsafe {
        let p = pg_sys::load_external_function(
            library.as_ptr(),
            function.as_ptr(),
            true,
            std::ptr::null_mut(),
        );
        std::mem::transmute::<*mut c_void, Entry>(p)
    }
}

/// Run an entry point on `ctx`.
pub fn run_entry(entry: Entry, ctx: &mut WorkerContext) {
    // SAFETY: `entry` came from `load_entry`; `ctx` lives for the call.
    unsafe { entry(ctx) }
}

/// `shm_toc_estimator`: the chunks and keys a TOC will hold.
#[derive(Default)]
pub struct TocEstimator {
    space_for_chunks: usize,
    number_of_keys: usize,
}

impl TocEstimator {
    /// `shm_toc_estimate_chunk`.
    pub fn chunk(&mut self, size: usize) {
        // SAFETY: add_size raises on overflow instead of wrapping.
        self.space_for_chunks =
            unsafe { pg_sys::add_size(self.space_for_chunks, buffer_align(size)) };
    }

    /// `shm_toc_estimate_keys`.
    pub fn keys(&mut self, n: usize) {
        self.number_of_keys += n;
    }

    /// `shm_toc_estimate`: the segment size.
    pub fn size(&self) -> usize {
        let mut e = pg_sys::shm_toc_estimator {
            space_for_chunks: self.space_for_chunks,
            number_of_keys: self.number_of_keys,
        };
        // SAFETY: a filled estimator.
        unsafe { pg_sys::shm_toc_estimate(&mut e) }
    }
}

/// `BUFFERALIGN`.
fn buffer_align(len: usize) -> usize {
    const ALIGNOF_BUFFER: usize = 32;
    (len + ALIGNOF_BUFFER - 1) & !(ALIGNOF_BUFFER - 1)
}

/// `mul_size`: raises on overflow.
pub fn mul_size(a: usize, b: usize) -> usize {
    // SAFETY: plain call.
    unsafe { pg_sys::mul_size(a, b) }
}

/// A shm_toc at the start of a segment.
pub struct Toc {
    toc: NonNull<pg_sys::shm_toc>,
    base: *mut u8,
    len: usize,
}

impl Toc {
    /// `shm_toc_create` over the whole segment.
    pub fn create(magic: u64, seg: &mut Segment) -> Toc {
        let data = seg.data_mut();
        let (base, len) = (data.as_mut_ptr(), data.len());
        // SAFETY: the segment's mapping, which shm_toc_create takes over.
        let toc = unsafe { pg_sys::shm_toc_create(magic, base.cast::<c_void>(), len) };
        Toc {
            toc: NonNull::new(toc).expect("shm_toc_create returned NULL"),
            base,
            len,
        }
    }

    /// `shm_toc_attach`; `None` when the magic does not match.
    pub fn attach(magic: u64, seg: &Segment) -> Option<Toc> {
        let data = seg.data();
        let (base, len) = (data.as_ptr() as *mut u8, data.len());
        // SAFETY: a mapped segment another process made a TOC in.
        let toc = unsafe { pg_sys::shm_toc_attach(magic, base.cast::<c_void>()) };
        NonNull::new(toc).map(|toc| Toc { toc, base, len })
    }

    /// `shm_toc_allocate` + `shm_toc_insert`: a zeroed chunk of `size` bytes under `key`.
    pub fn allocate(&mut self, key: u64, size: usize) -> &mut [u8] {
        // SAFETY: shm_toc_allocate raises when the space is gone; the chunk
        // is inside the segment, so the slice is in bounds.
        unsafe {
            let p = pg_sys::shm_toc_allocate(self.toc.as_ptr(), size) as *mut u8;
            std::ptr::write_bytes(p, 0, size);
            pg_sys::shm_toc_insert(self.toc.as_ptr(), key, p.cast::<c_void>());
            std::slice::from_raw_parts_mut(p, size)
        }
    }

    fn chunk(&self, key: u64) -> Option<(*mut u8, usize)> {
        // SAFETY: a chunk pointer inside the segment, or NULL.
        unsafe {
            let p = pg_sys::shm_toc_lookup(self.toc.as_ptr(), key, true) as *mut u8;
            if p.is_null() {
                return None;
            }
            let offset = p.offset_from(self.base) as usize;
            Some((p, self.len - offset))
        }
    }

    /// `shm_toc_lookup(key, noError)`: the chunk's bytes up to the end of the
    /// segment (the TOC does not record chunk sizes; the caller knows them).
    pub fn lookup(&self, key: u64) -> Option<&[u8]> {
        // SAFETY: a chunk inside the mapped segment.
        self.chunk(key)
            .map(|(p, len)| unsafe { std::slice::from_raw_parts(p, len) })
    }

    /// `lookup`, to write.
    pub fn lookup_mut(&mut self, key: u64) -> Option<&mut [u8]> {
        // SAFETY: as `lookup`, through the unique reference.
        self.chunk(key)
            .map(|(p, len)| unsafe { std::slice::from_raw_parts_mut(p, len) })
    }
}
