//! BINARY writer intervals for the Rust implementation.

use crate::bl::binary_sink::BinarySink;
use crate::pg::os;
use crate::pg::srf::{text_datum, Call, Datum};
use crate::pg::tuple::{TupDesc, Tuple};
use pgrx::{pg_sys, IntoDatum};
use std::ffi::CString;
use std::time::Instant;

/// Measures WriterInit, WriterInsert and WriterClose with the same tuples.
pub fn binary_writer(call: Call) -> Datum {
    let output: String = call.arg(0).expect("STRICT");
    let rows: i32 = call.arg(1).expect("STRICT");
    assert!((1..=500_000).contains(&rows));
    call.init_materialized();

    let desc = TupDesc::of_types(&[pg_sys::INT4OID, pg_sys::CSTRINGOID]);
    let labels: Vec<CString> = (0..rows)
        .map(|i| CString::new(format!("item-{i}")).expect("no NUL"))
        .collect();
    let tuples: Vec<Tuple> = labels
        .iter()
        .enumerate()
        .map(|(i, label)| {
            Tuple::form(
                desc,
                &[Datum::from(i + 1), Datum::from(label.as_ptr() as usize)],
                &[false, false],
            )
        })
        .collect();

    let mut writer = BinarySink::new();
    assert!(writer.param("OUTPUT", &output));
    assert!(writer.param("OUT_COL", "INTEGER"));
    assert!(writer.param("OUT_COL", "CHAR(16)"));

    let started_cpu = os::cgroup_cpu_secs();
    let started = Instant::now();
    writer.init();
    let init_seconds = started.elapsed().as_secs_f64();
    let init_cpu = os::cgroup_cpu_secs() - started_cpu;

    let started_cpu = os::cgroup_cpu_secs();
    let started = Instant::now();
    for (i, &tuple) in tuples.iter().enumerate() {
        writer.insert(tuple);
        writer.set_count(i as i64 + 1);
    }
    let insert_seconds = started.elapsed().as_secs_f64();
    let insert_cpu = os::cgroup_cpu_secs() - started_cpu;

    let started_cpu = os::cgroup_cpu_secs();
    let started = Instant::now();
    let result = writer.close(false);
    let close_seconds = started.elapsed().as_secs_f64();
    let close_cpu = os::cgroup_cpu_secs() - started_cpu;

    for (stage, seconds, cpu_seconds) in [
        ("binary_init", init_seconds, init_cpu),
        ("binary_insert", insert_seconds, insert_cpu),
        ("binary_close", close_seconds, close_cpu),
    ] {
        call.put_values(
            &[
                text_datum(stage),
                seconds.into_datum().expect("float8"),
                cpu_seconds.into_datum().expect("float8"),
                Datum::from(result.num_dup_new),
                Datum::from(result.num_dup_old),
            ],
            &[false; 5],
        );
    }
    Datum::from(0usize)
}
