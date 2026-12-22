//! FILE Source and CSV Reader probes for the Rust implementation.

use std::fmt::Write;
use std::time::{Duration, Instant};

use pgrx::datum::IntoDatum;

use crate::bl::source::Source;
use crate::pg::os;
use crate::pg::relation::{Rel, ACCESS_SHARE_LOCK};
use crate::pg::srf::{text_datum, Call, Datum};
use crate::pg::tuple::Tuple;

fn append_tuple(output: &mut Vec<u8>, tuple: Tuple, rowtype: pgrx::pg_sys::Oid) {
    let image = tuple.image();
    // heap_form_tuple records this session's table row-type OID at bytes 8..12.
    // Independently created probe tables have different row-type OIDs.
    assert!(image.len() >= 12);
    assert_eq!(&image[8..12], &u32::from(rowtype).to_ne_bytes());
    output.extend_from_slice(&(image.len() as u32).to_le_bytes());
    output.extend_from_slice(&image[..8]);
    output.extend_from_slice(&[0; 4]);
    output.extend_from_slice(&image[12..]);
}

fn read_csv_once(
    relation: &Rel,
    path: &str,
    skip: i64,
    null_text: &str,
    force_not_null: bool,
    max_errors: i64,
    stage: &str,
) -> (Vec<u8>, Duration, f64) {
    let mut reader = crate::bl::reader::Reader::create(Some("CSV"));
    let rowtype = unsafe { (*relation.descr().raw()).tdtypeid };
    for (key, value) in [
        ("INPUT", path.to_owned()),
        ("SKIP", skip.to_string()),
        ("NULL", null_text.to_owned()),
        ("PARSE_ERRORS", max_errors.to_string()),
        ("PARSE_BADFILE", "/tmp/ppbl-unit-csv.bad".to_owned()),
    ]
    .into_iter()
    .chain(force_not_null.then_some(("FORCE_NOT_NULL", "name".to_owned())))
    {
        assert!(reader.param(key, &value));
    }
    let mut wall = Duration::ZERO;
    let mut cpu = 0.0;
    let start_cpu = os::cgroup_cpu_secs();
    let start_wall = Instant::now();
    reader.init();
    reader.checker_init(relation);
    reader.parser_init(path, relation.descr(), pgrx::pg_sys::Oid::INVALID);
    if stage == "init" {
        wall += start_wall.elapsed();
        cpu += os::cgroup_cpu_secs() - start_cpu;
    }
    let row_context =
        crate::pg::memory::Context::create(crate::pg::memory::Context::current(), c"unit csv row");
    let start_cpu = os::cgroup_cpu_secs();
    let start_wall = Instant::now();
    let mut output = Vec::new();
    let mut rows = 0u64;
    loop {
        let _switched = row_context.switch_to();
        let Some(tuple) = reader.next() else {
            break;
        };
        append_tuple(&mut output, tuple, rowtype);
        rows += 1;
        drop(_switched);
        row_context.reset();
    }
    if stage == "next" {
        wall += start_wall.elapsed();
        cpu += os::cgroup_cpu_secs() - start_cpu;
    }
    row_context.delete();
    let start_cpu = os::cgroup_cpu_secs();
    let start_wall = Instant::now();
    let skipped = reader.close(false);
    if stage == "close" {
        wall += start_wall.elapsed();
        cpu += os::cgroup_cpu_secs() - start_cpu;
    }
    output.extend_from_slice(&rows.to_le_bytes());
    output.extend_from_slice(&skipped.to_le_bytes());
    (output, wall, cpu)
}

/// CSV reader probe: tuple images and skip count in read order.
pub fn csv_reader(call: Call) -> Datum {
    let relid = call.arg::<i32>(0).expect("relid required");
    let path = call.arg::<String>(1).expect("path required");
    let skip = call.arg::<i64>(2).expect("skip required");
    let null_text = call.arg::<String>(3).expect("NULL text required");
    let force_not_null = call.arg::<bool>(4).expect("force flag required");
    let max_errors = call.arg::<i64>(5).expect("error limit required");
    let repeats = call.arg::<i32>(6).expect("repeats required");
    let stage = call.arg::<String>(7).expect("stage required");
    assert!(relid > 0 && repeats > 0 && matches!(stage.as_str(), "init" | "next" | "close"));
    let relation = Rel::open_table(pgrx::pg_sys::Oid::from(relid as u32), ACCESS_SHARE_LOCK);
    let mut output = Vec::new();
    let mut wall = Duration::ZERO;
    let mut cpu = 0.0;
    for _ in 0..repeats {
        let (bytes, elapsed, usage) = read_csv_once(
            &relation,
            &path,
            skip,
            &null_text,
            force_not_null,
            max_errors,
            &stage,
        );
        output = bytes;
        wall += elapsed;
        cpu += usage;
    }
    let mut hex = String::with_capacity(output.len() * 2);
    for byte in output {
        write!(hex, "{byte:02x}").unwrap();
    }
    call.init_materialized();
    call.put_values(
        &[
            text_datum(&hex),
            wall.as_secs_f64().into_datum().unwrap(),
            cpu.into_datum().unwrap(),
            text_datum("ok"),
        ],
        &[false; 4],
    );
    Datum::from(0usize)
}

fn encoded_reads(path: &str, desc: crate::pg::tuple::TupDesc, read_size: usize) -> Vec<u8> {
    let mut source = Source::create(path, desc);
    let mut buffer = vec![0; read_size];
    let mut output = Vec::new();
    loop {
        let n = source.read(&mut buffer);
        output.extend_from_slice(&(n as u32).to_le_bytes());
        output.extend_from_slice(&buffer[..n]);
        if n == 0 {
            break;
        }
    }
    source.close();
    output.push(0xcc); // explicit successful close marker
    output
}

/// stage is create, read or close; identical input and output in both builds.
pub fn file_source(call: Call) -> Datum {
    let relid = call.arg::<i32>(0).expect("relid required");
    let path = call.arg::<String>(1).expect("path required");
    let read_size = call.arg::<i32>(2).expect("read size required");
    let repeats = call.arg::<i32>(3).expect("repeats required");
    let stage = call.arg::<String>(4).expect("stage required");
    assert!(relid > 0 && read_size > 0 && repeats > 0);
    assert!(matches!(stage.as_str(), "create" | "read" | "close"));
    let relation = Rel::open_table(pgrx::pg_sys::Oid::from(relid as u32), ACCESS_SHARE_LOCK);
    let desc = relation.descr();

    // Fixture decoding and output construction stay outside the timed section.
    let output = encoded_reads(&path, desc, read_size as usize);
    let mut scratch = vec![0; read_size as usize];
    let mut wall = Duration::ZERO;
    let mut cpu = 0.0;
    for _ in 0..repeats {
        let (mut source, start_wall, start_cpu);
        if stage == "create" {
            start_cpu = os::cgroup_cpu_secs();
            start_wall = Instant::now();
            source = Source::create(&path, desc);
            wall += start_wall.elapsed();
            cpu += os::cgroup_cpu_secs() - start_cpu;
        } else {
            source = Source::create(&path, desc);
        }
        if stage == "read" {
            let cpu_start = os::cgroup_cpu_secs();
            let wall_start = Instant::now();
            loop {
                if source.read(&mut scratch) == 0 {
                    break;
                }
            }
            wall += wall_start.elapsed();
            cpu += os::cgroup_cpu_secs() - cpu_start;
        }
        if stage == "close" {
            let cpu_start = os::cgroup_cpu_secs();
            let wall_start = Instant::now();
            source.close();
            wall += wall_start.elapsed();
            cpu += os::cgroup_cpu_secs() - cpu_start;
        } else {
            source.close();
        }
    }
    let mut hex = String::with_capacity(output.len() * 2);
    for byte in output {
        write!(hex, "{byte:02x}").unwrap();
    }
    call.init_materialized();
    call.put_values(
        &[
            text_datum(&hex),
            wall.as_secs_f64().into_datum().unwrap(),
            cpu.into_datum().unwrap(),
            text_datum("ok"),
        ],
        &[false; 4],
    );
    Datum::from(0usize)
}
