//! INPUT with a `*`, `?` or `[` naming no file is a glob of the input files
//! (options.rs `input_list`): one that matches no file or is no glob, that
//! matches a file the load writes, written yet or not, a file name too long,
//! or .tbl.seek.zst files with others, is refused before a row is loaded.
//! INPUT with none of them is one file, as before globs, there or not.
//! INPUT naming a file loads that file alone, a `[` or a `.list` in its name
//! or not, and naming a .tbl.seek.zst file loads dbgen's .tbl, '|'
//! delimited, as it did: tests/data/numbers.tbl.seek.zst is the rows 1 to
//! 1000, each ended with '|' (nushell's zstdsep plugin: `1..1000 | each {|i|
//! $"($i)|"} | zstdsep save --records-per-frame 250 numbers.tbl.seek.zst`).

mod pg_mock;

use pg_mock::file::DataDir;
use pg_mock::numbers::table;
use pgrx::PgSqlErrorCode;

/// A BUFFERED load of `input` with `extra` options: the rows it inserted, or
/// its ERROR's code and message.
fn load(input: &str, extra: &[String]) -> Result<Vec<i32>, (i32, String)> {
    let _dir = DataDir::new();
    pg_mock::rel::set_table(table(0));
    let input = format!("INPUT={input}");
    let mut options = vec![
        "OUTPUT=public.numbers",
        input.as_str(),
        "TYPE=CSV",
        "WRITER=BUFFERED",
        "PARALLEL_WORKERS=1",
    ];
    options.extend(extra.iter().map(String::as_str));
    let loaded = pg_mock::call::ppbl_load(&options);
    let rows = pg_mock::heap::inserted_values();
    loaded.map(|_| rows).map_err(|e| (e.code, e.message))
}

#[test]
fn a_glob_input_is_refused_before_a_row_is_loaded() {
    let data = format!("{}/tests/data", env!("CARGO_MANIFEST_DIR"));
    let (tbl, csv, a) = (
        format!("{data}/numbers.tbl.seek.zst"),
        format!("{data}/numbers.csv.seek.zst"),
        format!("{data}/numbers-a.csv.seek.zst"),
    );
    let dir = std::env::temp_dir().join(format!("ppbl-input-list-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let in_dir = |name: &str| dir.join(name).display().to_string();
    // the data file `file` as `name` in the directory
    let link = |file: &str, name: &str| {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(file, &path).unwrap();
        path.display().to_string()
    };
    // a file named as a glob loads, not the file the glob would match
    let bracketed = link(&csv, "bracketed-[1].csv.seek.zst");
    link(&a, "bracketed-1.csv.seek.zst");
    let listed = link(&csv, "numbers.list");
    link(&csv, "written/part-1.csv.seek.zst");
    let written = in_dir("written/*");
    // "out" is not written yet when the leader matches the glob
    let writes = |keyword: &str| vec![format!("{keyword}={}", in_dir("written/out"))];
    // a path of more than 1024 bytes
    let n = "n".repeat(250);
    link(&csv, &format!("long/{n}/{n}/{n}/{n}/part-1.csv.seek.zst"));
    let long = in_dir("long/*/*/*/*/part-*.csv.seek.zst");
    let mixed_tbl = link(&tbl, "mixed/part-1.tbl.seek.zst");
    let mixed_csv = link(&csv, "mixed/part-2.csv.seek.zst");
    let (missing, none, bad) = (
        in_dir("missing.csv.seek.zst"),
        in_dir("missing-*.csv.seek.zst"),
        in_dir("bad-[.csv.seek.zst"),
    );

    let loads = [
        (tbl.clone(), vec![]),
        (bracketed, vec![]),
        (listed, vec![]),
        (missing.clone(), vec![]),
        (none.clone(), vec![]),
        (bad.clone(), vec![]),
        // a relative INPUT is pg_bulkload's to refuse, a glob as any other
        ("part-*.csv.seek.zst".into(), vec![]),
        (written.clone(), writes("LOGFILE")),
        (written.clone(), writes("PARSE_BADFILE")),
        (written.clone(), writes("DUPLICATE_BADFILE")),
        (long, vec![]),
        (in_dir("mixed/part-*"), vec![]),
    ];
    let mut got: Vec<_> = loads.iter().map(|(i, extra)| load(i, extra)).collect();
    let code = |c: PgSqlErrorCode| c as i32;
    let undefined_file = code(PgSqlErrorCode::ERRCODE_UNDEFINED_FILE);
    pg_mock::parallel::remove_segments();
    std::fs::remove_dir_all(&dir).unwrap();
    // no `*`, `?` or `[`: one file, as before globs, pg_bulkload's to open
    // (parser_init), its %m left out
    let plain = got.remove(3);
    let opened = format!("could not open \"{missing}\"");
    let refused = |(c, m): &(i32, String)| *c == undefined_file && m.starts_with(&opened);
    assert!(plain.as_ref().err().is_some_and(refused), "{plain:?}");

    let invalid = code(PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE);
    let same = "INPUT, PARSE_BADFILE, DUPLICATE_BADFILE and LOGFILE cannot set the same file name.";
    let all: Vec<i32> = (1..=1000).collect();
    let expected = vec![
        Ok(all.clone()),
        Ok(all.clone()),
        Ok(all),
        Err((undefined_file, format!("INPUT \"{none}\" matches no file"))),
        Err((
            invalid,
            format!("INPUT \"{bad}\" is not a valid glob: invalid range pattern"),
        )),
        Err((
            invalid,
            "relative path not allowed for INPUT: part-*.csv.seek.zst".into(),
        )),
        Err((invalid, same.into())),
        Err((invalid, same.into())),
        Err((invalid, same.into())),
        Err((
            code(PgSqlErrorCode::ERRCODE_NAME_TOO_LONG),
            "input file name is too long".into(),
        )),
        Err((
            code(PgSqlErrorCode::ERRCODE_DATA_EXCEPTION),
            format!(
                "input file \"{mixed_csv}\" (file 2 of 2) is named otherwise than \
                 \"{mixed_tbl}\": every input file or none ends with .tbl.seek.zst"
            ),
        )),
    ];
    assert_eq!(got, expected);
}
