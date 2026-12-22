//! Backend identity and socket/latch waits used by the tuple queue.

use std::ffi::{c_char, c_int, c_long};
use std::time::{Duration, Instant};

use pgrx::pg_sys;

// The test backend can connect through the default PostgreSQL socket path.
// Tests may override it with PGHOST, as the production connector does.
#[no_mangle]
pub static mut Unix_socket_directories: *mut c_char = c"/tmp".as_ptr() as *mut c_char;

#[no_mangle]
pub unsafe extern "C-unwind" fn BackendPidGetProc(pid: c_int) -> *mut pg_sys::PGPROC {
    // SAFETY: mock globals are installed by parallel::start_procs before a
    // backend test runs.  The first slot is the leader after a worker forks.
    unsafe {
        if pid == pg_sys::MyProcPid {
            return pg_sys::MyProc;
        }
        if !pg_sys::ProcGlobal.is_null() {
            let procs = (*pg_sys::ProcGlobal).allProcs;
            // parallel::start_procs allocates 33 PGPROC slots.
            for slot in 0..((*pg_sys::ProcGlobal).allProcCount as usize).min(33) {
                let proc = procs.add(slot);
                if (*proc).pid == pid {
                    return proc;
                }
            }
            if pid == libc::getppid() {
                return procs;
            }
        }
        std::ptr::null_mut()
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn WaitLatchOrSocket(
    latch: *mut pg_sys::Latch,
    wake_events: c_int,
    sock: pg_sys::pgsocket,
    timeout: c_long,
    _wait_event_info: u32,
) -> c_int {
    let started = Instant::now();
    let latch_requested = wake_events & pg_sys::WL_LATCH_SET as c_int != 0;
    let read_requested = wake_events & pg_sys::WL_SOCKET_READABLE as c_int != 0;
    let write_requested = wake_events & pg_sys::WL_SOCKET_WRITEABLE as c_int != 0;
    loop {
        if latch_requested
            && !latch.is_null()
            && unsafe { (&raw const (*latch).is_set).read_volatile() } != 0
        {
            return pg_sys::WL_LATCH_SET as c_int;
        }
        let slice_ms = if timeout >= 0 {
            (timeout as u64)
                .saturating_sub(started.elapsed().as_millis() as u64)
                .min(10) as c_int
        } else {
            10
        };
        let mut fd = libc::pollfd {
            fd: sock,
            events: (if read_requested { libc::POLLIN } else { 0 })
                | (if write_requested { libc::POLLOUT } else { 0 }),
            revents: 0,
        };
        let nfds = if sock >= 0 && (read_requested || write_requested) {
            1
        } else {
            0
        };
        let ready = unsafe { libc::poll(&mut fd, nfds, slice_ms) };
        if ready > 0 {
            assert_eq!(fd.revents & libc::POLLNVAL, 0, "invalid mock socket");
            let readable = fd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0;
            let writable = fd.revents & (libc::POLLOUT | libc::POLLHUP | libc::POLLERR) != 0;
            if read_requested && readable {
                return pg_sys::WL_SOCKET_READABLE as c_int;
            }
            if write_requested && writable {
                return pg_sys::WL_SOCKET_WRITEABLE as c_int;
            }
        } else if ready < 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            panic!("mock WaitLatchOrSocket poll failed");
        }
        if latch_requested
            && !latch.is_null()
            && unsafe { (&raw const (*latch).is_set).read_volatile() } != 0
        {
            return pg_sys::WL_LATCH_SET as c_int;
        }
        if timeout >= 0 && started.elapsed() >= Duration::from_millis(timeout as u64) {
            return pg_sys::WL_TIMEOUT as c_int;
        }
    }
}
