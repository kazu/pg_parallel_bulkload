//! A one-message shared-memory queue for PostgreSQL's diagnostic redirect.
//! The queue itself lives in the DSM region, so worker and leader may map it
//! at different addresses. Handles and the redirect are local to each process.

use std::ffi::{c_int, c_void, CStr};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU8, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use pgrx::pg_sys;

use super::elog::{self, Report};

const CAPACITY: usize =
    16 * 1024 - 3 * size_of::<AtomicUsize>() - 2 * size_of::<AtomicPtr<pg_sys::PGPROC>>();

#[repr(C)]
struct Queue {
    // 0: empty, 1: ready, 2: borrowed by the receiver.
    state: AtomicUsize,
    len: AtomicUsize,
    worker: AtomicUsize,
    sender: AtomicPtr<pg_sys::PGPROC>,
    receiver: AtomicPtr<pg_sys::PGPROC>,
    data: [u8; CAPACITY],
}

struct Handle {
    queue: *mut Queue,
    worker: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub enum DiagnosticEvent {
    Detached { worker: usize, notices: usize },
    ErrorReplayed,
}

static REDIRECT: AtomicPtr<Handle> = AtomicPtr::new(std::ptr::null_mut());
static CLIENT_NOTICES: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());
static DIAGNOSTIC_EVENTS: Mutex<Vec<DiagnosticEvent>> = Mutex::new(Vec::new());
static CREATED: AtomicUsize = AtomicUsize::new(0);
static ERROR_COUNTS: AtomicPtr<ErrorCounts> = AtomicPtr::new(std::ptr::null_mut());
static BACKPRESSURE: AtomicPtr<AtomicU8> = AtomicPtr::new(std::ptr::null_mut());
static DELAY_WAIT_EVENT: AtomicBool = AtomicBool::new(false);
const SENDER_SIGNALED: u8 = 1;
const RECEIVER_CHECKED: u8 = 2;
const RECEIVER_WAITING: u8 = 3;
const RECEIVER_WOKEN: u8 = 4;

#[repr(C)]
struct ErrorCounts {
    emitted: [AtomicU32; 8],
    raised: [AtomicU32; 8],
    exited: [AtomicU32; 8],
}

pub fn record_error_outcomes() {
    let ptr = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            size_of::<ErrorCounts>(),
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    assert_ne!(ptr, libc::MAP_FAILED);
    ERROR_COUNTS.store(ptr.cast(), Ordering::Relaxed);
}

pub fn error_outcomes(workers: usize) -> Vec<(u32, u32, u32)> {
    let ptr = ERROR_COUNTS.load(Ordering::Relaxed);
    assert!(!ptr.is_null());
    (0..workers)
        .map(|worker| unsafe {
            let counts = &*ptr;
            (
                counts.emitted[worker].load(Ordering::Relaxed),
                counts.raised[worker].load(Ordering::Relaxed),
                counts.exited[worker].load(Ordering::Relaxed),
            )
        })
        .collect()
}

fn count_error(which: fn(&ErrorCounts, usize) -> &AtomicU32) {
    let ptr = ERROR_COUNTS.load(Ordering::Relaxed);
    let handle = REDIRECT.load(Ordering::Relaxed);
    if ptr.is_null() || handle.is_null() {
        return;
    }
    let worker = unsafe { (*(*handle).queue).worker.load(Ordering::Relaxed) };
    which(unsafe { &*ptr }, worker).fetch_add(1, Ordering::Relaxed);
}

pub fn count_reraised_error() {
    count_error(|counts, worker| &counts.raised[worker]);
}

fn wire(report: &Report, kind: u8) -> Vec<u8> {
    let mut bytes = vec![kind];
    let severity = if kind == b'E' {
        "ERROR"
    } else if report.level >= pgrx::PgLogLevel::WARNING as c_int {
        "WARNING"
    } else {
        "NOTICE"
    };
    field(&mut bytes, b'S', severity.as_bytes());
    let state: Vec<u8> = (0..5)
        .map(|i| (((report.code >> (i * 6)) & 0x3f) as u8) + b'0')
        .collect();
    field(&mut bytes, b'C', &state);
    field(&mut bytes, b'M', report.message.as_bytes());
    if let Some(context) = &report.context {
        field(&mut bytes, b'W', context.as_bytes());
    }
    bytes.push(0);
    bytes
}

fn field(out: &mut Vec<u8>, code: u8, value: &[u8]) {
    out.push(code);
    out.extend_from_slice(value);
    out.push(0);
}

pub fn record_backpressure() {
    // The mock forks workers. They must observe writes to the same flag.
    let flag = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            size_of::<AtomicU8>(),
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    assert_ne!(flag, libc::MAP_FAILED);
    BACKPRESSURE.store(flag.cast(), Ordering::Release);
}

pub fn wait_for_backpressure() {
    wait_for_diagnostic_step(SENDER_SIGNALED);
}

pub fn delay_backpressure_wait_event() {
    DELAY_WAIT_EVENT.store(true, Ordering::Relaxed);
}

fn wait_for_diagnostic_step(step: u8) {
    let flag = BACKPRESSURE.load(Ordering::Acquire);
    assert!(!flag.is_null());
    let deadline = Instant::now() + Duration::from_secs(5);
    while unsafe { (*flag).load(Ordering::Acquire) } < step {
        assert!(
            Instant::now() < deadline,
            "diagnostic backpressure did not reach step {step}",
        );
        std::thread::yield_now();
    }
}

pub fn diagnostic_latch_wait(wake_events: c_int) {
    if DELAY_WAIT_EVENT.load(Ordering::Relaxed) {
        let probe = BACKPRESSURE.load(Ordering::Acquire);
        if let Some(step) = unsafe { probe.as_ref() } {
            let is_leader = unsafe { pg_sys::MyProc == (*pg_sys::ProcGlobal).allProcs };
            if is_leader
                && step
                    .compare_exchange(
                        RECEIVER_CHECKED,
                        RECEIVER_WAITING,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    )
                    .is_ok()
                && wake_events & pg_sys::WL_TIMEOUT as c_int == 0
            {
                // The sender can publish its wait now, but has already signaled.
                wait_for_diagnostic_step(RECEIVER_WOKEN);
            }
        }
    }
}

pub fn diagnostic_latch_wake(latch: *mut pg_sys::Latch) {
    if DELAY_WAIT_EVENT.load(Ordering::Relaxed) {
        let probe = BACKPRESSURE.load(Ordering::Acquire);
        if let Some(step) = unsafe { probe.as_ref() } {
            let leader_latch = unsafe { &raw mut (*(*pg_sys::ProcGlobal).allProcs).procLatch };
            if latch == leader_latch {
                let _ = step.compare_exchange(
                    RECEIVER_WAITING,
                    RECEIVER_WOKEN,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
            }
        }
    }
}

fn put(queue: &Queue, bytes: &[u8]) {
    assert!(bytes.len() <= CAPACITY, "mock diagnostic exceeds queue");
    if queue.state.load(Ordering::Acquire) != 0 {
        let sender = queue.sender.load(Ordering::Acquire);
        let receiver = queue.receiver.load(Ordering::Acquire);
        // PostgreSQL signals the receiver before publishing the sender's wait event.
        super::xlog::SetLatch(unsafe { &raw mut (*receiver).procLatch });
        let flag = BACKPRESSURE.load(Ordering::Acquire);
        if let Some(step) = unsafe { flag.as_ref() } {
            step.fetch_max(SENDER_SIGNALED, Ordering::Release);
            if DELAY_WAIT_EVENT.load(Ordering::Relaxed) {
                wait_for_diagnostic_step(RECEIVER_WAITING);
            }
        }
        let wait_event = unsafe { &raw mut (*sender).wait_event_info };
        unsafe {
            wait_event.write_volatile(pg_sys::WaitEventIPC::WAIT_EVENT_MESSAGE_QUEUE_PUT_MESSAGE);
        }
        while queue.state.load(Ordering::Acquire) != 0 {
            std::thread::yield_now();
        }
        unsafe { wait_event.write_volatile(0) };
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), queue.data.as_ptr().cast_mut(), bytes.len())
    };
    queue.len.store(bytes.len(), Ordering::Relaxed);
    queue.state.store(1, Ordering::Release);
}

fn push(report: &Report, kind: u8) {
    let handle = REDIRECT.load(Ordering::Acquire);
    if handle.is_null() {
        return;
    }
    let bytes = wire(report, kind);
    let queue = unsafe { &*(*handle).queue };
    put(queue, &bytes);
}

pub fn forward_notice(report: &Report) {
    push(report, b'N');
}

pub fn client_notices() -> Vec<Vec<u8>> {
    std::mem::take(&mut *CLIENT_NOTICES.lock().unwrap())
}

pub fn diagnostic_events() -> Vec<DiagnosticEvent> {
    std::mem::take(&mut *DIAGNOSTIC_EVENTS.lock().unwrap())
}

pub fn remote_output() {
    unsafe { pg_sys::whereToSendOutput = pg_sys::CommandDest::DestRemote };
}

#[no_mangle]
pub unsafe extern "C-unwind" fn shm_mq_create(
    addr: *mut c_void,
    bytes: usize,
) -> *mut pg_sys::shm_mq {
    assert!(bytes >= size_of::<Queue>());
    let queue = addr.cast::<Queue>();
    unsafe {
        (*queue).state.store(0, Ordering::Relaxed);
        (*queue).len.store(0, Ordering::Relaxed);
        (*queue)
            .worker
            .store(CREATED.fetch_add(1, Ordering::Relaxed), Ordering::Relaxed);
    }
    queue.cast()
}

#[no_mangle]
pub unsafe extern "C-unwind" fn shm_mq_set_receiver(
    mq: *mut pg_sys::shm_mq,
    proc: *mut pg_sys::PGPROC,
) {
    let queue = unsafe { &*mq.cast::<Queue>() };
    queue.receiver.store(proc, Ordering::Release);
}

#[no_mangle]
pub unsafe extern "C-unwind" fn shm_mq_set_sender(
    mq: *mut pg_sys::shm_mq,
    proc: *mut pg_sys::PGPROC,
) {
    let queue = unsafe { &*mq.cast::<Queue>() };
    queue.sender.store(proc, Ordering::Release);
}

#[no_mangle]
pub unsafe extern "C-unwind" fn shm_mq_get_sender(mq: *mut pg_sys::shm_mq) -> *mut pg_sys::PGPROC {
    let queue = unsafe { &*mq.cast::<Queue>() };
    if DELAY_WAIT_EVENT.load(Ordering::Relaxed) {
        let flag = BACKPRESSURE.load(Ordering::Acquire);
        if let Some(step) = unsafe { flag.as_ref() } {
            let _ = step.compare_exchange(
                SENDER_SIGNALED,
                RECEIVER_CHECKED,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
    }
    queue.sender.load(Ordering::Acquire)
}

#[no_mangle]
pub unsafe extern "C-unwind" fn shm_mq_get_queue(
    handle: *mut pg_sys::shm_mq_handle,
) -> *mut pg_sys::shm_mq {
    unsafe { (*handle.cast::<Handle>()).queue.cast() }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn shm_mq_attach(
    mq: *mut pg_sys::shm_mq,
    _seg: *mut pg_sys::dsm_segment,
    _worker: *mut pg_sys::BackgroundWorkerHandle,
) -> *mut pg_sys::shm_mq_handle {
    let queue = mq.cast::<Queue>();
    let worker = unsafe { (*queue).worker.load(Ordering::Relaxed) };
    Box::into_raw(Box::new(Handle { queue, worker })).cast()
}

#[no_mangle]
pub unsafe extern "C-unwind" fn shm_mq_send(
    handle: *mut pg_sys::shm_mq_handle,
    len: usize,
    data: *const c_void,
    nowait: bool,
    _force_flush: bool,
) -> c_int {
    let queue = unsafe { &*(*handle.cast::<Handle>()).queue };
    if nowait && queue.state.load(Ordering::Acquire) != 0 {
        return 1; // SHM_MQ_WOULD_BLOCK
    }
    let bytes = if len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(data.cast::<u8>(), len) }
    };
    put(queue, bytes);
    0 // SHM_MQ_SUCCESS
}

#[no_mangle]
pub unsafe extern "C-unwind" fn shm_mq_receive(
    handle: *mut pg_sys::shm_mq_handle,
    len: *mut usize,
    data: *mut *mut c_void,
    _nowait: bool,
) -> c_int {
    let queue = unsafe { &*(*handle.cast::<Handle>()).queue };
    if queue.state.load(Ordering::Acquire) == 2 {
        queue.state.store(0, Ordering::Release);
    }
    if queue.state.load(Ordering::Acquire) != 1 {
        return 1; // SHM_MQ_WOULD_BLOCK
    }
    unsafe {
        *len = queue.len.load(Ordering::Relaxed);
        *data = queue.data.as_ptr().cast_mut().cast();
    }
    queue.state.store(2, Ordering::Release);
    0 // SHM_MQ_SUCCESS
}

#[no_mangle]
pub unsafe extern "C-unwind" fn shm_mq_detach(handle: *mut pg_sys::shm_mq_handle) {
    let handle = unsafe { Box::from_raw(handle.cast::<Handle>()) };
    let notices = CLIENT_NOTICES.lock().unwrap().len();
    DIAGNOSTIC_EVENTS
        .lock()
        .unwrap()
        .push(DiagnosticEvent::Detached {
            worker: handle.worker,
            notices,
        });
}

#[no_mangle]
pub unsafe extern "C-unwind" fn pq_redirect_to_shm_mq(
    _seg: *mut pg_sys::dsm_segment,
    handle: *mut pg_sys::shm_mq_handle,
) {
    REDIRECT.store(handle.cast(), Ordering::Release);
}

#[no_mangle]
pub unsafe extern "C-unwind" fn EmitErrorReport() {
    if let Some(report) = elog::current_error() {
        count_error(|counts, worker| &counts.emitted[worker]);
        push(&report, b'E');
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn proc_exit(code: c_int) -> ! {
    assert_eq!(code, 1);
    count_error(|counts, worker| &counts.exited[worker]);
    unsafe { libc::_exit(code) }
}

fn fields(bytes: &[u8]) -> Vec<(u8, &[u8])> {
    let mut fields = Vec::new();
    let mut pos = 0;
    while pos < bytes.len() && bytes[pos] != 0 {
        let code = bytes[pos];
        pos += 1;
        let end = bytes[pos..]
            .iter()
            .position(|b| *b == 0)
            .expect("wire field terminator")
            + pos;
        fields.push((code, &bytes[pos..end]));
        pos = end + 1;
    }
    fields
}

#[no_mangle]
pub unsafe extern "C-unwind" fn pq_parse_errornotice(
    msg: *mut pg_sys::StringInfoData,
    edata: *mut pg_sys::ErrorData,
) {
    let msg = unsafe { &*msg };
    let body = unsafe {
        std::slice::from_raw_parts(
            msg.data.cast::<u8>().add(msg.cursor as usize),
            msg.len as usize - msg.cursor as usize,
        )
    };
    let edata = unsafe { &mut *edata };
    edata.elevel = pgrx::PgLogLevel::ERROR as c_int;
    for (code, value) in fields(body) {
        match code {
            b'C' => {
                edata.sqlerrcode = value
                    .iter()
                    .enumerate()
                    .map(|(i, c)| ((*c as c_int - b'0' as c_int) & 0x3f) << (6 * i))
                    .sum();
            }
            b'M' => edata.message = super::memory::cstr(std::str::from_utf8(value).unwrap()),
            b'W' => edata.context = super::memory::cstr(std::str::from_utf8(value).unwrap()),
            _ => {}
        }
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn ThrowErrorData(edata: *mut pg_sys::ErrorData) -> ! {
    DIAGNOSTIC_EVENTS
        .lock()
        .unwrap()
        .push(DiagnosticEvent::ErrorReplayed);
    let e = unsafe { &*edata };
    let message = unsafe { CStr::from_ptr(e.message) }
        .to_string_lossy()
        .into_owned();
    let context = if e.context.is_null() {
        None
    } else {
        Some(
            unsafe { CStr::from_ptr(e.context) }
                .to_string_lossy()
                .into_owned(),
        )
    };
    elog::raise_report(Report {
        level: e.elevel,
        code: e.sqlerrcode,
        message,
        detail: None,
        hint: None,
        context,
    })
}

#[no_mangle]
pub unsafe extern "C-unwind" fn pq_endmessage_reuse(msg: *mut pg_sys::StringInfoData) {
    let msg = unsafe { &*msg };
    assert_eq!(msg.cursor, b'N' as c_int);
    let bytes = unsafe { std::slice::from_raw_parts(msg.data.cast::<u8>(), msg.len as usize) };
    CLIENT_NOTICES.lock().unwrap().push(bytes.to_vec());
}
