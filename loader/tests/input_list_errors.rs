//! An ERROR about a file of a glob's input files (load.rs) names the file,
//! "(file k of n)": a file that does not open, a link to none or empty, with
//! how to go on without it in the HINT, and a frame that does not
//! decompress, or the first of a file gone when the worker of its frames
//! opens it, with its frame in that file.
//! tests/data/numbers-c-bad.csv.seek.zst is the rows 501 to 1250 in frames
//! of 250 (nushell's zstdsep plugin: `501..1250 | each {|i| $"($i)"} |
//! zstdsep save --records-per-frame 250`) with frame 1's magic number, the
//! bytes 439 to 442, overwritten with zeros: frames 0 and 2, the ones the
//! leader reads to count the records, decompress.

mod pg_mock;

use pg_mock::file::DataDir;
use pg_mock::numbers::table;
use pgrx::PgSqlErrorCode;

/// An ERROR's code, message, DETAIL and HINT.
type Report = (i32, String, Option<String>, Option<String>);

fn data(name: &str) -> String {
    format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"))
}

/// A BUFFERED load of `input` with `workers`: the rows it inserted (None:
/// not looked at, as rows of other frames may be in when a frame fails),
/// and its ERROR.
fn load(input: &str, workers: &str, rows: bool) -> (Option<Vec<i32>>, Option<Report>) {
    let _dir = DataDir::new();
    pg_mock::rel::set_table(table(0));
    let input = format!("INPUT={input}");
    let options = [
        "OUTPUT=public.numbers",
        input.as_str(),
        "TYPE=CSV",
        "WRITER=BUFFERED",
        workers,
    ];
    let error = pg_mock::call::ppbl_load(&options)
        .err()
        .map(|e| (e.code, e.message, e.detail, e.hint));
    // taken either way, or they are the next load's
    let inserted = pg_mock::heap::inserted_values();
    (rows.then_some(inserted), error)
}

#[test]
fn an_error_of_a_glob_input_names_its_file() {
    let (a, b, bad) = (
        data("numbers-a.csv.seek.zst"),
        data("numbers-b.csv.seek.zst"),
        data("numbers-c-bad.csv.seek.zst"),
    );
    let dir = std::env::temp_dir().join(format!("ppbl-list-errors-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let in_dir = |name: &str| dir.join(name).display().to_string();
    // a directory `name` of a as part-1 and `second` as part-2: its glob,
    // and part-2
    let glob = |name: &str, second: &str| {
        std::fs::create_dir_all(dir.join(name)).unwrap();
        std::os::unix::fs::symlink(&a, dir.join(name).join("part-1.csv.seek.zst")).unwrap();
        let path = in_dir(&format!("{name}/part-2.csv.seek.zst"));
        std::os::unix::fs::symlink(second, &path).unwrap();
        (in_dir(&format!("{name}/part-*.csv.seek.zst")), path)
    };
    let (empty_file, going_file) = (in_dir("empty.csv.seek.zst"), in_dir("going.csv.seek.zst"));
    std::fs::write(&empty_file, "").unwrap();
    std::fs::copy(&b, &going_file).unwrap();
    // a link to no file the glob matches, as any other
    let ((gone, missing), (blank, empty), (broken, bad), (vanishing, going)) = (
        glob("gone", &in_dir("missing.csv.seek.zst")),
        glob("blank", &empty_file),
        glob("broken", &bad),
        glob("vanishing", &going_file),
    );
    let guide = "Drop the file from the files INPUT matches, or correct INPUT.".to_string();
    let undefined_file = PgSqlErrorCode::ERRCODE_UNDEFINED_FILE as i32;
    let data_exception = PgSqlErrorCode::ERRCODE_DATA_EXCEPTION as i32;
    let not_open = |path: &str| {
        format!("could not open input file \"{path}\" (file 2 of 2): No such file or directory")
    };
    let hint = Some(guide);

    let mut got = Vec::new();
    let mut expected = Vec::new();
    for w in ["PARALLEL_WORKERS=1", "PARALLEL_WORKERS=2"] {
        got.push(load(&gone, w, true));
        expected.push((
            Some(vec![]),
            Some((undefined_file, not_open(&missing), None, hint.clone())),
        ));
        got.push(load(&blank, w, true));
        let message = format!(
            "input file \"{empty}\" (file 2 of 2): failed to open {empty} as a seekable zst: \
             io error: invalid file position"
        );
        expected.push((
            Some(vec![]),
            Some((data_exception, message, None, hint.clone())),
        ));
        got.push(load(&broken, w, false));
        let message = format!(
            "could not decompress frame 1 of input file \"{bad}\" (file 2 of 2): Unknown frame \
             descriptor"
        );
        expected.push((None, Some((data_exception, message, None, None))));
    }
    // the leader opens both files the glob matches, then the second links
    // to none when the worker of its frames opens it to read them
    pg_mock::parallel::before_fork(move || std::fs::remove_file(going_file).unwrap());
    got.push(load(&vanishing, "PARALLEL_WORKERS=2", false));
    let message = format!(
        "could not read frame 0 of input file \"{going}\" (file 2 of 2): No such file or \
         directory"
    );
    expected.push((None, Some((undefined_file, message, None, None))));
    pg_mock::parallel::remove_segments();
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(got, expected);
}
