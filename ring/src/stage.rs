//! The stage line's per-process timestamps and the container's CPU counters,
//! and INDEX_STATS's per-index times, independent of PostgreSQL.

/// One index's share of a writer's time (INDEX_STATS): sorting its buffers,
/// writing its runs.  (Forming its entries is not timed: a clock read per
/// entry costs as much as the forming.)
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct IndexNs {
    pub sort_ns: u64,
    pub run_write_ns: u64,
}

/// Where each writing process publishes what it spent, one trailer after
/// another from the first: its `head` bytes of totals, then `stat_indexes`
/// `IndexNs`.
#[derive(Clone, Copy)]
pub struct TrailerLayout {
    pub head: usize,
    pub stat_indexes: usize,
}

impl TrailerLayout {
    /// One process's trailer.
    pub fn bytes(self) -> usize {
        self.head + self.stat_indexes * std::mem::size_of::<IndexNs>()
    }

    /// Process `w`'s trailer, from the first one's start.
    pub fn trailer(self, w: usize) -> std::ops::Range<usize> {
        let bytes = self.bytes();
        w * bytes..(w + 1) * bytes
    }

    /// The index times within a trailer, after its totals.
    pub fn index_times(self) -> std::ops::Range<usize> {
        self.head..self.bytes()
    }
}

/// Index `index` of a writing process's `times` took `sort_ns` more sorting
/// and `run_write_ns` more writing runs; nothing for an index not kept apart.
pub fn add_index_time(times: &mut [IndexNs], index: usize, sort_ns: u64, run_write_ns: u64) {
    if let Some(x) = times.get_mut(index) {
        x.sort_ns += sort_ns;
        x.run_write_ns += run_write_ns;
    }
}

/// Each of `nindexes` indexes' (sort, run write) seconds, summed over the
/// processes' `times` (one slice a process, in index order).
pub fn index_secs<'a>(
    nindexes: usize,
    times: impl IntoIterator<Item = &'a [IndexNs]>,
) -> Vec<(f64, f64)> {
    let mut secs = vec![(0.0, 0.0); nindexes];
    for process in times {
        for ((sort, write), x) in secs.iter_mut().zip(process) {
            *sort += x.sort_ns as f64 / 1e9;
            *write += x.run_write_ns as f64 / 1e9;
        }
    }
    secs
}

/// INDEX_STATS's line: each index's `name` and its (sort, run write)
/// seconds, in index order, as `ts 0.120/0.340, key15 0.200/0.410`.
pub fn index_times_line(secs: &[(f64, f64)], mut name: impl FnMut(usize) -> String) -> String {
    secs.iter()
        .enumerate()
        .map(|(i, (sort, write))| format!("{} {sort:.3}/{write:.3}", name(i)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The seconds from `from` to each stamp of `at` (unix ns), in the order
/// given, as `+0.473 +0.481`; a zero stamp (a process that never got there)
/// prints as `-`.
pub fn offsets_line(from: u64, at: &[u64]) -> String {
    at.iter()
        .map(|&t| match t {
            0 => "-".to_string(),
            t if t >= from => format!("+{:.3}", (t - from) as f64 / 1e9),
            t => format!("-{:.3}", (from - t) as f64 / 1e9),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// A cgroup v2 `cpu.stat`'s counters so far: the CPU time its processes
/// used, and how many periods its CPU limit (`cpu.max`) held them and for
/// how long, summed over the CPUs.  A cgroup without the cpu controller has
/// no throttle lines.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuStat {
    pub usage_usec: u64,
    pub nr_throttled: u64,
    pub throttled_usec: u64,
}

impl CpuStat {
    /// The counters in `text`, a `cpu.stat`'s contents; 0 for a line it
    /// lacks or whose value is not a number.
    pub fn parse(text: &str) -> CpuStat {
        let value = |key: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(key))
                .and_then(|v| v.trim().parse::<u64>().ok())
                .unwrap_or(0)
        };
        CpuStat {
            usage_usec: value("usage_usec "),
            nr_throttled: value("nr_throttled "),
            throttled_usec: value("throttled_usec "),
        }
    }
}
