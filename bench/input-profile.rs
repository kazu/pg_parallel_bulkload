//! Installed only in isolated benchmark builds by input-profile.nu.
//! No record-level clocks and no PostgreSQL calls from producer threads.
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::Write;

#[derive(Default)]
struct Metric {
    calls: u64,
    wall: u128,
    cpu: u128,
    first: u128,
    last: u128,
}

thread_local! {
    static METRICS: RefCell<BTreeMap<&'static str, Metric>> = const { RefCell::new(BTreeMap::new()) };
}

fn clock_ns(clock: libc::clockid_t) -> u128 {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: both supported clocks accept a writable timespec.
    let status = unsafe { libc::clock_gettime(clock, &mut time) };
    assert_eq!(status, 0, "profile clock unavailable");
    time.tv_sec as u128 * 1_000_000_000 + time.tv_nsec as u128
}

fn cpu_ns() -> u128 {
    clock_ns(libc::CLOCK_THREAD_CPUTIME_ID)
}

pub struct Scope {
    name: &'static str,
    at: u128,
    cpu: u128,
}

impl Scope {
    pub fn new(name: &'static str) -> Self {
        Self {
            name,
            at: clock_ns(libc::CLOCK_MONOTONIC),
            cpu: cpu_ns(),
        }
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        let cpu = cpu_ns() - self.cpu;
        let end = clock_ns(libc::CLOCK_MONOTONIC);
        let wall = end - self.at;
        METRICS.with(|metrics| {
            let mut metrics = metrics.borrow_mut();
            let metric = metrics.entry(self.name).or_default();
            if metric.calls == 0 {
                metric.first = self.at;
            }
            metric.calls += 1;
            metric.wall += wall;
            metric.cpu += cpu;
            metric.last = end;
        });
    }
}

/// Flush once per load or producer lifetime, never once per frame.
pub struct Session;
impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}
impl Session {
    pub fn new() -> Self {
        METRICS.with(|metrics| metrics.borrow_mut().clear());
        Self
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: gettid has no arguments or memory preconditions.
        let tid = unsafe { libc::syscall(libc::SYS_gettid) };
        METRICS.with(|metrics| {
            for (name, m) in std::mem::take(&mut *metrics.borrow_mut()) {
                let line = format!(
                    "PPBL_INPUT_PROFILE,{},{tid},{name},{},{},{},{},{}\n",
                    std::process::id(),
                    m.calls,
                    m.wall,
                    m.cpu,
                    m.first,
                    m.last
                );
                // One short write per line, avoiding interleaved formatting
                // fragments from independent PostgreSQL worker processes.
                std::io::stderr()
                    .lock()
                    .write_all(line.as_bytes())
                    .expect("input profile output");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stages_accumulate_per_thread_and_keep_nested_intervals_separate() {
        let _session = Session::new();
        {
            let _outer = Scope::new("outer");
            for _ in 0..3 {
                let _inner = Scope::new("inner");
                std::hint::black_box(cpu_ns());
            }
        }
        std::thread::spawn(|| {
            let _session = Session::new();
            drop(Scope::new("inner"));
            METRICS.with(|m| assert_eq!(m.borrow()["inner"].calls, 1));
        })
        .join()
        .unwrap();
        METRICS.with(|m| {
            let m = m.borrow();
            assert_eq!(m["inner"].calls, 3);
            assert_eq!(m["outer"].calls, 1);
            assert!(m["outer"].wall >= m["inner"].wall);
            assert!(m["outer"].cpu >= m["inner"].cpu);
            assert!(m["outer"].first <= m["inner"].first);
            assert!(m["outer"].last >= m["inner"].last);
        });
    }
}
