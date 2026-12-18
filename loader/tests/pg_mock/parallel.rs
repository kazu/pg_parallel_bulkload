//! What a load with workers runs of PostgreSQL besides its transaction
//! (xact.rs): bgworker.c, a worker being a process forked from the test as
//! the postmaster forks one; dsm.c, segments any of the processes maps by
//! their handle (POSIX shared memory); shm_toc.c; proc.c's lock groups; and
//! the leader's state a worker restores (snapshots, GUCs, libraries, users,
//! timestamps), which the loads here do not need beyond its bytes.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use pgrx::pg_sys::{self, Datum, Oid, Size};

/// The PGPROCs of ProcGlobal->allProcs: the leader's first, then a worker's
/// for each registration.
const NPROCS: usize = 33;

/// A user that is a superuser (BOOTSTRAP_SUPERUSERID).
const USER: u32 = 10;

/// The workers registered by this process so far.
static REGISTERED: Mutex<usize> = Mutex::new(0);

/// Give the backend its PGPROC, in a ProcGlobal of NPROCS.
pub fn start_procs() {
    // SAFETY: the variables' storage (mod.rs), written before any load runs.
    unsafe {
        let all = libc::mmap(
            std::ptr::null_mut(),
            NPROCS * size_of::<pg_sys::PGPROC>(),
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED | libc::MAP_ANONYMOUS,
            -1,
            0,
        );
        assert_ne!(all, libc::MAP_FAILED, "shared PGPROCs");
        let global = libc::calloc(1, size_of::<pg_sys::PROC_HDR>()).cast::<pg_sys::PROC_HDR>();
        (*global).allProcs = all.cast();
        pg_sys::ProcGlobal = global;
        pg_sys::MyProc = all.cast();
        pg_sys::ParallelLeaderProcNumber = pg_sys::INVALID_PROC_NUMBER;
    }
    *REGISTERED.lock().unwrap() = 0;
}

/// How many workers this process has registered.
pub fn registered() -> usize {
    *REGISTERED.lock().unwrap()
}

/// The workers a load registers before there is no room, as
/// max_worker_processes leaves them; None: no end.
static ROOM: Mutex<Option<usize>> = Mutex::new(None);

/// Let the loads from now on register `room` workers at most (None: all).
pub fn set_room(room: Option<usize>) {
    *ROOM.lock().unwrap() = room;
}

/// What the leader runs once before it forks its next worker.
type BeforeFork = Box<dyn FnOnce() + Send>;
static BEFORE_FORK: Mutex<Option<BeforeFork>> = Mutex::new(None);

/// Run `f` once in the leader before it forks its next worker: a change
/// its workers see and the leader, further on in its load, did not.
pub fn before_fork(f: impl FnOnce() + Send + 'static) {
    *BEFORE_FORK.lock().unwrap() = Some(Box::new(f));
}

/// A registered worker: its process, and its wait status once reaped.
struct Child {
    pid: libc::pid_t,
    status: Option<c_int>,
}

/// Whether the process has exited, reaping it (`flags`: waitpid's).
fn reap(child: &mut Child, flags: c_int) -> bool {
    if child.status.is_none() {
        let mut status = 0;
        // SAFETY: a child of this process.
        if unsafe { libc::waitpid(child.pid, &mut status, flags) } == child.pid {
            child.status = Some(status);
        }
    }
    child.status.is_some()
}

/// The worker's process: the backend of a worker as the postmaster starts
/// it, then its entry point (`bgw_function_name`, looked up as
/// load_external_function does) with `bgw_main_arg`.  An ERROR out of it
/// ends the process with 1, as BackgroundWorkerMain's handler does.
fn run_worker(worker: pg_sys::BackgroundWorker, slot: usize) -> ! {
    // SAFETY: the variables' storage (mod.rs); the child's own copy.
    unsafe {
        pg_sys::MyProcPid = libc::getpid();
        // the leader's callbacks are not the child's (on_exit_reset)
        super::xlog::SHMEM_EXIT.lock().unwrap().clear();
        pg_sys::MyProc = (*pg_sys::ProcGlobal).allProcs.add(slot);
        pg_sys::MyBgworkerEntry = Box::into_raw(Box::new(worker));
        pg_sys::ParallelLeaderProcNumber = pg_sys::INVALID_PROC_NUMBER;
    }
    super::xact::start_worker_backend();
    // SAFETY: a NUL-terminated name.
    let name = unsafe { CStr::from_ptr(worker.bgw_function_name.as_ptr()) };
    let main = function(name);
    // SAFETY: the bgworker entry point's signature.
    let main: unsafe extern "C-unwind" fn(Datum) = unsafe { std::mem::transmute(main) };
    let code = match super::call::catching(|| {
        // SAFETY: as the postmaster calls it.
        unsafe { main(worker.bgw_main_arg) };
        Datum::from(0)
    }) {
        Ok(_) => 0,
        Err(_) => 1,
    };
    // shmem_exit: the process's callbacks, the last one registered first
    let callbacks = std::mem::take(&mut *super::xlog::SHMEM_EXIT.lock().unwrap());
    for (function, arg) in callbacks.into_iter().rev() {
        // SAFETY: a callback with its argument, as shmem_exit calls it.
        unsafe { function.expect("a callback")(code, Datum::from(arg)) };
    }
    // SAFETY: the end of the worker's process, without the test's atexit.
    unsafe { libc::_exit(code) }
}

/// A function of the loaded libraries (ppbl.so is loaded RTLD_GLOBAL).
fn function(name: &CStr) -> *mut c_void {
    // SAFETY: a symbol lookup.
    let p = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    assert!(!p.is_null(), "pg_mock: no function {name:?}");
    p
}

#[no_mangle]
pub unsafe extern "C-unwind" fn RegisterDynamicBackgroundWorker(
    worker: *mut pg_sys::BackgroundWorker,
    handle: *mut *mut pg_sys::BackgroundWorkerHandle,
) -> bool {
    let worker = unsafe { *worker };
    let slot = {
        let mut n = REGISTERED.lock().unwrap();
        if ROOM.lock().unwrap().is_some_and(|room| *n >= room) {
            return false;
        }
        *n += 1;
        *n
    };
    assert!(slot < NPROCS, "pg_mock: at most {} workers", NPROCS - 1);
    let before = BEFORE_FORK.lock().unwrap().take();
    if let Some(f) = before {
        f();
    }
    // SAFETY: the child runs the worker and exits.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "pg_mock: fork failed");
    if pid == 0 {
        run_worker(worker, slot);
    }
    let child = Box::into_raw(Box::new(Child { pid, status: None }));
    unsafe { *handle = child.cast() };
    true
}

#[no_mangle]
pub unsafe extern "C-unwind" fn GetBackgroundWorkerPid(
    handle: *mut pg_sys::BackgroundWorkerHandle,
    pidp: *mut libc::pid_t,
) -> pg_sys::BgwHandleStatus::Type {
    let child = unsafe { &mut *handle.cast::<Child>() };
    if reap(child, libc::WNOHANG) {
        pg_sys::BgwHandleStatus::BGWH_STOPPED
    } else {
        unsafe { *pidp = child.pid };
        pg_sys::BgwHandleStatus::BGWH_STARTED
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn TerminateBackgroundWorker(
    handle: *mut pg_sys::BackgroundWorkerHandle,
) {
    let child = unsafe { &mut *handle.cast::<Child>() };
    if !reap(child, libc::WNOHANG) {
        // SAFETY: a child of this process.
        unsafe { libc::kill(child.pid, libc::SIGTERM) };
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn WaitForBackgroundWorkerShutdown(
    handle: *mut pg_sys::BackgroundWorkerHandle,
) -> pg_sys::BgwHandleStatus::Type {
    let child = unsafe { &mut *handle.cast::<Child>() };
    reap(child, 0);
    pg_sys::BgwHandleStatus::BGWH_STOPPED
}

/// postgres.c's SIGTERM handler: the worker's process ends.
#[no_mangle]
pub extern "C-unwind" fn die(_signal: c_int) {
    // SAFETY: async-signal-safe.
    unsafe { libc::_exit(1) }
}

#[no_mangle]
pub extern "C-unwind" fn BackgroundWorkerUnblockSignals() {}

#[no_mangle]
pub extern "C-unwind" fn BackgroundWorkerInitializeConnectionByOid(
    dboid: Oid,
    _useroid: Oid,
    _flags: u32,
) {
    // SAFETY: the variables' storage (mod.rs).
    unsafe {
        pg_sys::MyDatabaseId = dboid;
        pg_sys::MyDatabaseTableSpace = pg_sys::DEFAULTTABLESPACE_OID;
    }
}

#[no_mangle]
pub extern "C-unwind" fn BecomeLockGroupLeader() {}

/// proc.c: joins when `leader` is the leader's PGPROC and still its process.
#[no_mangle]
pub unsafe extern "C-unwind" fn BecomeLockGroupMember(
    leader: *mut pg_sys::PGPROC,
    pid: c_int,
) -> bool {
    // SAFETY: ProcGlobal set by start_procs.
    let first = unsafe { (*pg_sys::ProcGlobal).allProcs };
    // SAFETY: getppid.
    leader == first && pid == unsafe { libc::getppid() }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn load_external_function(
    _filename: *const c_char,
    funcname: *const c_char,
    _signal_not_found: bool,
    _filehandle: *mut *mut c_void,
) -> *mut c_void {
    function(unsafe { CStr::from_ptr(funcname) })
}

#[no_mangle]
pub extern "C-unwind" fn add_size(s1: Size, s2: Size) -> Size {
    s1.checked_add(s2)
        .expect("requested shared memory size overflows size_t")
}

#[no_mangle]
pub extern "C-unwind" fn mul_size(s1: Size, s2: Size) -> Size {
    s1.checked_mul(s2)
        .expect("requested shared memory size overflows size_t")
}

// ---- dsm.c ----

/// A mapped segment.  Its handle names the POSIX shared memory object: the
/// creating process's ID in the low 22 bits, its count of segments above.
struct Segment {
    handle: u32,
    address: *mut u8,
    len: usize,
    created: bool,
    on_detach: Vec<(pg_sys::on_dsm_detach_callback, Datum)>,
}

static CREATED: AtomicU32 = AtomicU32::new(0);

fn object_name(handle: u32) -> CString {
    CString::new(format!(
        "/ppbl-mock-{}-{}",
        handle & 0x3f_ffff,
        handle >> 22
    ))
    .unwrap()
}

/// Map the object `fd` names, as a new segment of this process.
fn map(fd: c_int, len: usize, handle: u32, created: bool) -> *mut pg_sys::dsm_segment {
    // SAFETY: a shared mapping of the whole object.
    let address = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            fd,
            0,
        )
    };
    assert_ne!(address, libc::MAP_FAILED, "pg_mock: mmap failed");
    unsafe { libc::close(fd) };
    Box::into_raw(Box::new(Segment {
        handle,
        address: address.cast(),
        len,
        created,
        on_detach: Vec::new(),
    }))
    .cast()
}

#[no_mangle]
pub extern "C-unwind" fn dsm_create(size: Size, _flags: c_int) -> *mut pg_sys::dsm_segment {
    let count = CREATED.fetch_add(1, Ordering::Relaxed) + 1;
    assert!(count < 1 << 10, "pg_mock: too many segments");
    let handle = (count << 22) | (std::process::id() & 0x3f_ffff);
    let name = object_name(handle);
    // SAFETY: a new object of `size` bytes.
    unsafe {
        let fd = libc::shm_open(
            name.as_ptr(),
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL,
            0o600,
        );
        assert!(fd >= 0, "pg_mock: shm_open {name:?} failed");
        assert_eq!(libc::ftruncate(fd, size as libc::off_t), 0);
        map(fd, size, handle, true)
    }
}

/// NULL when no such segment exists (any more), as dsm.c answers.
#[no_mangle]
pub extern "C-unwind" fn dsm_attach(h: pg_sys::dsm_handle) -> *mut pg_sys::dsm_segment {
    let name = object_name(h);
    // SAFETY: an existing object, mapped whole.
    unsafe {
        let fd = libc::shm_open(name.as_ptr(), libc::O_RDWR, 0);
        if fd < 0 {
            return std::ptr::null_mut();
        }
        let mut st: libc::stat = std::mem::zeroed();
        assert_eq!(libc::fstat(fd, &mut st), 0);
        map(fd, st.st_size as usize, h, false)
    }
}

/// The callbacks, last registered first, then the mapping; the creator's
/// detach removes the object, so no process attaches it later.
#[no_mangle]
pub unsafe extern "C-unwind" fn dsm_detach(seg: *mut pg_sys::dsm_segment) {
    let mut s = unsafe { Box::from_raw(seg.cast::<Segment>()) };
    while let Some((f, arg)) = s.on_detach.pop() {
        if let Some(f) = f {
            unsafe { f(seg, arg) };
        }
    }
    unsafe { libc::munmap(s.address.cast(), s.len) };
    if s.created {
        unsafe { libc::shm_unlink(object_name(s.handle).as_ptr()) };
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn on_dsm_detach(
    seg: *mut pg_sys::dsm_segment,
    function: pg_sys::on_dsm_detach_callback,
    arg: Datum,
) {
    unsafe { &mut *seg.cast::<Segment>() }
        .on_detach
        .push((function, arg));
}

#[no_mangle]
pub unsafe extern "C-unwind" fn dsm_segment_handle(
    seg: *mut pg_sys::dsm_segment,
) -> pg_sys::dsm_handle {
    unsafe { &*seg.cast::<Segment>() }.handle
}

#[no_mangle]
pub unsafe extern "C-unwind" fn dsm_segment_address(seg: *mut pg_sys::dsm_segment) -> *mut c_void {
    unsafe { &*seg.cast::<Segment>() }.address.cast()
}

#[no_mangle]
pub unsafe extern "C-unwind" fn dsm_segment_map_length(seg: *mut pg_sys::dsm_segment) -> Size {
    unsafe { &*seg.cast::<Segment>() }.len
}

/// Remove the objects of the segments this process created and never
/// detached (a load that failed): the test's own clean-up.
pub fn remove_segments() {
    let pid = std::process::id() & 0x3f_ffff;
    for count in 1..=CREATED.load(Ordering::Relaxed) {
        // SAFETY: an object name; a removed one only fails.
        unsafe { libc::shm_unlink(object_name((count << 22) | pid).as_ptr()) };
    }
}

/// `child` in a backend of its own (a forked process, in a process group with
/// the workers it starts): its exit code, or a panic when it still runs after
/// 30 s.
pub fn in_own_backend(child: impl FnOnce() -> i32) -> i32 {
    // SAFETY: the child runs `child` and exits.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork failed");
    if pid == 0 {
        // SAFETY: the variable's storage (mod.rs), the child's own copy: the
        // pid its workers join the lock group of; a group of its own to kill.
        unsafe {
            pg_sys::MyProcPid = libc::getpid();
            libc::setpgid(0, 0);
        }
        let code = child();
        // SAFETY: the end of the backend's process, without the test's atexit.
        unsafe { libc::_exit(code) }
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut status = 0;
    // SAFETY: a child of this process.
    while unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) } == 0 {
        if Instant::now() > deadline {
            // SAFETY: the child's group, and the child.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
                libc::waitpid(pid, &mut status, 0);
            }
            panic!("the backend still runs 30 s on");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(libc::WIFEXITED(status), "status {status:#x}");
    libc::WEXITSTATUS(status)
}

// ---- sharedfileset.c, fileset.c and fd.c's virtual files ----

/// A file is its descriptor.
fn file_set_dir(fs: &pg_sys::FileSet) -> String {
    format!(
        "base/pgsql_tmp/pgsql_tmp{}.{}.fileset",
        fs.creator_pid, fs.number
    )
}

static FILE_SETS: AtomicU32 = AtomicU32::new(0);

/// The reference count of the processes attached, in the shared set.
fn refcnt(fileset: *mut pg_sys::SharedFileSet) -> &'static std::sync::atomic::AtomicI32 {
    unsafe { std::sync::atomic::AtomicI32::from_ptr(&raw mut (*fileset).refcnt) }
}

/// The last process to detach removes the set's files.
unsafe extern "C-unwind" fn detach_file_set(_seg: *mut pg_sys::dsm_segment, arg: Datum) {
    let fileset = arg.cast_mut_ptr::<pg_sys::SharedFileSet>();
    if refcnt(fileset).fetch_sub(1, Ordering::AcqRel) == 1 {
        let _ = std::fs::remove_dir_all(file_set_dir(unsafe { &(*fileset).fs }));
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn SharedFileSetInit(
    fileset: *mut pg_sys::SharedFileSet,
    seg: *mut pg_sys::dsm_segment,
) {
    unsafe {
        (*fileset).fs.creator_pid = libc::getpid();
        (*fileset).fs.number = FILE_SETS.fetch_add(1, Ordering::Relaxed);
        (*fileset).fs.ntablespaces = 0;
        refcnt(fileset).store(1, Ordering::Release);
        on_dsm_detach(seg, Some(detach_file_set), Datum::from(fileset));
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn SharedFileSetAttach(
    fileset: *mut pg_sys::SharedFileSet,
    seg: *mut pg_sys::dsm_segment,
) {
    let before = refcnt(fileset).fetch_add(1, Ordering::AcqRel);
    assert!(
        before > 0,
        "could not attach to a SharedFileSet that is already destroyed"
    );
    unsafe { on_dsm_detach(seg, Some(detach_file_set), Datum::from(fileset)) };
}

fn open_in_set(fs: *mut pg_sys::FileSet, name: *const c_char, flags: c_int) -> pg_sys::File {
    let dir = file_set_dir(unsafe { &*fs });
    std::fs::create_dir_all(&dir).unwrap();
    let name = unsafe { CStr::from_ptr(name) }.to_str().unwrap();
    let path = CString::new(format!("{dir}/{name}")).unwrap();
    unsafe { libc::open(path.as_ptr(), flags, 0o600) }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn FileSetCreate(
    fs: *mut pg_sys::FileSet,
    name: *const c_char,
) -> pg_sys::File {
    let file = open_in_set(fs, name, libc::O_RDWR | libc::O_CREAT | libc::O_TRUNC);
    assert!(file > 0, "could not create temporary file");
    file
}

/// -1 when there is no such file, as fileset.c answers.
#[no_mangle]
pub unsafe extern "C-unwind" fn FileSetOpen(
    fs: *mut pg_sys::FileSet,
    name: *const c_char,
    mode: c_int,
) -> pg_sys::File {
    open_in_set(fs, name, mode)
}

#[no_mangle]
pub unsafe extern "C-unwind" fn FileWriteV(
    file: pg_sys::File,
    iov: *const pg_sys::iovec,
    iovcnt: c_int,
    offset: libc::off_t,
    _wait_event_info: u32,
) -> isize {
    unsafe { libc::pwritev(file, iov.cast(), iovcnt, offset) }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn FileReadV(
    file: pg_sys::File,
    iov: *const pg_sys::iovec,
    iovcnt: c_int,
    offset: libc::off_t,
    _wait_event_info: u32,
) -> isize {
    unsafe { libc::preadv(file, iov.cast(), iovcnt, offset) }
}

#[no_mangle]
pub extern "C-unwind" fn FileClose(file: pg_sys::File) {
    unsafe { libc::close(file) };
}

// ---- shm_toc.c ----

/// The table of contents at a segment's start: the chunks are allocated
/// from its end, as shm_toc.c does.
#[repr(C)]
struct Toc {
    magic: u64,
    total: usize,
    allocated: usize,
    nentry: usize,
    entries: [(u64, usize); 0],
}

fn buffer_align(len: usize) -> usize {
    len.next_multiple_of(32)
}

#[no_mangle]
pub unsafe extern "C-unwind" fn shm_toc_estimate(e: *mut pg_sys::shm_toc_estimator) -> Size {
    let e = unsafe { &*e };
    buffer_align(
        size_of::<Toc>() + e.number_of_keys * size_of::<(u64, usize)>() + e.space_for_chunks,
    )
}

#[no_mangle]
pub unsafe extern "C-unwind" fn shm_toc_create(
    magic: u64,
    address: *mut c_void,
    nbytes: Size,
) -> *mut pg_sys::shm_toc {
    let toc = address.cast::<Toc>();
    unsafe {
        toc.write(Toc {
            magic,
            total: nbytes,
            allocated: 0,
            nentry: 0,
            entries: [],
        })
    };
    toc.cast()
}

#[no_mangle]
pub unsafe extern "C-unwind" fn shm_toc_attach(
    magic: u64,
    address: *mut c_void,
) -> *mut pg_sys::shm_toc {
    if unsafe { (*address.cast::<Toc>()).magic } == magic {
        address.cast()
    } else {
        std::ptr::null_mut()
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn shm_toc_allocate(
    toc: *mut pg_sys::shm_toc,
    nbytes: Size,
) -> *mut c_void {
    let t = unsafe { &mut *toc.cast::<Toc>() };
    let nbytes = buffer_align(nbytes);
    let used = size_of::<Toc>() + t.nentry * size_of::<(u64, usize)>() + t.allocated;
    assert!(used + nbytes <= t.total, "pg_mock: out of shared memory");
    t.allocated += nbytes;
    unsafe { toc.cast::<u8>().add(t.total - t.allocated).cast() }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn shm_toc_insert(
    toc: *mut pg_sys::shm_toc,
    key: u64,
    address: *mut c_void,
) {
    let t = unsafe { &mut *toc.cast::<Toc>() };
    let offset = unsafe { address.cast::<u8>().offset_from(toc.cast::<u8>()) } as usize;
    unsafe { t.entries.as_mut_ptr().add(t.nentry).write((key, offset)) };
    t.nentry += 1;
}

#[no_mangle]
pub unsafe extern "C-unwind" fn shm_toc_lookup(
    toc: *mut pg_sys::shm_toc,
    key: u64,
    no_error: bool,
) -> *mut c_void {
    let t = unsafe { &*toc.cast::<Toc>() };
    for i in 0..t.nentry {
        let (k, offset) = unsafe { t.entries.as_ptr().add(i).read() };
        if k == key {
            return unsafe { toc.cast::<u8>().add(offset).cast() };
        }
    }
    assert!(no_error, "pg_mock: could not find key {key} in shm TOC");
    std::ptr::null_mut()
}

// ---- the leader's state a worker restores ----

/// The active snapshot of the leader's statement.
#[no_mangle]
pub extern "C-unwind" fn GetActiveSnapshot() -> pg_sys::Snapshot {
    static SNAPSHOT: Mutex<usize> = Mutex::new(0);
    let mut s = SNAPSHOT.lock().unwrap();
    if *s == 0 {
        // SAFETY: a zeroed snapshot, xmin the transaction's own ID.
        let snapshot = unsafe { libc::calloc(1, size_of::<pg_sys::SnapshotData>()) }
            .cast::<pg_sys::SnapshotData>();
        unsafe { (*snapshot).xmin = super::xact::XID };
        *s = snapshot as usize;
    }
    *s as pg_sys::Snapshot
}

#[no_mangle]
pub extern "C-unwind" fn EstimateSnapshotSpace(_snapshot: pg_sys::Snapshot) -> Size {
    size_of::<pg_sys::SnapshotData>()
}

#[no_mangle]
pub unsafe extern "C-unwind" fn SerializeSnapshot(
    snapshot: pg_sys::Snapshot,
    start_address: *mut c_char,
) {
    unsafe {
        std::ptr::copy_nonoverlapping(
            snapshot.cast::<u8>(),
            start_address.cast(),
            size_of::<pg_sys::SnapshotData>(),
        )
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn RestoreSnapshot(start_address: *mut c_char) -> pg_sys::Snapshot {
    unsafe {
        let s = libc::malloc(size_of::<pg_sys::SnapshotData>()).cast::<pg_sys::SnapshotData>();
        std::ptr::copy_nonoverlapping(
            start_address.cast::<u8>(),
            s.cast(),
            size_of::<pg_sys::SnapshotData>(),
        );
        s
    }
}

#[no_mangle]
pub extern "C-unwind" fn RestoreTransactionSnapshot(
    _snapshot: pg_sys::Snapshot,
    _source_pgproc: *mut c_void,
) {
}

#[no_mangle]
pub extern "C-unwind" fn PushActiveSnapshot(_snapshot: pg_sys::Snapshot) {}

#[no_mangle]
pub extern "C-unwind" fn PopActiveSnapshot() {}

/// The GUCs' and the libraries' state: bytes the worker takes back unread.
const STATE_LEN: usize = 8;

#[no_mangle]
pub extern "C-unwind" fn EstimateGUCStateSpace() -> Size {
    STATE_LEN
}

#[no_mangle]
pub unsafe extern "C-unwind" fn SerializeGUCState(maxsize: Size, _start_address: *mut c_char) {
    assert!(maxsize >= STATE_LEN);
}

#[no_mangle]
pub extern "C-unwind" fn RestoreGUCState(_gucstate: *mut c_void) {}

#[no_mangle]
pub extern "C-unwind" fn EstimateLibraryStateSpace() -> Size {
    STATE_LEN
}

#[no_mangle]
pub unsafe extern "C-unwind" fn SerializeLibraryState(maxsize: Size, _start_address: *mut c_char) {
    assert!(maxsize >= STATE_LEN);
}

#[no_mangle]
pub extern "C-unwind" fn RestoreLibraryState(_start_address: *mut c_char) {}

#[no_mangle]
pub extern "C-unwind" fn InvalidateSystemCaches() {
    super::rel::forget_entry();
}

#[no_mangle]
pub extern "C-unwind" fn GetAuthenticatedUserId() -> Oid {
    Oid::from(USER)
}

#[no_mangle]
pub extern "C-unwind" fn GetSessionUserId() -> Oid {
    Oid::from(USER)
}

#[no_mangle]
pub extern "C-unwind" fn GetSessionUserIsSuperuser() -> bool {
    true
}

#[no_mangle]
pub extern "C-unwind" fn GetCurrentRoleId() -> Oid {
    Oid::INVALID
}

#[no_mangle]
pub unsafe extern "C-unwind" fn GetUserIdAndSecContext(userid: *mut Oid, sec_context: *mut c_int) {
    unsafe {
        *userid = Oid::from(USER);
        *sec_context = 0;
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn GetTempNamespaceState(ns: *mut Oid, toast_ns: *mut Oid) {
    unsafe {
        *ns = Oid::INVALID;
        *toast_ns = Oid::INVALID;
    }
}

#[no_mangle]
pub extern "C-unwind" fn SetSessionAuthorization(_userid: Oid, _is_superuser: bool) {}

#[no_mangle]
pub extern "C-unwind" fn SetCurrentRoleId(_roleid: Oid, _is_superuser: bool) {}

#[no_mangle]
pub extern "C-unwind" fn SetUserIdAndSecContext(_userid: Oid, _sec_context: c_int) {}

#[no_mangle]
pub extern "C-unwind" fn SetTempNamespaceState(_ns: Oid, _toast_ns: Oid) {}

#[no_mangle]
pub extern "C-unwind" fn GetCurrentTransactionStartTimestamp() -> pg_sys::TimestampTz {
    0
}

#[no_mangle]
pub extern "C-unwind" fn GetCurrentStatementStartTimestamp() -> pg_sys::TimestampTz {
    0
}

/// xact.c asserts IsParallelWorker().
#[no_mangle]
pub extern "C-unwind" fn SetParallelStartTimestamps(
    _xact_ts: pg_sys::TimestampTz,
    _stmt_ts: pg_sys::TimestampTz,
) {
    // SAFETY: the variable's storage (mod.rs).
    assert!(
        unsafe { pg_sys::ParallelWorkerNumber } >= 0,
        "SetParallelStartTimestamps outside a parallel worker"
    );
}
