//! Measure the Rust tuple formatter on one heap row.

use pgrx::IntoDatum;
use std::fmt::Write;
use std::time::Instant;

use crate::pg::os;
use crate::pg::relation::{Rel, ACCESS_SHARE_LOCK, NO_LOCK};
use crate::pg::srf::{text_datum, Call, Datum};
use crate::pg::tuple::{TupDesc, Tuple};
use crate::pg::xact::Oid;

fn format_tuple(tuple: Tuple, desc: TupDesc) -> String {
    tuple.format_bulkload_record(desc)
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(&mut out, "{byte:02x}").expect("writing to String");
    }
    out
}

pub fn tuple_to_cstring(call: Call) -> Datum {
    let source: Oid = call.arg(0).expect("STRICT");
    let iterations: i32 = call.arg(1).expect("STRICT");
    assert!(iterations > 0);
    call.init_materialized();

    let source = Rel::open_table(source, ACCESS_SHARE_LOCK);
    let desc = source.descr();
    let tuples = source.copy_heap_tuples();
    assert_eq!(tuples.len(), 1, "the formatter probe takes one source row");
    let tuple = tuples[0];

    let cpu = os::cgroup_cpu_secs();
    let start = Instant::now();
    let mut output = String::new();
    for _ in 0..iterations {
        output = format_tuple(tuple, desc);
    }
    let seconds = start.elapsed().as_secs_f64();
    let cpu_seconds = os::cgroup_cpu_secs() - cpu;
    source.close(NO_LOCK);

    let output_hex = hex(output.as_bytes());
    call.put_values(
        &[
            text_datum(&output_hex),
            seconds.into_datum().expect("float8"),
            cpu_seconds.into_datum().expect("float8"),
            text_datum("ok"),
        ],
        &[false; 4],
    );
    Datum::from(0usize)
}
