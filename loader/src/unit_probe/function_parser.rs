//! Component probe for the FUNCTION input parser.

use std::ffi::CStr;
use std::fmt::Write;
use std::time::Instant;

use pgrx::{pg_sys, IntoDatum};

use crate::pg::os::cgroup_cpu_secs;
use crate::pg::pgtry::{try_pg, Caught};
use crate::pg::relation::{Rel, ACCESS_SHARE_LOCK, NO_LOCK};
use crate::pg::srf::{self, Call, Datum};
use crate::pg::tuple::{TupDesc, Tuple};

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(out, "{byte:02x}").unwrap();
    }
    out
}

fn error_bytes(caught: &Caught) -> Vec<u8> {
    let code = caught.sqlerrcode() as i32;
    let mut result = Vec::with_capacity(6 + caught.message().map_or(0, <[u8]>::len));
    for i in 0..5 {
        result.push((((code >> (i * 6)) & 0x3f) as u8) + b'0');
    }
    result.push(b':');
    if let Some(message) = caught.message() {
        result.extend_from_slice(message);
    }
    result
}

fn emit(call: Call, stage: &str, status: &str, output: &[u8], seconds: f64, cpu: f64) {
    call.put_values(
        &[
            srf::text_datum(stage),
            srf::text_datum(&hex(output)),
            seconds.into_datum().expect("float8"),
            cpu.into_datum().expect("float8"),
            srf::text_datum(status),
        ],
        &[false; 5],
    );
}

fn measure<T>(f: impl FnOnce() -> T) -> (Result<T, Caught>, f64, f64) {
    let cpu = cgroup_cpu_secs();
    let wall = Instant::now();
    let result = try_pg(f);
    (
        result,
        wall.elapsed().as_secs_f64(),
        cgroup_cpu_secs() - cpu,
    )
}

/// A stable semantic fingerprint, calculated in the same read interval for both parsers.
fn fingerprint(desc: TupDesc, next: &mut impl FnMut() -> Option<Tuple>) -> Vec<u8> {
    assert_eq!(desc.natts(), 2, "FUNCTION fixture needs id and label");
    let mut count = 0u64;
    let mut id_sum = 0i64;
    let mut label_hash = 0xcbf29ce484222325u64;
    let mut values = [Datum::from(0usize); 2];
    let mut nulls = [false; 2];
    let mut output_oid = pg_sys::Oid::INVALID;
    let mut is_varlena = false;
    // SAFETY: the second column is a live PostgreSQL text attribute.
    unsafe { pg_sys::getTypeOutputInfo(desc.attr(1).atttypid, &mut output_oid, &mut is_varlena) };
    while let Some(tuple) = next() {
        tuple.deform(desc, &mut values, &mut nulls);
        assert!(!nulls[0], "id must not be NULL");
        // SAFETY: the first fixture column is int4.
        id_sum += unsafe { pg_sys::DatumGetInt32(values[0]) } as i64;
        if nulls[1] {
            label_hash ^= 0xff;
            label_hash = label_hash.wrapping_mul(0x100000001b3);
        } else {
            // SAFETY: the second column is text and the output function returns
            // a NUL terminated string in the current PostgreSQL memory context.
            let label = unsafe {
                CStr::from_ptr(pg_sys::OidOutputFunctionCall(output_oid, values[1])).to_bytes()
            };
            for &byte in label {
                label_hash ^= byte as u64;
                label_hash = label_hash.wrapping_mul(0x100000001b3);
            }
        }
        count += 1;
    }
    format!("{count}:{id_sum}:{label_hash:016x}").into_bytes()
}

/// Five-column materialized SRF: stage, output_hex, wall, CPU, and status.
pub fn function_parser(call: Call) -> Datum {
    use crate::bl::special::FunctionSource;
    use crate::pg::error;
    use pgrx::PgSqlErrorCode;

    let relid: pg_sys::Oid = call.arg(0).expect("regclass required");
    let function: String = call.arg(1).expect("function required");
    let input: String = call.arg(2).expect("input required");
    let encoding: String = call.arg(3).expect("encoding required");
    let repetitions: i32 = call.arg(4).expect("repetitions required");
    assert!(repetitions > 0);
    call.init_materialized();

    let rel = Rel::open_table(relid, ACCESS_SHARE_LOCK);
    let desc = rel.descr();
    let infile = if input.is_empty() { &function } else { &input };
    let mut init_time = (0.0, 0.0);
    let mut read_time = (0.0, 0.0);
    let mut term_time = (0.0, 0.0);
    let mut expected = Vec::new();
    for iteration in 0..repetitions {
        let (opened, seconds, cpu) = measure(|| {
            if infile.eq_ignore_ascii_case("stdin") {
                error::raise(
                    PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                    "cannot load from STDIN in the case of \"TYPE = FUNCTION\"",
                );
            }
            if !encoding.is_empty() {
                error::raise(
                    PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
                    "does not support parameter \"ENCODING\" in \"TYPE = FUNCTION\"",
                );
            }
            FunctionSource::open(infile, desc, call.collation())
        });
        let mut source = match opened {
            Ok(source) => {
                init_time.0 += seconds;
                init_time.1 += cpu;
                source
            }
            Err(caught) => {
                let output = error_bytes(&caught);
                caught.flush();
                emit(call, "function_init", "error", &output, seconds, cpu);
                rel.close(NO_LOCK);
                return Datum::from(0usize);
            }
        };

        let (read, seconds, cpu) = measure(|| fingerprint(desc, &mut || unsafe { source.next() }));
        match read {
            Ok(output) => {
                read_time.0 += seconds;
                read_time.1 += cpu;
                if iteration == 0 {
                    expected = output;
                } else {
                    assert_eq!(expected, output);
                }
            }
            Err(caught) => {
                let output = error_bytes(&caught);
                caught.flush();
                emit(call, "function_read", "error", &output, seconds, cpu);
                rel.close(NO_LOCK);
                return Datum::from(0usize);
            }
        }

        let (closed, seconds, cpu) = measure(|| source.close());
        match closed {
            Ok(()) => {
                term_time.0 += seconds;
                term_time.1 += cpu;
            }
            Err(caught) => {
                let output = error_bytes(&caught);
                caught.flush();
                emit(call, "function_term", "error", &output, seconds, cpu);
            }
        }
    }
    let cycles = repetitions.to_string();
    expected.extend_from_slice(format!(":cycles={cycles}").as_bytes());
    emit(
        call,
        "function_init",
        "ok",
        format!("ready:{cycles}").as_bytes(),
        init_time.0,
        init_time.1,
    );
    emit(
        call,
        "function_read",
        "ok",
        &expected,
        read_time.0,
        read_time.1,
    );
    emit(
        call,
        "function_term",
        "ok",
        format!("closed:{cycles}").as_bytes(),
        term_time.0,
        term_time.1,
    );
    rel.close(NO_LOCK);
    Datum::from(0usize)
}
