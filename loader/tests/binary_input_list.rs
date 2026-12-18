//! TYPE=BINARY reads the files a glob matches (options.rs) as one input
//! too, the parsers opening the first, and PARSE_BADFILE takes a rejected
//! record's bytes from the file the glob matches, of one file as of two
//! (load.rs `load`): what the file itself loads as INPUT.
//! tests/data/numbers-a.dat.seek.zst and numbers-b-bad.dat.seek.zst are the
//! rows 1 to 500 and 501 to 1000 as records of 5 bytes, 4 digits and a
//! newline, in frames of 250 (nushell's zstdsep plugin: `1..500 | each {|i|
//! $"($i | fill -a r -c '0' -w 4)\n" } | str join | zstdsep save --raw
//! --finder fixed --finder-arg 5 --records-per-frame 250
//! numbers-a.dat.seek.zst`), the second with "x900" in place of 900.

mod pg_mock;

use std::path::Path;

use pg_mock::file::DataDir;
use pg_mock::numbers::table;

/// The rows a BUFFERED load inserted, its ERROR's code, message, DETAIL and
/// HINT, and PARSE_BADFILE's text.
type Got = (
    Vec<i32>,
    Option<(i32, String, Option<String>, Option<String>)>,
    Option<String>,
);

fn data(name: &str) -> String {
    format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"))
}

/// A BUFFERED BINARY load of the records of `input` with `workers`, one
/// rejected record allowed and written to `badfile`.
fn load(input: &str, workers: &str, badfile: &Path) -> Got {
    let _dir = DataDir::new();
    pg_mock::rel::set_table(table(0));
    let input = format!("INPUT={input}");
    let bad = format!("PARSE_BADFILE={}", badfile.display());
    let options = [
        "OUTPUT=public.numbers",
        input.as_str(),
        "TYPE=BINARY",
        "COL=CHAR(4)",
        "STRIDE=5",
        "WRITER=BUFFERED",
        "PARSE_ERRORS=1",
        workers,
        bad.as_str(),
    ];
    let error = pg_mock::call::ppbl_load(&options)
        .err()
        .map(|e| (e.code, e.message, e.detail, e.hint));
    // removed, or a load that writes none finds this one's
    let text = std::fs::read_to_string(badfile).ok();
    let _ = std::fs::remove_file(badfile);
    (pg_mock::heap::inserted_values(), error, text)
}

#[test]
fn a_binary_glob_writes_a_rejected_record_to_parse_badfile() {
    let (a, bad) = (
        data("numbers-a.dat.seek.zst"),
        data("numbers-b-bad.dat.seek.zst"),
    );
    let dir = std::env::temp_dir().join(format!("ppbl-binary-list-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // the files as the parts of a directory `name`, and the glob of them
    let glob = |name: &str, files: &[&str]| {
        let parts = dir.join(name);
        std::fs::create_dir_all(&parts).unwrap();
        for (k, file) in files.iter().enumerate() {
            let part = parts.join(format!("part-{}.dat.seek.zst", k + 1));
            std::os::unix::fs::symlink(file, part).unwrap();
        }
        format!("{}/part-*.dat.seek.zst", parts.display())
    };
    let (one, two) = (glob("one", &[&bad]), glob("two", &[&a, &bad]));
    let badfile = dir.join("bad.prs");
    let rejected = Some("x900\n".to_string());

    let mut got = Vec::new();
    let mut expected = Vec::new();
    for w in ["PARALLEL_WORKERS=1", "PARALLEL_WORKERS=2"] {
        // 900 is the file's frame 1, record 149: the file, then the glob of it
        for input in [&bad, &one] {
            got.push(load(input, w, &badfile));
            let rows = (501..=1000).filter(|&n| n != 900).collect();
            expected.push((rows, None, rejected.clone()));
        }
        got.push(load(&two, w, &badfile));
        let rows = (1..=1000).filter(|&n| n != 900).collect();
        expected.push((rows, None, rejected.clone()));
    }
    pg_mock::parallel::remove_segments();
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(got, expected);
}
