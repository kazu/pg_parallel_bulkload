//! CPU affinity (WORKER_AFFINITY): the set this process may run on and
//! pinning to one CPU of it.

use ppbl_ring::stage::CpuStat;

/// The CPU set of this process, as `sched_getaffinity` returns it.
pub struct CpuSet(libc::cpu_set_t);

/// Block signals while creating a reading thread, so it inherits the mask.
/// PostgreSQL's signal handlers must stay on its backend's main thread.
pub struct SignalMask {
    previous: libc::sigset_t,
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl SignalMask {
    pub fn block() -> std::io::Result<Self> {
        // SAFETY: both sets are valid writable storage. pthread_sigmask changes
        // only the calling thread's mask, which Drop restores after spawning.
        unsafe {
            let mut all = std::mem::zeroed();
            let mut previous = std::mem::zeroed();
            libc::sigfillset(&mut all);
            let rc = libc::pthread_sigmask(libc::SIG_BLOCK, &all, &mut previous);
            if rc != 0 {
                return Err(std::io::Error::from_raw_os_error(rc));
            }
            Ok(Self {
                previous,
                _thread: std::marker::PhantomData,
            })
        }
    }
}

impl Drop for SignalMask {
    fn drop(&mut self) {
        // SAFETY: restore the saved mask on the same spawning thread.
        unsafe {
            libc::pthread_sigmask(libc::SIG_SETMASK, &self.previous, std::ptr::null_mut());
        }
    }
}

/// Wait while a shared slot has the expected state. The bounded wait lets
/// the caller observe PostgreSQL interrupts or producer cancellation.
pub fn wait_slot(state: &std::sync::atomic::AtomicU32, expected: u32) {
    let timeout = libc::timespec {
        tv_sec: 0,
        tv_nsec: 10_000_000,
    };
    // SAFETY: the aligned atomic remains mapped for the syscall. FUTEX_WAIT
    // checks its value atomically with sleeping, so publication cannot be lost.
    // No PRIVATE flag: the peer may be a PostgreSQL worker in another process.
    unsafe {
        libc::syscall(
            libc::SYS_futex,
            state.as_ptr(),
            libc::FUTEX_WAIT,
            expected,
            &timeout,
        );
    }
}

/// Wake the one peer waiting for this slot's ownership to change.
pub fn wake_slot(state: &std::sync::atomic::AtomicU32) {
    // SAFETY: state is a live, aligned shared atomic. The syscall reads no
    // payload bytes; release/acquire on state protects those bytes.
    unsafe {
        libc::syscall(libc::SYS_futex, state.as_ptr(), libc::FUTEX_WAKE, 1);
    }
}

impl CpuSet {
    /// `sched_getaffinity(0, ...)`; `None` when the set cannot be read.
    pub fn current() -> Option<CpuSet> {
        // SAFETY: a zeroed cpu_set_t is a valid (empty) set the kernel fills.
        let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
        // SAFETY: the set is writable for its size.
        let rc =
            unsafe { libc::sched_getaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &mut set) };
        (rc == 0).then_some(CpuSet(set))
    }

    /// `CPU_COUNT`.
    pub fn count(&self) -> usize {
        // SAFETY: a set read by the kernel.
        unsafe { libc::CPU_COUNT(&self.0) as usize }
    }

    /// The `index`th CPU of the set, round-robin (`index % count`); `None` for an empty set.
    pub fn nth(&self, index: usize) -> Option<usize> {
        let n = self.count();
        if n == 0 {
            return None;
        }
        let mut index = index % n;
        for cpu in 0..libc::CPU_SETSIZE as usize {
            // SAFETY: `cpu` is below CPU_SETSIZE.
            if unsafe { libc::CPU_ISSET(cpu, &self.0) } {
                if index == 0 {
                    return Some(cpu);
                }
                index -= 1;
            }
        }
        None
    }

    /// `sched_setaffinity(0, ...)` back to this set; `Err(errno)` on failure.
    pub fn restore(&self) -> Result<(), i32> {
        // SAFETY: a set of the right size.
        let rc =
            unsafe { libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &self.0) };
        if rc == 0 {
            Ok(())
        } else {
            Err(super::fd::last_errno())
        }
    }
}

/// `sched_setaffinity` to the one CPU; `Err(errno)` on failure.
pub fn pin_to(cpu: usize) -> Result<(), i32> {
    // SAFETY: a zeroed set with one CPU below CPU_SETSIZE set.
    unsafe {
        let mut one: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_SET(cpu, &mut one);
        if libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &one) == 0 {
            Ok(())
        } else {
            Err(super::fd::last_errno())
        }
    }
}

/// `strftime("%Y%m%d%H%M%S_", localtime(&tm))`.
pub fn local_timestamp(secs: i64) -> String {
    let mut buf = [0u8; 32];
    // SAFETY: a zeroed tm filled by localtime_r; strftime writes within `buf`.
    let n = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        let t: libc::time_t = secs;
        libc::localtime_r(&t, &mut tm);
        libc::strftime(
            buf.as_mut_ptr().cast(),
            buf.len(),
            c"%Y%m%d%H%M%S_".as_ptr(),
            &tm,
        )
    };
    String::from_utf8_lossy(&buf[..n]).into_owned()
}

/// The CPU time the container has used so far, in seconds, from the cgroup's
/// `cpu.stat` (`usage_usec`); 0 without the cgroup v2 file.  Two readings
/// around an interval, divided by its wall clock, are the cores busy in it.
pub fn cgroup_cpu_secs() -> f64 {
    cgroup_cpu_stat().usage_usec as f64 / 1e6
}

/// The cgroup's `cpu.stat` counters so far; all 0 without the cgroup v2
/// file.
pub fn cgroup_cpu_stat() -> CpuStat {
    std::fs::read_to_string("/sys/fs/cgroup/cpu.stat")
        .map(|s| CpuStat::parse(&s))
        .unwrap_or_default()
}

/// `sysconf(_SC_NPROCESSORS_ONLN)`.
pub fn cpus_online() -> usize {
    // SAFETY: plain call.
    let n = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) };
    if n < 1 {
        1
    } else {
        n as usize
    }
}
