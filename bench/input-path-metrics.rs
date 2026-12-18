//! Exclusive thread-time accounting in isolated input-path benchmark builds.
use std::{cell::RefCell, collections::BTreeMap, io::Write};

#[derive(Default)]
struct Metric { calls: u64, wall: u128, cpu: u128, start: u128, end: u128 }
#[derive(Default)]
struct State { metrics: BTreeMap<&'static str, Metric>, children: Vec<(u128, u128)> }
thread_local! { static STATE: RefCell<State> = RefCell::new(State::default()); }

fn clock(id: libc::clockid_t) -> u128 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: supported clock and writable timespec.
    assert_eq!(unsafe { libc::clock_gettime(id, &mut t) }, 0);
    t.tv_sec as u128 * 1_000_000_000 + t.tv_nsec as u128
}

pub fn monotonic_ns() -> u64 { clock(libc::CLOCK_MONOTONIC) as u64 }

/// A fresh PostgreSQL background process has zero process CPU at fork.
/// Charge its PostgreSQL initialization, before our callback, to startup too.
pub fn worker_started(launch_ns: u64) {
    let end = clock(libc::CLOCK_MONOTONIC);
    let wall = end - u128::from(launch_ns);
    let cpu = clock(libc::CLOCK_PROCESS_CPUTIME_ID);
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        assert!(s.children.is_empty());
        assert!(!s.metrics.contains_key("worker_start"));
        s.metrics.insert("worker_start", Metric { calls: 1, wall, cpu, start: launch_ns.into(), end });
    });
}

pub struct Scope { name: &'static str, wall: u128, cpu: u128 }
impl Scope {
    pub fn new(name: &'static str) -> Self {
        STATE.with(|s| s.borrow_mut().children.push((0, 0)));
        Self { name, wall: clock(libc::CLOCK_MONOTONIC), cpu: clock(libc::CLOCK_THREAD_CPUTIME_ID) }
    }
}
impl Drop for Scope {
    fn drop(&mut self) {
        let cpu = clock(libc::CLOCK_THREAD_CPUTIME_ID) - self.cpu;
        let end = clock(libc::CLOCK_MONOTONIC);
        let wall = end - self.wall;
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            let (child_wall, child_cpu) = s.children.pop().expect("balanced scopes");
            if let Some(parent) = s.children.last_mut() { parent.0 += wall; parent.1 += cpu; }
            let m = s.metrics.entry(self.name).or_default();
            if m.calls == 0 { m.start = self.wall; } else { m.start = m.start.min(self.wall); }
            m.end = m.end.max(end);
            m.calls += 1;
            m.wall += wall.checked_sub(child_wall).expect("nested wall time");
            m.cpu += cpu.checked_sub(child_cpu).expect("nested CPU time");
        });
    }
}

pub struct Session;
impl Default for Session { fn default() -> Self { Self::new() } }
impl Session {
    pub fn new() -> Self {
        STATE.with(|s| { let mut s = s.borrow_mut(); assert!(s.children.is_empty()); s.metrics.clear(); });
        Self
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: gettid takes no arguments.
        let tid = unsafe { libc::syscall(libc::SYS_gettid) };
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            assert!(s.children.is_empty());
            for (name, m) in std::mem::take(&mut s.metrics) {
                let line = format!("PPBL_INPUT_PART,{},{tid},{name},{},{},{},{},{}\n", std::process::id(), m.calls, m.wall, m.cpu, m.start, m.end);
                std::io::stderr().lock().write_all(line.as_bytes()).expect("part metrics output");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_scope_is_charged_only_to_child() {
        let _session = Session::new();
        let outer = Scope::new("outer");
        let inner = Scope::new("inner");
        std::hint::black_box(clock(libc::CLOCK_THREAD_CPUTIME_ID));
        drop(inner);
        drop(outer);
        STATE.with(|s| { let s = s.borrow(); assert!(s.children.is_empty()); assert_eq!(s.metrics["inner"].calls, 1); assert_eq!(s.metrics["outer"].calls, 1); });
    }
}
