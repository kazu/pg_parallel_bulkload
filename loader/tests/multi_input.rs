//! INPUT, a glob (options.rs), loads the files it matches as one input
//! (frames::inputs::InputReader), in the order of the numbers in their
//! names, none that begins with `.` and no directory: the rows and pages of
//! the one file of the same records, SKIP and LIMIT counted across the
//! files, a rejected row of the second file in PARSE_BADFILE with its own
//! bytes, and .tbl.seek.zst files '|' delimited.  Files whose record counts
//! do not line up are refused before a row is loaded, and a glob that
//! matches other files, or files of other frames, when a worker matches it
//! than when the leader did stops the load.
//! tests/data/numbers-a.csv.seek.zst and numbers-b.csv.seek.zst are the rows
//! 1 to 500 and 501 to 1000 in frames of 250 (nushell's zstdsep plugin:
//! `501..1000 | each {|i| $"($i)"} | zstdsep save --records-per-frame 250
//! numbers-b.csv.seek.zst`), numbers-head.csv.seek.zst the rows 1 to 250 in
//! one frame, numbers-p200.csv.seek.zst the rows 501 to 1000 in frames of
//! 200, and numbers-b-bad.csv.seek.zst numbers-b's rows with "x900" in place
//! of 900.

mod pg_mock;

use std::os::unix::fs::symlink;
use std::path::Path;

use pg_mock::file::DataDir;
use pg_mock::numbers::{load_input_and_check, table};
use pgrx::PgSqlErrorCode;

/// An ERROR's code, message, DETAIL and HINT.
type Report = (i32, String, Option<String>, Option<String>);

#[derive(Debug, PartialEq)]
enum Got {
    /// The rows of each page a DIRECT load wrote, the pages in the order of
    /// their rows (two workers place theirs in either order); None: the load
    /// failed.
    Pages(Option<Vec<Vec<i32>>>),
    /// The rows a BUFFERED load inserted, its ERROR, and PARSE_BADFILE's text.
    Rows(Vec<i32>, Option<Report>, Option<String>),
}

fn data(name: &str) -> String {
    format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"))
}

/// A DIRECT load of `input` checked by `load_input_and_check`.
fn pages(input: &str, workers: &str) -> Got {
    let loaded = std::panic::catch_unwind(|| load_input_and_check(table(0), input, &[workers]));
    Got::Pages(loaded.ok().map(|dir| {
        let mut pages: Vec<Vec<i32>> = dir
            .heap_pages()
            .iter()
            .map(|page| {
                pg_mock::page::tuple_data(page)
                    .iter()
                    .map(|row| i32::from_ne_bytes(row[..4].try_into().unwrap()))
                    .collect()
            })
            .collect();
        pages.sort();
        pages
    }))
}

/// A BUFFERED load of `input` with `extra` options, its rejected rows
/// written to `badfile` if given.
fn rows(input: &str, extra: &[&str], badfile: Option<&Path>) -> Got {
    let _dir = DataDir::new();
    pg_mock::rel::set_table(table(0));
    let input = format!("INPUT={input}");
    let bad = badfile.map(|b| format!("PARSE_BADFILE={}", b.display()));
    let mut options = vec![
        "OUTPUT=public.numbers",
        input.as_str(),
        "TYPE=CSV",
        "WRITER=BUFFERED",
    ];
    options.extend_from_slice(extra);
    options.extend(bad.as_deref());
    let error = pg_mock::call::ppbl_load(&options)
        .err()
        .map(|e| (e.code, e.message, e.detail, e.hint));
    let text = badfile.and_then(|b| std::fs::read_to_string(b).ok());
    Got::Rows(pg_mock::heap::inserted_values(), error, text)
}

#[test]
fn a_glob_loads_its_files_as_one_input() {
    let (one, ab) = (
        data("numbers.csv.seek.zst"),
        data("numbers-[ab].csv.seek.zst"),
    );
    let (a, b) = (
        data("numbers-a.csv.seek.zst"),
        data("numbers-b.csv.seek.zst"),
    );
    let (p200, tbl) = (
        data("numbers-p200.csv.seek.zst"),
        data("numbers.tbl.seek.zst"),
    );
    let dir = std::env::temp_dir().join(format!("ppbl-multi-input-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let csv = ".csv.seek.zst";
    // file k of directory `name`, from 1
    let part = |name: &str, k: usize, ext: &str| dir.join(name).join(format!("part-{k}{ext}"));
    // the files as the parts of a directory `name`, and the glob of them
    let glob = |name: &str, files: &[&str], ext: &str| {
        std::fs::create_dir_all(dir.join(name)).unwrap();
        for (k, file) in files.iter().enumerate() {
            symlink(file, part(name, k + 1, ext)).unwrap();
        }
        format!("{}/part-*{ext}", dir.join(name).display())
    };
    let bad = glob("bad", &[&a, &data("numbers-b-bad.csv.seek.zst")], csv);
    let other_p = glob("other-p", &[&a, &p200], csv);
    let tbls = glob("tbl", &[&tbl, &tbl], ".tbl.seek.zst");
    let changing = glob("changing", &[&a, &b], csv);
    // part-10 after part-2; a file of bad rows begins with `.`, and a
    // directory is named as a part
    let ordered = glob("ordered", &[&a, &b], csv);
    symlink(data("numbers-head.csv.seek.zst"), part("ordered", 10, csv)).unwrap();
    symlink(
        data("numbers-b-bad.csv.seek.zst"),
        dir.join("ordered/.part-3.csv.seek.zst"),
    )
    .unwrap();
    std::fs::create_dir(part("ordered", 4, csv)).unwrap();
    let workers = ["PARALLEL_WORKERS=1", "PARALLEL_WORKERS=2"];
    let badfiles = [dir.join("bad-1.prs"), dir.join("bad-2.prs")];

    let mut got = Vec::new();
    let mut expected = Vec::new();
    for (w, badfile) in workers.into_iter().zip(&badfiles) {
        got.push(pages(&ab, w));
        expected.push(pages(&one, w));
        // from the first file's second frame into the second file
        got.push(rows(&ab, &[w, "SKIP=490", "LIMIT=20"], None));
        expected.push(Got::Rows((491..=510).collect(), None, None));
        // the first file and the second's first frame skipped whole
        got.push(rows(&ab, &[w, "SKIP=750"], None));
        expected.push(Got::Rows((751..=1000).collect(), None, None));
        // 900 is the second file's frame 1, record 149
        got.push(rows(&bad, &[w, "PARSE_ERRORS=1"], Some(badfile)));
        let loaded = (1..=1000).filter(|&n| n != 900).collect();
        expected.push(Got::Rows(loaded, None, Some("x900\n".into())));
        got.push(rows(&other_p, &[w], None));
        let (first, second) = (
            part("other-p", 1, csv).display().to_string(),
            part("other-p", 2, csv).display().to_string(),
        );
        let error = format!(
            "input file \"{second}\" (file 2 of 2) frame 0 holds 200 records, not 250: every \
             frame but the last of the whole input holds the records of frame 0 of \"{first}\""
        );
        let hint = format!(
            "Write the file again with 250 records a frame: seekzstdsep cat --from 0 --cnt \
             2001 '{second}' | seekzstdsep convert -c 250 -k > <new>"
        );
        let code = PgSqlErrorCode::ERRCODE_DATA_EXCEPTION as i32;
        expected.push(Got::Rows(
            vec![],
            Some((code, error, None, Some(hint))),
            None,
        ));
        got.push(rows(&tbls, &[w], None));
        let twice = (1..=1000).flat_map(|n| [n, n]).collect();
        expected.push(Got::Rows(twice, None, None));
        // a, b, then the head: b's last 10 rows and the head's first 10; in
        // the order of the names' bytes, b's rows 741 to 760
        got.push(rows(&ordered, &[w, "SKIP=990", "LIMIT=20"], None));
        let loaded = (1..=10).chain(991..=1000).collect();
        expected.push(Got::Rows(loaded, None, None));
    }
    // the leader matches a and b, the workers a and the 4 frames of `one`:
    // the worker of the last frames counts 6; or a alone, one file where
    // the leader matched two: each worker stops as it starts.  The rows the
    // first loaded may be in
    let second = part("changing", 2, csv);
    for (now, detail) in [
        (
            Some(one.clone()),
            "They hold 6 frames now, not 4 as the load began.",
        ),
        (None, "They are 1 now, not 2 as the load began."),
    ] {
        let _ = std::fs::remove_file(&second);
        symlink(&b, &second).unwrap();
        let path = second.clone();
        pg_mock::parallel::before_fork(move || {
            std::fs::remove_file(&path).unwrap();
            if let Some(file) = now {
                symlink(file, &path).unwrap();
            }
        });
        let Got::Rows(_, error, _) = rows(&changing, &["PARALLEL_WORKERS=2"], None) else {
            unreachable!("rows")
        };
        got.push(Got::Rows(vec![], error, None));
        let error = format!("input files \"{changing}\" changed during the load");
        let code = PgSqlErrorCode::ERRCODE_DATA_EXCEPTION as i32;
        let error = Some((code, error, Some(detail.to_string()), None));
        expected.push(Got::Rows(vec![], error, None));
    }
    pg_mock::parallel::remove_segments();
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(got, expected);
}
