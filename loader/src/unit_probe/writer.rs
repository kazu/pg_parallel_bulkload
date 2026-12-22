//! Common PG18 measurements for the old and Rust table writers.

use crate::bl::Writer;
use crate::pg::os::cgroup_cpu_secs;
use crate::pg::relation::{Rel, ACCESS_SHARE_LOCK, NO_LOCK};
use crate::pg::srf::{bytea_datum, text_datum, Call, Datum};
use crate::pg::xact::Oid;
use pgrx::IntoDatum;
use std::time::Instant;

fn backend_cpu_secs() -> f64 {
    // SAFETY: clock_gettime initializes the output value on success.
    let mut ts: libc::timespec = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut ts) };
    assert_eq!(rc, 0, "clock_gettime(CLOCK_PROCESS_CPUTIME_ID)");
    ts.tv_sec as f64 + ts.tv_nsec as f64 * 1e-9
}

struct StageStamp {
    wall: Instant,
    cgroup_cpu: f64,
    backend_cpu: f64,
}

impl StageStamp {
    fn start() -> StageStamp {
        let cgroup_cpu = cgroup_cpu_secs();
        let backend_cpu = backend_cpu_secs();
        StageStamp {
            wall: Instant::now(),
            cgroup_cpu,
            backend_cpu,
        }
    }

    fn finish(self) -> (f64, f64, f64) {
        // Keep the cpu.stat reads outside the reported wall interval. Both
        // variants use the same order and the same two reads per stage.
        let seconds = self.wall.elapsed().as_secs_f64();
        let backend_cpu_seconds = backend_cpu_secs() - self.backend_cpu;
        let cgroup_cpu_seconds = cgroup_cpu_secs() - self.cgroup_cpu;
        (seconds, cgroup_cpu_seconds, backend_cpu_seconds)
    }
}

/// Times the selected writer at the same `init`, `insert`, and `close`
/// boundaries. The source scan is outside the measured intervals.
pub fn buffered_writer(call: Call) -> Datum {
    measure_writer(
        call,
        "BUFFERED",
        ["writer_init", "writer_insert", "writer_close"],
    )
}

/// Times the old C or Rust single-backend DIRECT writer with the same
/// prebuilt tuples and stage boundaries as `buffered_writer`.
pub fn direct_writer(call: Call) -> Datum {
    measure_writer(
        call,
        "DIRECT",
        [
            "writer_direct_init",
            "writer_direct_insert",
            "writer_direct_close",
        ],
    )
}

fn measure_writer(call: Call, kind: &str, stages: [&str; 3]) -> Datum {
    let source: Oid = call.arg(0).expect("STRICT");
    let target: String = call.arg(1).expect("STRICT");
    call.init_materialized();

    let source = Rel::open_table(source, ACCESS_SHARE_LOCK);
    let tuples = source.copy_heap_tuples();
    source.close(NO_LOCK);

    let writer = Writer::create(Some(kind));
    assert!(writer.param("OUTPUT", &target));
    assert!(writer.param("DUPLICATE_BADFILE", "/tmp/ppbl-writer-probe.bad"));

    let init_start = StageStamp::start();
    writer.init();
    let (init_secs, init_cgroup_cpu, init_backend_cpu) = init_start.finish();

    let insert_start = StageStamp::start();
    for &tuple in &tuples {
        writer.insert(tuple);
    }
    let (insert_secs, insert_cgroup_cpu, insert_backend_cpu) = insert_start.finish();

    let close_start = StageStamp::start();
    let result = writer.close(false);
    let (close_secs, close_cgroup_cpu, close_backend_cpu) = close_start.finish();

    for (stage, seconds, cgroup_cpu_seconds, backend_cpu_seconds) in [
        (stages[0], init_secs, init_cgroup_cpu, init_backend_cpu),
        (
            stages[1],
            insert_secs,
            insert_cgroup_cpu,
            insert_backend_cpu,
        ),
        (stages[2], close_secs, close_cgroup_cpu, close_backend_cpu),
    ] {
        call.put_values(
            &[
                text_datum(stage),
                seconds.into_datum().expect("float8"),
                cgroup_cpu_seconds.into_datum().expect("float8"),
                backend_cpu_seconds.into_datum().expect("float8"),
                Datum::from(result.num_dup_new),
                Datum::from(result.num_dup_old),
            ],
            &[false; 6],
        );
    }
    Datum::from(0usize)
}

/// Repeats writer setup and teardown on an empty relation so their
/// small fixed costs can be measured without the row insertion interval.
pub fn buffered_writer_empty(call: Call) -> Datum {
    measure_empty_writer(
        call,
        "BUFFERED",
        ["writer_init_empty", "writer_close_empty"],
    )
}

/// The empty DIRECT case isolates loadstatus creation and teardown inside
/// the same writer boundaries used for the populated case.
pub fn direct_writer_empty(call: Call) -> Datum {
    measure_empty_writer(
        call,
        "DIRECT",
        ["writer_direct_init_empty", "writer_direct_close_empty"],
    )
}

fn measure_empty_writer(call: Call, kind: &str, stages: [&str; 2]) -> Datum {
    let target: String = call.arg(0).expect("STRICT");
    let repeats: i32 = call.arg(1).expect("STRICT");
    assert!((1..=1000).contains(&repeats));
    call.init_materialized();

    let mut init_seconds = 0.0;
    let mut init_cgroup_cpu_seconds = 0.0;
    let mut init_backend_cpu_seconds = 0.0;
    let mut close_seconds = 0.0;
    let mut close_cgroup_cpu_seconds = 0.0;
    let mut close_backend_cpu_seconds = 0.0;
    for _ in 0..repeats {
        let writer = Writer::create(Some(kind));
        assert!(writer.param("OUTPUT", &target));
        assert!(writer.param("DUPLICATE_BADFILE", "/tmp/ppbl-writer-empty.bad"));

        let started = StageStamp::start();
        writer.init();
        let (seconds, cgroup_cpu, backend_cpu) = started.finish();
        init_seconds += seconds;
        init_cgroup_cpu_seconds += cgroup_cpu;
        init_backend_cpu_seconds += backend_cpu;

        let started = StageStamp::start();
        let result = writer.close(false);
        let (seconds, cgroup_cpu, backend_cpu) = started.finish();
        close_seconds += seconds;
        close_cgroup_cpu_seconds += cgroup_cpu;
        close_backend_cpu_seconds += backend_cpu;
        assert_eq!(result.num_dup_new, 0);
        assert_eq!(result.num_dup_old, 0);
    }

    for (stage, seconds, cgroup_cpu_seconds, backend_cpu_seconds) in [
        (
            stages[0],
            init_seconds,
            init_cgroup_cpu_seconds,
            init_backend_cpu_seconds,
        ),
        (
            stages[1],
            close_seconds,
            close_cgroup_cpu_seconds,
            close_backend_cpu_seconds,
        ),
    ] {
        call.put_values(
            &[
                text_datum(stage),
                seconds.into_datum().expect("float8"),
                cgroup_cpu_seconds.into_datum().expect("float8"),
                backend_cpu_seconds.into_datum().expect("float8"),
                Datum::from(repeats as i64),
            ],
            &[false; 5],
        );
    }
    Datum::from(0usize)
}

/// Captures the load-status record for a fixed table and counts.
pub fn loadstatus_bytes(call: Call) -> Datum {
    let relid: Oid = call.arg(0).expect("STRICT");
    let exist_cnt: i32 = call.arg(1).expect("STRICT");
    let create_cnt: i32 = call.arg(2).expect("STRICT");
    assert!(exist_cnt >= 0 && create_cnt >= 0);
    let rel = Rel::open_table(relid, ACCESS_SHARE_LOCK);
    let locator = rel.locator();
    rel.close(NO_LOCK);
    let mut status = crate::bl::LoadStatus::new(relid, locator, exist_cnt as u32);
    status.set_create_cnt(create_cnt as u32);
    bytea_datum(status.bytes())
}

/// Exercise target checks without the surrounding option parser.
pub fn verify_target(call: Call) -> Datum {
    let relid: Oid = call.arg(0).expect("STRICT");
    let max_dup_errors: i64 = call.arg(1).expect("STRICT");
    let rel = Rel::open_table(relid, ACCESS_SHARE_LOCK);
    crate::bl::verify_target(&rel, max_dup_errors);
    rel.close(NO_LOCK);
    Datum::from(0usize)
}

/// Exercise the TRUNCATE path, including command-counter advance.
pub fn truncate_table(call: Call) -> Datum {
    let relid: Oid = call.arg(0).expect("STRICT");
    crate::bl::truncate_table(relid);
    Datum::from(0usize)
}

/// Apply two writer options in order to compare duplicate-option errors.
pub fn writer_param(call: Call) -> Datum {
    let first_keyword: String = call.arg(0).expect("STRICT");
    let first_value: String = call.arg(1).expect("STRICT");
    let second_keyword: String = call.arg(2).expect("STRICT");
    let second_value: String = call.arg(3).expect("STRICT");
    let writer = Writer::create(Some("BUFFERED"));
    assert!(writer.param(&first_keyword, &first_value));
    assert!(writer.param(&second_keyword, &second_value));
    Datum::from(0usize)
}
