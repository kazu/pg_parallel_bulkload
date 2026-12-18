//! The LSF directory ($PGDATA/pg_bulkload) of a load, which pg_bulkload's
//! DIRECT writer checks whatever the table (lib/writer_direct.c,
//! ValidateLSFDirectory) and its BUFFERED writer does not: one missing is
//! made, with a LOG, and another file of its name stops the load with an
//! ERROR, for a DIRECT load into a temporary table as for one into a
//! permanent table; so does a loadstatus file an earlier load left there
//! (CreateLoadStatusFile's O_EXCL), and that file stays, while no load leaves
//! its own (DirectWriterClose's UnlinkLSF).  The loads name their
//! LOGFILE, PARSE_BADFILE and DUPLICATE_BADFILE: the default ones lie in that
//! directory, which ParseOptions checks for them (lib/bulkload.c).

mod pg_mock;

use pg_mock::file::DataDir;
use pg_mock::numbers::table;
use pg_mock::rel::Table;
use pgrx::{pg_sys, PgLogLevel};

const LSF_DIR: &str = "pg_bulkload";
const LOADSTATUS: &str = "5.16384.loadstatus";

/// The LSF directory missing.
fn no_directory() {
    std::fs::remove_dir(LSF_DIR).unwrap();
}

/// A plain file in the LSF directory's place.
fn a_file() {
    no_directory();
    std::fs::write(LSF_DIR, "").unwrap();
}

/// The loadstatus file of an earlier load into the table, left by a crash.
fn a_loadstatus_file() {
    std::fs::write(format!("{LSF_DIR}/{LOADSTATUS}"), [0u8; 512]).unwrap();
}

/// A load of the numbers by `writer` into a table of `persistence`, in a
/// data directory `prepare` changed: what the load raised, pg_bulkload's LOG
/// messages, whether the LSF directory is there after it, and the loadstatus
/// files left in it.
fn load(
    persistence: u8,
    prepare: fn(),
    writer: &str,
) -> (Option<String>, Vec<String>, bool, Vec<String>) {
    let _dir = DataDir::new();
    pg_mock::rel::set_table(Table {
        persistence,
        ..table(0)
    });
    prepare();
    let here = std::env::current_dir().unwrap();
    let here = here.display();
    let input = format!(
        "INPUT={}/tests/data/numbers.csv.seek.zst",
        env!("CARGO_MANIFEST_DIR")
    );
    let writer = format!("WRITER={writer}");
    let logfile = format!("LOGFILE={here}/load.log");
    let parse_badfile = format!("PARSE_BADFILE={here}/load.prs");
    let duplicate_badfile = format!("DUPLICATE_BADFILE={here}/load.dup");
    let options = [
        "OUTPUT=public.numbers",
        input.as_str(),
        "TYPE=CSV",
        "PARALLEL_WORKERS=1",
        writer.as_str(),
        logfile.as_str(),
        parse_badfile.as_str(),
        duplicate_badfile.as_str(),
    ];
    pg_mock::elog::take_reports();
    let raised = pg_mock::call::ppbl_load(&options).err().map(|e| e.message);
    let logs = pg_mock::elog::take_reports()
        .into_iter()
        .filter(|r| r.level == PgLogLevel::LOG as i32 && r.message.starts_with("pg_bulkload:"))
        .map(|r| r.message)
        .collect();
    let left = std::fs::read_dir(LSF_DIR)
        .into_iter()
        .flatten()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".loadstatus"))
        .collect();
    (raised, logs, std::path::Path::new(LSF_DIR).is_dir(), left)
}

#[test]
fn a_direct_load_checks_the_lsf_directory_and_its_loadstatus_file_whatever_the_table() {
    let made = "pg_bulkload: creating missing LSF directory \"pg_bulkload\"";
    let not_a_directory = "pg_bulkload: required LSF directory \"pg_bulkload\" does not exist";
    let left = "could not create loadstatus file \"pg_bulkload/5.16384.loadstatus\": File exists";
    let checked = [
        (None, vec![made.to_string()], true, vec![]),
        (Some(not_a_directory.to_string()), vec![], false, vec![]),
        (
            Some(left.to_string()),
            vec![],
            true,
            vec![LOADSTATUS.to_string()],
        ),
    ];
    let unchecked = [
        (None, vec![], false, vec![]),
        (None, vec![], false, vec![]),
        (None, vec![], true, vec![LOADSTATUS.to_string()]),
    ];
    for persistence in [
        pg_sys::RELPERSISTENCE_PERMANENT,
        pg_sys::RELPERSISTENCE_TEMP,
    ] {
        let table = persistence as char;
        let direct = [
            load(persistence, no_directory, "DIRECT"),
            load(persistence, a_file, "DIRECT"),
            load(persistence, a_loadstatus_file, "DIRECT"),
        ];
        assert_eq!(direct, checked, "DIRECT, relpersistence {table}");
        let buffered = [
            load(persistence, no_directory, "BUFFERED"),
            load(persistence, a_file, "BUFFERED"),
            load(persistence, a_loadstatus_file, "BUFFERED"),
        ];
        assert_eq!(buffered, unchecked, "BUFFERED, relpersistence {table}");
        assert_eq!(pg_mock::heap::inserted(), 3000, "the BUFFERED loads' rows");
    }
}
