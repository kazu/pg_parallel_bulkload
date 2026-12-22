//! Same conversion probes as the PG18 lib oracle, using the Rust replacement.

use std::ffi::{CStr, CString};
use std::time::Instant;

use pgrx::{pg_sys, IntoDatum};

use crate::bl::convert::{self as bl, Checker, Filter, Former};
use crate::pg::os::cgroup_cpu_secs;
use crate::pg::pgtry::try_pg;
use crate::pg::relation::{Rel, ACCESS_SHARE_LOCK, NO_LOCK};
use crate::pg::srf::{self, Call, Datum};
use crate::pg::tuple::Tuple;

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(DIGITS[(b >> 4) as usize] as char);
        out.push(DIGITS[(b & 15) as usize] as char);
    }
    out
}

fn emit_result(call: Call, status: &str, output: &[u8], seconds: f64, cpu_seconds: f64) {
    call.put_values(
        &[
            srf::text_datum(&hex(output)),
            seconds.into_datum().expect("float8"),
            cpu_seconds.into_datum().expect("float8"),
            srf::text_datum(status),
        ],
        &[false; 4],
    );
}

fn error_bytes(caught: &crate::pg::pgtry::Caught, parsing_field: Option<i32>) -> Vec<u8> {
    let code = caught.sqlerrcode() as i32;
    let mut output = parsing_field.map_or_else(Vec::new, |field| format!("{field}:").into_bytes());
    for i in 0..5 {
        output.push((((code >> (i * 6)) & 0x3f) as u8) + b'0');
    }
    output.push(b':');
    if let Some(message) = caught.message() {
        output.extend_from_slice(message);
    }
    output
}

pub fn former_value(call: Call) -> Datum {
    let relid: pg_sys::Oid = call.arg(0).expect("STRICT regclass");
    let field: String = call.arg(1).expect("STRICT text");
    let encoding: i32 = call.arg(2).expect("STRICT encoding");
    let repetitions: i32 = call.arg(3).expect("STRICT repetitions");
    assert!(repetitions > 0);
    let field = CString::new(field).expect("text contains no NUL");

    call.init_materialized();
    let rel = Rel::open_table(relid, ACCESS_SHARE_LOCK);
    let desc = rel.descr();
    assert_eq!(desc.natts(), 1, "former_value requires one column");
    let mut filter = Filter::none();
    let mut former = Former::init(&mut filter, desc);
    let mut checker = Checker::init(encoding, false, &rel, None);

    let cpu_before = cgroup_cpu_secs();
    let began = Instant::now();
    let result = try_pg(|| {
        let mut value = Datum::from(0usize);
        for _ in 0..repetitions {
            value = former.value_of_cstr(&mut checker, &field, 0);
        }
        value
    });
    let seconds = began.elapsed().as_secs_f64();
    let cpu_seconds = cgroup_cpu_secs() - cpu_before;

    let (status, output) = match result {
        Ok(value) => {
            let type_oid = desc.attr(0).atttypid;
            let mut output_oid = pg_sys::Oid::INVALID;
            let mut is_varlena = false;
            // SAFETY: the input function returned a Datum of this column type.
            let output = unsafe {
                pg_sys::getTypeOutputInfo(type_oid, &mut output_oid, &mut is_varlena);
                CStr::from_ptr(pg_sys::OidOutputFunctionCall(output_oid, value))
                    .to_bytes()
                    .to_vec()
            };
            ("ok", output)
        }
        Err(caught) => {
            let output = error_bytes(&caught, None);
            caught.flush();
            ("error", output)
        }
    };
    checker.term();
    former.term();
    filter.term();
    rel.close(NO_LOCK);
    emit_result(call, status, &output, seconds, cpu_seconds);
    Datum::from(0usize)
}

pub fn checker_constraints(call: Call) -> Datum {
    let relid: pg_sys::Oid = call.arg(0).expect("regclass");
    let value: Option<i32> = call.arg(1);
    let check_constraints: bool = call.arg(2).expect("check_constraints");
    let repetitions: i32 = call.arg(3).expect("repetitions");
    assert!(repetitions > 0);
    call.init_materialized();

    let rel = Rel::open_table(relid, ACCESS_SHARE_LOCK);
    let desc = rel.descr();
    assert_eq!(desc.natts(), 1, "checker_constraints requires one column");
    let tuple = Tuple::form(
        desc,
        &[Datum::from(value.unwrap_or_default())],
        &[value.is_none()],
    );
    let mut checker = Checker::init(-1, check_constraints, &rel, None);
    let mut parsing_field = 7;
    let cpu_before = cgroup_cpu_secs();
    let began = Instant::now();
    let result = try_pg(|| {
        let mut checked = tuple;
        for _ in 0..repetitions {
            checked = checker.constraints(tuple, &mut parsing_field);
        }
        checked
    });
    let seconds = began.elapsed().as_secs_f64();
    let cpu_seconds = cgroup_cpu_secs() - cpu_before;

    let (status, output) = match result {
        Ok(checked) => {
            assert_eq!(checked.raw(), tuple.raw(), "checker changed tuple pointer");
            ("ok", format!("{parsing_field}:{value:?}").into_bytes())
        }
        Err(caught) => {
            let output = error_bytes(&caught, Some(parsing_field));
            caught.flush();
            ("error", output)
        }
    };
    checker.term();
    tuple.free();
    rel.close(NO_LOCK);
    emit_result(call, status, &output, seconds, cpu_seconds);
    Datum::from(0usize)
}

pub fn filter_tuple(call: Call) -> Datum {
    let relid: pg_sys::Oid = call.arg(0).expect("regclass");
    let name: String = call.arg(1).expect("filter function");
    let value: Option<i32> = call.arg(2);
    let repetitions: i32 = call.arg(3).expect("repetitions");
    assert!(repetitions > 0);
    call.init_materialized();

    let rel = Rel::open_table(relid, ACCESS_SHARE_LOCK);
    let desc = rel.descr();
    assert_eq!(desc.natts(), 1, "filter_tuple requires one target column");
    let mut filter = Filter::named(&name);
    filter.init(desc, pg_sys::DEFAULT_COLLATION_OID);
    let mut former = Former::init(&mut filter, desc);
    assert!(
        filter.nargs() <= 2,
        "probe supports at most two filter arguments"
    );
    if filter.nargs() > 0 {
        former.set_value(0, Datum::from(value.unwrap_or_default()), value.is_none());
    }
    let minfields = former.minfields();
    for i in 1..filter.nargs() {
        assert!(i >= minfields, "probe requires DEFAULT for second argument");
        let (arg, isnull) = filter.default_arg(i - minfields);
        former.set_value(i, arg, isnull);
    }

    let mut parsing_field = 7;
    let cpu_before = cgroup_cpu_secs();
    let began = Instant::now();
    let result = try_pg(|| {
        let mut tuple = None;
        for _ in 0..repetitions {
            tuple = Some(filter.tuple(&mut former, &mut parsing_field));
        }
        tuple.expect("repetitions positive")
    });
    let seconds = began.elapsed().as_secs_f64();
    let cpu_seconds = cgroup_cpu_secs() - cpu_before;

    let (status, output) = match result {
        Ok(tuple) => {
            let mut values = [Datum::from(0usize)];
            let mut isnull = [true];
            tuple.deform(desc, &mut values, &mut isnull);
            let value = if isnull[0] {
                "NULL".to_string()
            } else {
                // SAFETY: all FILTER fixtures return int4.
                unsafe { pg_sys::DatumGetInt32(values[0]) }.to_string()
            };
            ("ok", format!("{parsing_field}:{value}").into_bytes())
        }
        Err(caught) => {
            let output = error_bytes(&caught, Some(parsing_field));
            caught.flush();
            ("error", output)
        }
    };
    former.term();
    filter.term();
    rel.close(NO_LOCK);
    emit_result(call, status, &output, seconds, cpu_seconds);
    Datum::from(0usize)
}

pub fn tupledesc_match(call: Call) -> Datum {
    let target_oid: pg_sys::Oid = call.arg(0).expect("target regclass");
    let source_oid: pg_sys::Oid = call.arg(1).expect("source regclass");
    call.init_materialized();
    let target = Rel::open_table(target_oid, ACCESS_SHARE_LOCK);
    let source = Rel::open_table(source_oid, ACCESS_SHARE_LOCK);
    let cpu_before = cgroup_cpu_secs();
    let began = Instant::now();
    let result = try_pg(|| bl::tupledesc_match(target.descr(), source.descr()));
    let seconds = began.elapsed().as_secs_f64();
    let cpu_seconds = cgroup_cpu_secs() - cpu_before;
    let (status, output) = match result {
        Ok(matched) => ("ok", matched.to_string().into_bytes()),
        Err(caught) => {
            let output = error_bytes(&caught, None);
            caught.flush();
            ("error", output)
        }
    };
    source.close(NO_LOCK);
    target.close(NO_LOCK);
    emit_result(call, status, &output, seconds, cpu_seconds);
    Datum::from(0usize)
}

/// Records the Rust FILTER resolution/ACL result under the SQL caller role.
pub fn filter_init_acl(call: Call) -> Datum {
    let relid: pg_sys::Oid = call.arg(0).expect("target regclass");
    let name: String = call.arg(1).expect("filter signature");
    call.init_materialized();

    let rel = Rel::open_table(relid, ACCESS_SHARE_LOCK);
    let mut filter = Filter::named(&name);
    let cpu_before = cgroup_cpu_secs();
    let began = Instant::now();
    let result = try_pg(|| filter.init(rel.descr(), pg_sys::DEFAULT_COLLATION_OID));
    let seconds = began.elapsed().as_secs_f64();
    let cpu_seconds = cgroup_cpu_secs() - cpu_before;
    let (status, output) = match result {
        Ok(_) => ("ok", b"ok".to_vec()),
        Err(caught) => {
            let output = error_bytes(&caught, None);
            caught.flush();
            ("error", output)
        }
    };
    filter.term();
    rel.close(NO_LOCK);
    emit_result(call, status, &output, seconds, cpu_seconds);
    Datum::from(0usize)
}
