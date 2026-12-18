//! The workers of a load of a glob (load.rs `worker_run`) start at the file
//! the leader names in their bgw_extra and open the files of their own
//! frames alone: the stage line's frames, the frames the workers read and
//! frame 0 of each file a worker opens, are the input's and, for each
//! worker, those of the files its frames are in.  With a worker's frames in
//! one file or across two, and with fewer workers registered than asked (a
//! worker then reading on from the file the leader named to its own), the
//! glob loads the rows and pages of the one file of the same records.  Of
//! MERGE_WORKERS past PARALLEL_WORKERS, the processes that only merge open
//! no input file, of a glob or of one file.
//! tests/data/numbers-head.csv.seek.zst is the rows 1 to 250 in one frame
//! and numbers-tail.csv.seek.zst the rows 251 to 1000 in frames of 250
//! (nushell's zstdsep plugin: `251..1000 | each {|i| $"($i)"} | zstdsep save
//! --records-per-frame 250 numbers-tail.csv.seek.zst`).

mod pg_mock;

use pg_mock::file::DataDir;
use pg_mock::numbers::{load_input_and_check, table};

fn data(name: &str) -> String {
    format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"))
}

/// The rows of each page a DIRECT load of `input` with `extra` options
/// wrote, the pages in the order of their rows; None: the load failed.
fn pages(input: &str, extra: &[&str]) -> Option<Vec<Vec<i32>>> {
    let loaded = std::panic::catch_unwind(|| load_input_and_check(table(0), input, extra));
    loaded.ok().map(|dir| {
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
    })
}

/// The rows a BUFFERED load of `input` with `extra` options inserted, and
/// the frames of its stage line.
fn rows(input: &str, extra: &[&str]) -> (Vec<i32>, u64) {
    let _dir = DataDir::new();
    pg_mock::rel::set_table(table(0));
    let input = format!("INPUT={input}");
    let mut options = vec![
        "OUTPUT=public.numbers",
        input.as_str(),
        "TYPE=CSV",
        "WRITER=BUFFERED",
    ];
    options.extend_from_slice(extra);
    pg_mock::elog::take_reports();
    if let Err(error) = pg_mock::call::ppbl_load(&options) {
        panic!("the load failed: {}", error.message);
    }
    (pg_mock::heap::inserted_values(), frames())
}

/// The frames of the stage line of the load just run: those its readers
/// read and frame 0 of each file they opened.
fn frames() -> u64 {
    let line = pg_mock::elog::stage_line();
    let frames = line
        .split("; frames ")
        .nth(1)
        .and_then(|s| s.split(' ').next())
        .and_then(|s| s.parse().ok());
    frames.unwrap_or_else(|| panic!("no frames in {line}"))
}

#[test]
fn the_workers_of_a_glob_open_the_files_of_their_frames_alone() {
    let one = data("numbers.csv.seek.zst");
    let dir = std::env::temp_dir().join(format!("ppbl-list-workers-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // the data files as the parts of a directory `name`, and the glob of them
    let glob = |name: &str, files: &[&str]| {
        let parts = dir.join(name);
        std::fs::create_dir_all(&parts).unwrap();
        for (k, file) in files.iter().enumerate() {
            let part = parts.join(format!("part-{}.csv.seek.zst", k + 1));
            std::os::unix::fs::symlink(data(file), part).unwrap();
        }
        format!("{}/part-*.csv.seek.zst", parts.display())
    };
    // frames 0-1 and 2-3, and 0 and 1-3: two workers' frames each in a file,
    // and the first worker's across the two
    let within = glob(
        "within",
        &["numbers-a.csv.seek.zst", "numbers-b.csv.seek.zst"],
    );
    let across = glob(
        "across",
        &["numbers-head.csv.seek.zst", "numbers-tail.csv.seek.zst"],
    );
    let all: Vec<i32> = (1..=1000).collect();

    let mut got = Vec::new();
    let mut expected = Vec::new();
    for workers in ["PARALLEL_WORKERS=1", "PARALLEL_WORKERS=2"] {
        for input in [&within, &across] {
            got.push(pages(input, &[workers]));
            expected.push(pages(&one, &[workers]));
        }
    }
    // three asked, two registered: the second worker, told to start in the
    // first file, starts in the second
    pg_mock::parallel::set_room(Some(2));
    for input in [&within, &across] {
        got.push(pages(input, &["PARALLEL_WORKERS=3"]));
        expected.push(pages(&one, &["PARALLEL_WORKERS=3"]));
    }
    pg_mock::parallel::set_room(None);
    assert!(expected.iter().all(Option::is_some));
    assert_eq!(got, expected);

    // the 4 frames read and frame 0 of the files opened: a, and b; head and
    // tail, and tail
    let two = ["PARALLEL_WORKERS=2"];
    let got = [
        rows(&within, &two),
        rows(&across, &two),
        // the first worker's frames all skipped: it opens no file
        rows(&within, &[two[0], "SKIP=500"]),
    ];
    let expected = [
        (all.clone(), 4 + 2),
        (all.clone(), 4 + 3),
        ((501..=1000).collect(), 2 + 1),
    ];
    assert_eq!(got, expected);
    // the second worker of two registered opens a to count its frames on
    // its way to b: one file more
    pg_mock::parallel::set_room(Some(2));
    let fewer = rows(&within, &["PARALLEL_WORKERS=3"]);
    pg_mock::parallel::set_room(None);
    assert_eq!(fewer, (all, 4 + 3));

    // MERGE_WORKERS past PARALLEL_WORKERS: the processes past the loading
    // ones only merge, told the file past the last (Inputs::first_file),
    // and open no file (load.rs worker_run).  The glob and the one file
    // load the pages of the one file without them, and the frames are the
    // loading workers' alone: had a merging process opened the one file,
    // its frame 0 would be one frame more.
    let direct = |input: &str, extra: &[&str]| {
        pg_mock::elog::take_reports();
        let loaded = pages(input, extra);
        (loaded, frames())
    };
    let mut got = Vec::new();
    let mut expected = Vec::new();
    // the files the loading workers open of within, across and one
    for (workers, merge, opened) in [
        ("PARALLEL_WORKERS=1", "MERGE_WORKERS=2", [2, 2, 1]),
        ("PARALLEL_WORKERS=2", "MERGE_WORKERS=3", [2, 3, 2]),
    ] {
        let alone = pages(&one, &[workers]);
        for (input, opened) in [&within, &across, &one].into_iter().zip(opened) {
            got.push(direct(input, &[workers, merge]));
            expected.push((alone.clone(), 4 + opened));
        }
    }
    assert!(expected.iter().all(|(loaded, _)| loaded.is_some()));
    assert_eq!(got, expected);
    pg_mock::parallel::remove_segments();
    std::fs::remove_dir_all(&dir).unwrap();
}
