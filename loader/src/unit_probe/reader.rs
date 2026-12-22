//! Rust Reader and Parser unit probes.

use std::fmt::Write;
use std::time::Instant;

use pgrx::datum::IntoDatum;

use crate::pg::os;
use crate::pg::srf::{text_datum, Call, Datum};

/// Measure the Rust BinaryParser with the same setup and conversion interval.
pub fn binary_record(call: Call) -> Datum {
    use crate::bl::convert::Checker;
    use crate::bl::reader::Parser;
    use crate::pg::relation::{Rel, ACCESS_SHARE_LOCK};

    let relid = call.arg::<i32>(0).expect("relid required");
    let col = call.arg::<String>(1).expect("COL required");
    let record_hex = call.arg::<String>(2).expect("record hex required");
    let iterations = call.arg::<i32>(3).expect("iterations required");
    assert!(relid > 0 && iterations > 0 && record_hex.len().is_multiple_of(2));
    let mut record = record_hex
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            u8::from_str_radix(std::str::from_utf8(pair).expect("ASCII hex"), 16)
                .expect("valid record hex")
        })
        .collect::<Vec<_>>();
    record.push(0);

    let rel = Rel::open_table(pgrx::pg_sys::Oid::from(relid as u32), ACCESS_SHARE_LOCK);
    let mut parser = Parser::create_binary();
    assert!(parser.param("COL", &col));
    let mut checker = Checker::init(-1, false, &rel, None);
    parser.init(
        &mut checker,
        "/dev/null",
        rel.descr(),
        crate::pg::fmgr::DEFAULT_COLLATION_OID,
    );

    let cpu_start = os::cgroup_cpu_secs();
    let wall_start = Instant::now();
    let mut output = String::new();
    // One boundary protects raw tuple formation for the whole measured
    // interval. record, output, parser, and checker live outside it.
    let result = crate::pg::pgtry::try_pg(|| {
        for iteration in 0..iterations {
            let tuple = parser.convert_binary_record(&mut checker, &mut record, false);
            if iteration == iterations - 1 {
                for byte in tuple.image() {
                    write!(output, "{byte:02x}").unwrap();
                }
            }
            tuple.free();
        }
    });
    if let Err(caught) = result {
        caught.rethrow();
    }
    let wall = wall_start.elapsed().as_secs_f64();
    let cpu = os::cgroup_cpu_secs() - cpu_start;
    parser.term();
    checker.term();
    rel.close(ACCESS_SHARE_LOCK);

    call.init_materialized();
    call.put_values(
        &[
            text_datum(&output),
            wall.into_datum().unwrap(),
            cpu.into_datum().unwrap(),
            text_datum("ok"),
        ],
        &[false; 4],
    );
    Datum::from(0usize)
}

pub fn reader_settings(call: Call) -> Datum {
    use crate::bl::reader::Reader;

    let type_name = call.arg::<String>(0).expect("TYPE text required");
    let params = call.arg::<String>(1).expect("parameters text required");
    let iterations = call.arg::<i32>(2).expect("iterations required");
    assert!(iterations > 0);
    let entries: Vec<_> = params
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| line.split_once('=').expect("KEYWORD=value"))
        .collect();
    let cpu_start = os::cgroup_cpu_secs();
    let wall_start = Instant::now();
    let mut output = String::new();
    for iteration in 0..iterations {
        let rd = Reader::create(Some(&type_name));
        for &(keyword, value) in &entries {
            assert!(rd.param(keyword, value), "ReaderParam rejected {keyword}");
        }
        rd.init();
        if iteration == iterations - 1 {
            let (encoding, check_constraints) = rd.checker_settings();
            output = format!(
                "{:?}|{:?}|{:?}|{}|{}|{}|{}",
                rd.infile(),
                rd.logfile(),
                rd.parse_badfile(),
                rd.limit(),
                rd.max_parse_errors(),
                encoding,
                check_constraints as u8,
            );
        }
        rd.close(false);
    }
    let wall = wall_start.elapsed().as_secs_f64();
    let cpu = os::cgroup_cpu_secs() - cpu_start;
    call.init_materialized();
    call.put_values(
        &[
            text_datum(&output),
            wall.into_datum().unwrap(),
            cpu.into_datum().unwrap(),
            text_datum("ok"),
        ],
        &[false; 4],
    );
    Datum::from(0usize)
}

pub fn binary_col(call: Call) -> Datum {
    use crate::bl::reader::BinaryConfig;

    let col = call.arg::<String>(0).expect("COL text required");
    let preserve_blanks = call.arg::<bool>(1).expect("PRESERVE_BLANKS required");
    let iterations = call.arg::<i32>(2).expect("iterations required");
    assert!(iterations > 0);
    let cpu_start = os::cgroup_cpu_secs();
    let wall_start = Instant::now();
    let mut output = String::new();
    for iteration in 0..iterations {
        let mut parser = BinaryConfig::default();
        assert!(parser.param(
            "PRESERVE_BLANKS",
            if preserve_blanks { "YES" } else { "NO" }
        ));
        assert!(parser.param("COL", &col));
        if iteration == iterations - 1 {
            let field = &parser.fields()[0];
            write!(
                output,
                "{},{},{},{},{}:",
                field.offset,
                field.len,
                field.kind.type_oid().to_u32(),
                field.kind.character() as u8,
                field.nullif.len()
            )
            .unwrap();
            for byte in &field.nullif {
                write!(output, "{byte:02x}").unwrap();
            }
        }
    }
    let wall = wall_start.elapsed().as_secs_f64();
    let cpu = os::cgroup_cpu_secs() - cpu_start;
    call.init_materialized();
    call.put_values(
        &[
            text_datum(&output),
            wall.into_datum().unwrap(),
            cpu.into_datum().unwrap(),
            text_datum("ok"),
        ],
        &[false; 4],
    );
    Datum::from(0usize)
}
