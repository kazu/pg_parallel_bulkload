//! Rust multi-process writer stage measurements.

use std::time::Instant;

use pgrx::IntoDatum;

use crate::bl::logger;
use crate::bl::{ParallelWriter, Writer};
use crate::pg::os;
use crate::pg::relation::{Rel, ACCESS_SHARE_LOCK, NO_LOCK};
use crate::pg::srf::{text_datum, Call, Datum};
use crate::pg::xact::Oid;

fn backend_cpu_secs() -> f64 {
    let mut stamp = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    assert_eq!(
        unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut stamp) },
        0,
        "clock_gettime(CLOCK_PROCESS_CPUTIME_ID) failed"
    );
    stamp.tv_sec as f64 + stamp.tv_nsec as f64 * 1e-9
}

/// The old library benchmark uses these same init/insert/close boundaries.
pub fn parallel_buffered_writer(call: Call) -> Datum {
    let source: Oid = call.arg(0).expect("STRICT");
    let target: String = call.arg(1).expect("STRICT");
    call.init_materialized();

    let source = Rel::open_table(source, ACCESS_SHARE_LOCK);
    let tuples = source.copy_heap_tuples();
    source.close(NO_LOCK);

    let writer = Writer::create(Some("BUFFERED"));
    assert!(writer.param("OUTPUT", &target));
    assert!(writer.param("DUPLICATE_BADFILE", "/tmp/ppbl-queue-probe.bad"));
    writer.set_multi_process(true);
    let logfile = "/tmp/ppbl-queue-probe.log";
    logger::create(logfile, false, false);

    let init_cpu = os::cgroup_cpu_secs();
    let init_backend_cpu = backend_cpu_secs();
    let init_start = Instant::now();
    let mut parallel = ParallelWriter::init(&writer.settings(), logfile);
    let init_secs = init_start.elapsed().as_secs_f64();
    let init_cpu = os::cgroup_cpu_secs() - init_cpu;
    let init_backend_cpu = backend_cpu_secs() - init_backend_cpu;

    let insert_cpu = os::cgroup_cpu_secs();
    let insert_backend_cpu = backend_cpu_secs();
    let insert_start = Instant::now();
    for &tuple in &tuples {
        parallel.insert(tuple);
    }
    let insert_secs = insert_start.elapsed().as_secs_f64();
    let insert_cpu = os::cgroup_cpu_secs() - insert_cpu;
    let insert_backend_cpu = backend_cpu_secs() - insert_backend_cpu;

    let close_cpu = os::cgroup_cpu_secs();
    let close_backend_cpu = backend_cpu_secs();
    let close_start = Instant::now();
    let (_, result) = parallel.close();
    let close_secs = close_start.elapsed().as_secs_f64();
    let close_cpu = os::cgroup_cpu_secs() - close_cpu;
    let close_backend_cpu = backend_cpu_secs() - close_backend_cpu;
    logger::close();

    for (stage, seconds, cpu_seconds, backend_cpu_seconds) in [
        ("queue_init", init_secs, init_cpu, init_backend_cpu),
        ("queue_insert", insert_secs, insert_cpu, insert_backend_cpu),
        ("queue_close", close_secs, close_cpu, close_backend_cpu),
    ] {
        call.put_values(
            &[
                text_datum(stage),
                seconds.into_datum().expect("float8"),
                cpu_seconds.into_datum().expect("float8"),
                Datum::from(result.num_dup_new),
                Datum::from(result.num_dup_old),
                backend_cpu_seconds.into_datum().expect("float8"),
            ],
            &[false; 6],
        );
    }
    Datum::from(0usize)
}
