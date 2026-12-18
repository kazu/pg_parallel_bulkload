//! Matched input-path benchmark, installed in isolated probe builds only.
//! Both variants finish at the same CSV fields, before type conversion.
use std::hash::{DefaultHasher, Hash, Hasher};
use std::mem::size_of;
use std::time::Instant;

use crate::input_path_adapter as adapter;
use crate::pg::{bgworker::WorkerContext, os, srf::{self, Call, Datum}};
use crate::shm::{self, Pod, Region};
use crate::worker_pool::{Pool, LIBRARY};
use pgrx::IntoDatum;
use ppbl_ring::csv::{Cursor, Format};
use ppbl_ring::input_path_metrics::{Scope, Session};

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Header {
    pub path: [u8; 1024],
    pub workers: usize,
    pub frames: usize,
    pub per_frame: u64,
    pub affinity: bool,
    pub verify: bool,
    pub launch_ns: u64,
}
// SAFETY: plain integers/bytes/bools, all-zero valid; set before launch.
unsafe impl Pod for Header {}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Report {
    pub rows: u64,
    pub fields: u64,
    pub bytes: u64,
    pub frames: u64,
    pub digest: u64,
}
// SAFETY: integers only, one writer per worker, read after Pool::wait_done.
unsafe impl Pod for Report {}

const REPORTS: usize = size_of::<Header>().next_multiple_of(8);

pub fn format() -> Format {
    Format { delim: b',', quote: b'"', escape: b'"', null: Vec::new(), tbl: false }
}

/// The only sink in both timed paths: materialized field offsets, consumed
/// through black_box. The expensive content digest runs in separate verify
/// calls, never in a timed throughput comparison.
#[allow(clippy::too_many_arguments)]
pub fn scan(fmt: &Format, first_record: u64, buf: &mut [u8], len: usize, mut ends: impl Iterator<Item = usize>, verify: bool, out: &mut Report, fields: &mut Vec<ppbl_ring::csv::Field>) {
    let _scope = Scope::new("fields_receive");
    let mut pos = 0;
    let mut record = 0;
    while pos < len {
        let start = pos;
        fields.clear();
        let n = {
            let mut cursor = Cursor::new(buf, len, fmt);
            cursor.pos = pos;
            let n = adapter::next(&mut cursor, ends.next(), fields)
                .expect("valid benchmark CSV").expect("record before frame end");
            pos = cursor.pos;
            n
        };
        assert_eq!(n, fields.len());
        std::hint::black_box(fields.as_slice());
        if verify {
            let mut digest = DefaultHasher::new();
            (first_record + record).hash(&mut digest);
            for field in fields.iter() { field.map(|offset| offset - start).hash(&mut digest); }
            buf[start..pos].hash(&mut digest);
            out.digest = out.digest.wrapping_add(digest.finish());
        }
        out.rows += 1;
        out.fields += n as u64;
        record += 1;
    }
    assert!(ends.next().is_none());
    out.bytes += len as u64;
}

pub fn pin(worker: usize, enabled: bool) {
    if enabled {
        let allowed = os::CpuSet::current().expect("allowed CPU set");
        let cpu = allowed.nth(worker % allowed.count()).expect("worker CPU");
        os::pin_to(cpu).expect("worker affinity");
    }
}

pub fn worker(ctx: &mut WorkerContext) {
    let _session = Session::new();
    let id = ctx.worker_number as usize;
    let region = ctx.extra();
    let header = *shm::view::<Header>(region.sub(0, REPORTS).bytes());
    pin(id, header.affinity);
    ppbl_ring::input_path_metrics::worker_started(header.launch_ns);
    let result = adapter::worker(&header, id);
    *report(region, id) = result;
}

fn report(region: Region, id: usize) -> &'static mut Report {
    shm::view_mut(region.sub(REPORTS + id * size_of::<Report>(), size_of::<Report>()).bytes_mut())
}

fn cpu_seconds() -> f64 {
    let stat = std::fs::read_to_string("/sys/fs/cgroup/cpu.stat").expect("cgroup CPU accounting");
    let usage = stat.lines().find_map(|line| line.strip_prefix("usage_usec "))
        .expect("cgroup usage_usec").parse::<u64>().expect("CPU microseconds");
    usage as f64 / 1e6
}

struct Mark { time: Instant, cpu: f64 }
impl Mark {
    fn now() -> Self { Self { cpu: cpu_seconds(), time: Instant::now() } }
}

pub fn run(call: Call) -> Datum {
    let _session = Session::new();
    // Keep thread owners outside the PostgreSQL longjmp boundary, just as
    // the production load does; terminate workers before unmapping slots.
    let mut source = None;
    let mut pool = None;
    let allowed = os::CpuSet::current();
    let result = crate::pg::pgtry::try_pg(|| inner(call, &mut source, &mut pool));
    if let Some(pool) = pool { pool.stop(); }
    drop(source);
    if let Some(allowed) = allowed { allowed.restore().expect("restore leader affinity"); }
    match result { Ok(value) => value, Err(caught) => caught.rethrow() }
}

fn inner(call: Call, owner: &mut Option<adapter::Source>, pool: &mut Option<Pool>) -> Datum {
    let path: String = call.arg(0).expect("STRICT path");
    let workers: i32 = call.arg(1).expect("STRICT workers");
    let affinity: bool = call.arg(2).expect("STRICT affinity");
    let verify: bool = call.arg(3).expect("STRICT verify");
    assert!((1..=16).contains(&workers));
    assert!(path.len() < 1024 && !path.as_bytes().contains(&0));
    let workers = workers as usize;
    call.init_materialized();
    let began = Mark::now();
    *owner = Some(adapter::Source::open(&path));
    let source = owner.as_mut().unwrap();
    let mut header = Header {
        path: [0; 1024], workers, frames: source.frames(), per_frame: source.per_frame(),
        affinity, verify, launch_ns: 0,
    };
    assert!(header.frames > 0 && header.per_frame > 0, "nonempty record input");
    header.path[..path.len()].copy_from_slice(path.as_bytes());
    // Common boundary: seek table and regular-frame record count available.
    // New's retained frame0 is an implementation benefit, not an untimed read.
    let catalog = Mark::now();
    let preparation = Scope::new("preparation");
    let expected = source.prepare(&mut header);
    drop(preparation);
    let mut total = Report::default();
    if workers == 1 {
        let startup = Scope::new("worker_start");
        pin(0, affinity);
        drop(startup);
        total = source.consume(&header);
    } else {
        let startup = Scope::new("worker_start");
        *pool = Some(Pool::create(workers, LIBRARY, "InputPathWorker", REPORTS + workers * size_of::<Report>()));
        let p = pool.as_mut().unwrap();
        let region = p.extra();
        header.launch_ns = ppbl_ring::input_path_metrics::monotonic_ns();
        *shm::view_mut::<Header>(region.sub(0, REPORTS).bytes_mut()) = header;
        shm::zeroed_slice::<Report>(region.sub(REPORTS, workers * size_of::<Report>()).bytes_mut(), workers);
        p.launch();
        drop(startup);
        p.wait_done();
        for id in 0..workers {
            let r = report(region, id);
            total.rows += r.rows;
            total.fields += r.fields;
            total.bytes += r.bytes;
            total.frames += r.frames;
            total.digest = total.digest.wrapping_add(r.digest);
        }
    }
    let done = Mark::now();
    assert_eq!(total.rows, expected, "all records consumed exactly once");
    assert_eq!(total.frames, header.frames as u64, "all assigned frames consumed");
    for (stage, from, to) in [("catalog", &began, &catalog), ("input_to_fields", &catalog, &done), ("total", &began, &done)] {
        let seconds = (to.time - from.time).as_secs_f64();
        let cpu = to.cpu - from.cpu;
        call.put_values(&[
            srf::text_datum(stage), seconds.into_datum().unwrap(), cpu.into_datum().unwrap(),
            (100.0 * cpu / seconds).into_datum().unwrap(), Datum::from(total.rows as i64),
            Datum::from(total.fields as i64), Datum::from(total.bytes as i64), Datum::from(total.frames as i64),
            srf::text_datum(&format!("{:016x}", total.digest)),
        ], &[false; 9]);
    }
    Datum::from(0usize)
}
