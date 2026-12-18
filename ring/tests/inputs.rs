//! Several input files read as one: the record counts their frames must
//! hold (frames::inputs::check_uniform), the ERROR and HINT of a file that
//! does not (frames::inputs::Mismatch::describe), the frames of all of them
//! (frames::inputs::Inputs), the glob matching them
//! (frames::inputs::glob_inputs), their names (tbl_suffix) and the
//! files themselves, read as the one file they were cut from
//! (frames::inputs::InputReader, frames::RecordBytes).

use std::cell::Cell;
use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::ops::Range;
use std::path::{Path, PathBuf};

use ppbl_ring::frames::inputs::{
    check_uniform, glob_inputs, glob_matches, input_file, is_glob, tbl_suffix, FileCounts,
    GlobError, InputError, InputReader, InputSummary, Inputs, Mismatch,
};
use ppbl_ring::frames::{raw_position, share, FirstFrame, FrameReader, RecordBytes};

/// A file of frames of `records` records each, 4 bytes a record, with no
/// tail and no empty frame.
fn file(records: &[u64]) -> FileCounts {
    FileCounts {
        frames: records.len(),
        first: records[0],
        last: records[records.len() - 1],
        tail_bytes: 0,
        empty_frame: None,
        middle: None,
        bytes: 4 * records.iter().sum::<u64>(),
    }
}

/// A file of `frames` frames, the last holding `last` records and the
/// others `first`.
fn counts(frames: usize, first: u64, last: u64) -> FileCounts {
    let mut records = vec![first; frames];
    records[frames - 1] = last;
    file(&records)
}

fn paths(n: usize) -> Vec<PathBuf> {
    (1..=n)
        .map(|k| PathBuf::from(format!("/in/p{k}")))
        .collect()
}

#[test]
fn files_of_frame_0_s_count_pass_with_a_short_last_frame_at_the_end() {
    let uniform = [counts(3, 4, 4), counts(2, 4, 4), counts(5, 4, 4)];
    assert_eq!(check_uniform(&uniform), Ok(4));
    let short_end = [counts(3, 4, 4), counts(2, 4, 1)];
    assert_eq!(check_uniform(&short_end), Ok(4));
    // the last file of one frame holds P records or fewer
    assert_eq!(check_uniform(&[counts(3, 4, 4), counts(1, 2, 2)]), Ok(4));
    assert_eq!(check_uniform(&[counts(3, 4, 4), counts(1, 4, 4)]), Ok(4));
    // one file is the single input: its last frame is the end
    assert_eq!(check_uniform(&[counts(3, 4, 1)]), Ok(4));
    // the last file may end with bytes of no whole record, as a single input
    let tail = FileCounts {
        tail_bytes: 3,
        ..counts(2, 4, 4)
    };
    assert_eq!(check_uniform(&[counts(3, 4, 4), tail]), Ok(4));
}

#[test]
fn the_first_file_off_the_counts_is_named() {
    let count = |file, frame, actual| {
        Err(Mismatch::Count {
            file,
            frame,
            actual,
        })
    };
    // a file but the last ends with a short frame
    let short_middle = [counts(3, 4, 4), counts(2, 4, 3), counts(2, 4, 1)];
    assert_eq!(check_uniform(&short_middle), count(1, 1, 3));
    // a file's frame 0 holds other than P
    assert_eq!(
        check_uniform(&[counts(3, 4, 4), counts(2, 5, 5)]),
        count(1, 0, 5)
    );
    // a fixed-length middle frame off P, before the file's last frame
    let middle = FileCounts {
        middle: Some((1, 5)),
        ..counts(3, 4, 6)
    };
    assert_eq!(check_uniform(&[counts(3, 4, 4), middle]), count(1, 1, 5));
    // the last frame of the whole input holds more than P
    assert_eq!(
        check_uniform(&[counts(3, 4, 4), counts(2, 4, 5)]),
        count(1, 1, 5)
    );
    // a file of one short frame first: P is its count, the next is off it
    assert_eq!(
        check_uniform(&[counts(1, 2, 2), counts(3, 4, 4)]),
        Err(Mismatch::Count {
            file: 1,
            frame: 0,
            actual: 4
        })
    );
    // a file but the last ends with bytes of no whole record
    let tail = FileCounts {
        tail_bytes: 3,
        ..counts(3, 4, 4)
    };
    assert_eq!(
        check_uniform(&[tail, counts(1, 4, 4)]),
        Err(Mismatch::Tail { file: 0, bytes: 3 })
    );
    // an empty frame, in any file
    let empty = FileCounts {
        empty_frame: Some(1),
        ..counts(3, 4, 4)
    };
    assert_eq!(
        check_uniform(&[counts(3, 4, 4), empty]),
        Err(Mismatch::Empty { file: 1, frame: 1 })
    );
}

#[test]
fn a_short_file_but_the_last_is_told_to_take_the_next_one_on() {
    let files = [counts(3, 4, 4), counts(2, 4, 3), counts(3, 4, 2)];
    let mismatch = check_uniform(&files).unwrap_err();
    let (error, hint) = mismatch.describe(&paths(3), &files, None);
    assert_eq!(
        error,
        "input file \"/in/p2\" (file 2 of 3) frame 1 holds 3 records, not 4: every frame but \
         the last of the whole input holds the records of frame 0 of \"/in/p1\""
    );
    assert_eq!(
        hint.as_deref(),
        Some(
            "End every file but the last at a whole frame, e.g. join the next file onto this \
             one: seekzstdsep cat --from 0 --cnt 40 '/in/p3' | seekzstdsep append --copy \
             --records-per-frame 4 '/in/p2', and drop /in/p3 from the files INPUT matches."
        )
    );
}

#[test]
fn the_commands_of_a_hint_take_each_path_as_one_word() {
    let paths = [PathBuf::from("/in/part 1's.csv"), PathBuf::from("/in/p;2")];
    let hint = |files: &[FileCounts]| {
        let mismatch = check_uniform(files).unwrap_err();
        mismatch.describe(&paths, files, None).1.unwrap()
    };
    // joined onto, and rewritten
    let join = hint(&[counts(3, 4, 3), counts(2, 4, 2)]);
    assert_eq!(
        join,
        "End every file but the last at a whole frame, e.g. join the next file onto this one: \
         seekzstdsep cat --from 0 --cnt 24 '/in/p;2' | seekzstdsep append --copy \
         --records-per-frame 4 '/in/part 1'\\''s.csv', and drop /in/p;2 from the files INPUT \
         matches."
    );
    let rewrite = hint(&[counts(3, 4, 4), counts(2, 5, 5)]);
    assert_eq!(
        rewrite,
        "Write the file again with 4 records a frame: seekzstdsep cat --from 0 --cnt 40 \
         '/in/p;2' | seekzstdsep convert -c 4 -k > <new>"
    );
}

#[test]
fn an_input_file_is_named_with_its_number_from_1_of_all() {
    let name = input_file(Path::new("/in/p2"), 1, 3);
    assert_eq!(name, "input file \"/in/p2\" (file 2 of 3)");
}

#[test]
fn a_file_off_frame_0_s_count_is_told_to_be_written_again() {
    let files = [counts(3, 4, 4), counts(3, 5, 2)];
    let mismatch = check_uniform(&files).unwrap_err();
    let (error, hint) = mismatch.describe(&paths(2), &files, None);
    assert_eq!(
        error,
        "input file \"/in/p2\" (file 2 of 2) frame 0 holds 5 records, not 4: every frame but \
         the last of the whole input holds the records of frame 0 of \"/in/p1\""
    );
    let rewrite = "Write the file again with 4 records a frame: seekzstdsep cat --from 0 \
                   --cnt 48 '/in/p2' | seekzstdsep convert -c 4 -k > <new>";
    assert_eq!(hint.as_deref(), Some(rewrite));
    // too long a last frame: the same
    let files = [counts(3, 4, 4), counts(3, 4, 6)];
    let (_, hint) = check_uniform(&files)
        .unwrap_err()
        .describe(&paths(2), &files, None);
    let rewrite = rewrite.replace("--cnt 48", "--cnt 56");
    assert_eq!(hint.as_deref(), Some(rewrite.as_str()));
}

/// The records `cat` takes in `hint`: its `--cnt`.
fn cnt(hint: &str) -> u64 {
    let (_, after) = hint.split_once("--cnt ").unwrap();
    after.split(' ').next().unwrap().parse().unwrap()
}

#[test]
fn the_cat_of_a_hint_takes_a_middle_frame_of_more_records_whole() {
    // frames of 4, 6 and 5 records: the last one over P, written again
    let files = [file(&[4, 6, 5])];
    let (_, rewrite) = check_uniform(&files)
        .unwrap_err()
        .describe(&paths(1), &files, None);
    // a short end, and the next file of 4, 6 and 2 records joined on
    let files = [file(&[4, 4, 3]), file(&[4, 6, 2])];
    let (_, join) = check_uniform(&files)
        .unwrap_err()
        .describe(&paths(2), &files, None);
    // (--cnt, the records of the file cat reads)
    let taken = [(cnt(&rewrite.unwrap()), 15), (cnt(&join.unwrap()), 12)];
    assert!(
        taken.iter().all(|(cnt, records)| cnt >= records),
        "{taken:?}"
    );
}

#[test]
fn a_tail_and_an_empty_frame_are_named_and_fixed_length_commands_name_the_stride() {
    let tail = FileCounts {
        tail_bytes: 5,
        ..counts(3, 4, 4)
    };
    let files = [tail, counts(1, 4, 4)];
    let (error, hint) = check_uniform(&files)
        .unwrap_err()
        .describe(&paths(2), &files, Some(16));
    assert_eq!(
        error,
        "input file \"/in/p1\" ends with 5 bytes that are no whole record"
    );
    // cat reads the bytes of its whole records, a byte a record
    assert_eq!(
        hint.as_deref(),
        Some(
            "Write the file again with 4 records a frame: seekzstdsep cat --finder fixed \
             --finder-arg 1 --from 0 --cnt 43 '/in/p1' | seekzstdsep convert --finder fixed \
             --finder-arg 16 -c 4 -k > <new>"
        )
    );

    let empty = FileCounts {
        empty_frame: Some(2),
        ..counts(3, 4, 4)
    };
    let files = [counts(3, 4, 4), empty];
    let (error, hint) = check_uniform(&files)
        .unwrap_err()
        .describe(&paths(2), &files, Some(16));
    assert_eq!(error, "input file \"/in/p2\" frame 2 is empty");
    assert_eq!(
        hint.as_deref(),
        Some(
            "Write the file again with 4 records a frame: seekzstdsep cat --finder fixed \
             --finder-arg 16 --from 0 --cnt 48 '/in/p2' | seekzstdsep convert --finder fixed \
             --finder-arg 16 -c 4 -k > <new>"
        )
    );
}

/// Files of 3, 2 and 4 frames: the frames 0-2, 3-4 and 5-8 of all of them.
fn three_files() -> Inputs {
    let files = [counts(3, 4, 4), counts(2, 4, 4), counts(4, 4, 1)];
    Inputs::new(paths(3), &files)
}

#[test]
fn a_frame_of_all_the_files_is_found_in_its_file() {
    let inputs = three_files();
    assert_eq!(inputs.files(), 3);
    assert_eq!(inputs.frames(), 9);
    // the files' bytes: 12, 8 and 13 records of 4 bytes
    assert_eq!(inputs.total_bytes(), 4 * (12 + 8 + 13));
    assert_eq!(inputs.path(1), Path::new("/in/p2"));
    // the first and the last frame, and either side of each boundary
    let located: Vec<(usize, usize)> = [0, 2, 3, 4, 5, 8]
        .into_iter()
        .map(|frame| inputs.locate(frame))
        .collect();
    assert_eq!(located, [(0, 0), (0, 2), (1, 0), (1, 1), (2, 0), (2, 3)]);
}

#[test]
fn a_worker_starts_at_the_first_file_of_its_frames_past_the_skip() {
    let inputs = three_files();
    let first = |frames: Range<usize>, skip| inputs.first_file(frames, 4, skip);
    assert_eq!(first(0..3, 0), (0, 0));
    assert_eq!(first(2..6, 0), (0, 0));
    assert_eq!(first(3..5, 0), (1, 3));
    assert_eq!(first(4..9, 0), (1, 3));
    // the first file's frames skipped: the next
    assert_eq!(first(2..6, 3 * 4), (1, 3));
    // none of its frames read, all skipped or none: the file of its end
    assert_eq!(first(0..3, 3 * 4), (1, 3));
    assert_eq!(first(6..6, 0), (2, 5));
    assert_eq!(first(9..9, 0), (3, 9));
}

/// A new empty directory of the test's own, named `name`.
fn glob_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ppbl-glob-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn an_input_is_a_glob_only_with_a_glob_character_naming_no_file() {
    let dir = glob_dir("plain");
    File::create(dir.join("a[1].csv")).unwrap();
    let path = |name: &str| format!("{}/{name}", dir.display());
    let got = [
        // none of `*`, `?` and `[`: one file, there or not
        is_glob(&path("none.csv")),
        // a file of that name, with one
        is_glob(&path("a[1].csv")),
        is_glob(&path("none-*.csv")),
        is_glob(&path("none-?.csv")),
        is_glob(&path("none-[12].csv")),
        // relative: pg_bulkload's to refuse
        is_glob("part-*.csv"),
    ];
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(got, [false, false, true, true, true, false]);
}

#[test]
fn an_input_without_a_glob_character_is_one_file_unlooked_up() {
    // root searches any directory: the case is another user's
    if rustix::process::geteuid().is_root() {
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let dir = glob_dir("unsearched");
    let shut = dir.join("shut");
    std::fs::create_dir(&shut).unwrap();
    std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o000)).unwrap();
    let got = is_glob(&format!("{}/x.csv", shut.display()));
    std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    // pg_bulkload's ERROR of the file it does not open, not "matches no file"
    assert!(!got);
}

#[test]
fn a_glob_matches_its_files_in_the_order_of_their_numbers() {
    let dir = glob_dir("order");
    let names = [
        "part-10.csv",
        "part-2.csv",
        "part-02.csv",
        "part-1.csv",
        "part-18446744073709551616.csv",
        "part-18446744073709551615.csv",
        "part-1b.csv",
        "part-1-9.csv",
        ".part-3.csv",
        "part-5.txt",
    ];
    for name in names {
        File::create(dir.join(name)).unwrap();
    }
    std::fs::create_dir(dir.join("part-4.csv")).unwrap();
    let glob = |pattern: &str| glob_inputs(&format!("{}/{pattern}", dir.display()));
    let named = |paths: Vec<PathBuf>| {
        let name = |p: &PathBuf| p.file_name().unwrap().to_str().unwrap().to_string();
        paths.iter().map(name).collect::<Vec<_>>()
    };
    // part-02 and part-2 the same number, a byte at a time whole; past 2^64
    // as well; neither .part-3 nor the directory part-4
    assert_eq!(
        named(glob("part-*.csv").unwrap()),
        [
            "part-1-9.csv",
            "part-1.csv",
            "part-1b.csv",
            "part-02.csv",
            "part-2.csv",
            "part-10.csv",
            "part-18446744073709551615.csv",
            "part-18446744073709551616.csv",
        ]
    );
    // a `.` the pattern writes matches one
    assert_eq!(named(glob(".part-*").unwrap()), [".part-3.csv"]);
    // nor does a directory on the way that begins with `.`
    for sub in ["sub", ".sub"] {
        std::fs::create_dir(dir.join(sub)).unwrap();
        File::create(dir.join(sub).join("x.csv")).unwrap();
    }
    assert_eq!(glob("*/x.csv"), Ok(vec![dir.join("sub/x.csv")]));
    assert_eq!(glob("none-*.csv"), Ok(vec![]));
    assert_eq!(
        glob("part-[.csv"),
        Err(GlobError::Pattern("invalid range pattern"))
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_glob_through_a_directory_that_does_not_read_is_refused() {
    // root reads any directory: the case is another user's
    if rustix::process::geteuid().is_root() {
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let dir = glob_dir("unread");
    // a/shut, and b/.shut beside b/sub/x.csv: a `*` does not enter .shut
    let (shut, hidden) = (dir.join("a/shut"), dir.join("b/.shut"));
    std::fs::create_dir_all(dir.join("b/sub")).unwrap();
    std::fs::write(dir.join("b/sub/x.csv"), "").unwrap();
    let mode = |m: u32| {
        for d in [&shut, &hidden] {
            std::fs::create_dir_all(d).unwrap();
            std::fs::set_permissions(d, std::fs::Permissions::from_mode(m)).unwrap();
        }
    };
    mode(0o000);
    let matched = |p: &str| glob_inputs(&format!("{}/{p}", dir.display()));
    let got = [
        matched("a/shut/*.csv"),
        matched("a/*/*.csv"),
        matched("b/*/*.csv"),
        matched("b/.*/*.csv"),
    ];
    mode(0o700);
    std::fs::remove_dir_all(&dir).unwrap();
    let refused = |d: &Path| Err(GlobError::Dir(d.to_path_buf(), libc::EACCES));
    let expected = [
        refused(&shut),
        refused(&shut),
        Ok(vec![dir.join("b/sub/x.csv")]),
        refused(&hidden),
    ];
    assert_eq!(got, expected);
}

#[test]
fn a_glob_matches_a_path_as_it_matches_files() {
    let pattern = "/out/part-*.csv";
    assert!(glob_matches(pattern, "/out/part-x.csv"));
    assert!(glob_matches(pattern, "/out/part-.csv"));
    assert!(!glob_matches(pattern, "/out/part-x.log"));
    // no `/`, and no `.` that begins a name
    assert!(!glob_matches(pattern, "/out/part-x/y.csv"));
    assert!(!glob_matches("/out/*.csv", "/out/.x.csv"));
    assert!(glob_matches("/out/.*.csv", "/out/.x.csv"));
}

#[test]
fn the_files_are_tbl_all_or_none() {
    let paths = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();
    assert_eq!(
        tbl_suffix(&paths(&["/in/a.tbl.seek.zst", "/in/b.tbl.seek.zst"])),
        Ok(true)
    );
    assert_eq!(
        tbl_suffix(&paths(&["/in/a.csv.seek.zst", "/in/b.seek.zst"])),
        Ok(false)
    );
    // the first file named otherwise than the first
    assert_eq!(
        tbl_suffix(&paths(&[
            "/in/a.tbl.seek.zst",
            "/in/b.tbl.seek.zst",
            "/in/c.csv.seek.zst"
        ])),
        Err(2)
    );
    assert_eq!(
        tbl_suffix(&paths(&["/in/a.csv.seek.zst", "/in/b.tbl.seek.zst"])),
        Err(1)
    );
}

/// The bytes a frame is cut near, and the records of the whole input: no
/// multiple of a frame's, so that its last frame is short.
const TARGET: usize = 64;
const RECORDS: usize = 203;

/// A seek.zst in the temp dir, removed when the test ends.
struct Seek(PathBuf);

impl Drop for Seek {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Records `records` written as seekzstdsep does, every frame holding frame
/// 0's records, cut near `target` bytes: lines of 8 bytes, or fixed-length
/// records of `stride` bytes, the same 8.
fn write(name: &str, records: Range<usize>, target: usize, stride: Option<u32>) -> Seek {
    let path = std::env::temp_dir().join(format!(
        "ppbl-inputs-{name}-{}.seek.zst",
        std::process::id()
    ));
    let data: Vec<u8> = records
        .flat_map(|k| format!("{k:07}\n").into_bytes())
        .collect();
    let mut file = File::create(&path).unwrap();
    // the library's bound on unprocessed data, target times this, has to
    // hold its 32768-byte read buffer
    match stride {
        Some(n) => seekzstdsep::convert_records_to_seekable_zst_reader_with_opts(
            &data[..],
            &mut file,
            target,
            true,
            seekzstdsep::find::by_fixed(n as usize),
            Some(1024),
            None,
        ),
        None => seekzstdsep::convert_to_seekable_zst_reader(
            &data[..],
            &mut file,
            target,
            true,
            b"\n",
            Some(1024),
        ),
    }
    .unwrap();
    Seek(path)
}

/// Fixed-length records of 8 bytes, frame `f` holding `counts[f]` (two
/// frames or more): written as frame 0 and a frame of one record, and the
/// rest appended a frame at a time, as `seekzstdsep append --records-per-frame
/// <count> --trust-records-per-frame` cuts the last frame again with them.
fn uneven(name: &str, counts: &[usize]) -> Seek {
    let path = std::env::temp_dir().join(format!(
        "ppbl-inputs-{name}-{}.seek.zst",
        std::process::id()
    ));
    let records = |from: usize, to: usize| -> Vec<u8> {
        (from..to)
            .flat_map(|k| format!("{k:07}\n").into_bytes())
            .collect()
    };
    let mut written = counts[0] + 1;
    seekzstdsep::convert_records_to_seekable_zst_reader_with_opts(
        &records(0, written)[..],
        &mut File::create(&path).unwrap(),
        8 * counts[0],
        true,
        seekzstdsep::find::by_fixed(8),
        Some(4096),
        None,
    )
    .unwrap();
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    for (f, &count) in counts.iter().enumerate().skip(1) {
        // the frame of one record and these: a frame of `count` and one
        // record again, or, the last, `count`
        let added = if f + 1 == counts.len() {
            count - 1
        } else {
            count
        };
        let trusted = seekzstdsep::AppendOptions::new()
            .trust_records_per_frame(true)
            .with_finder(seekzstdsep::find::by_fixed(8));
        seekzstdsep::append_records_with_opts(
            &mut file,
            &records(written, written + added)[..],
            b"\n",
            seekzstdsep::OnMissingSeparator::Refuse,
            0,
            Some(count),
            trusted,
        )
        .unwrap();
        written += added;
    }
    let table = FrameReader::open_with(&path, Some(8))
        .unwrap()
        .table()
        .clone();
    let sizes: Vec<u32> = (0..table.len()).map(|i| table.frame(i).size).collect();
    let wanted: Vec<u32> = counts.iter().map(|&c| 8 * c as u32).collect();
    assert_eq!(sizes, wanted, "{name}: the frames are not as asked");
    Seek(path)
}

fn paths_of(files: &[Seek]) -> Vec<PathBuf> {
    files.iter().map(|f| f.0.clone()).collect()
}

/// The input as one file and as three cut from it at frames: its first 3
/// frames, the next 2 and the rest.  `p` is the records of a frame.
struct Split {
    one: Seek,
    three: Vec<Seek>,
    p: usize,
}

impl Split {
    fn new(name: &str, stride: Option<u32>) -> Split {
        let one = write(&format!("{name}-one"), 0..RECORDS, TARGET, stride);
        let mut reader = FrameReader::open_with(&one.0, stride).unwrap();
        let p = reader.records_per_frame(b"\n", stride).unwrap() as usize;
        assert!(!RECORDS.is_multiple_of(p) && RECORDS > 6 * p);
        let three = [0..3 * p, 3 * p..5 * p, 5 * p..RECORDS]
            .into_iter()
            .enumerate()
            .map(|(k, records)| write(&format!("{name}-{k}"), records, TARGET, stride))
            .collect();
        Split { one, three, p }
    }

    fn one(&self) -> Vec<PathBuf> {
        vec![self.one.0.clone()]
    }
}

#[test]
fn one_file_opens_as_a_single_input_always_did() {
    for stride in [None, Some(8)] {
        let split = Split::new(&format!("single-{}", stride.unwrap_or(0)), stride);
        let (reader, summary) = InputReader::open(&split.one(), stride).unwrap();
        let mut direct = FrameReader::open_with(&split.one.0, stride).unwrap();
        let per_frame = direct.records_per_frame(b"\n", stride).unwrap();
        let total_records = direct.total_records().unwrap();
        let table = direct.table();
        let want = InputSummary {
            frames: table.len(),
            per_frame,
            total_records,
            total_bytes: table.total_bytes(),
            max_frame_bytes: table.max_frame_bytes(),
            tail_bytes: direct.tail_bytes(),
        };
        assert_eq!(summary, want);
        assert_eq!(total_records, RECORDS as u64);
        assert_eq!(reader.frames(), want.frames);
        assert_eq!(reader.total_bytes(), want.total_bytes);
        assert_eq!(reader.inputs().files(), 1);
        // the open read frame 0, as the single input's
        assert_eq!(reader.stats().frames, direct.stats().frames);
    }
}

#[test]
fn three_files_read_as_the_one_they_were_cut_from() {
    for stride in [None, Some(8)] {
        let split = Split::new(&format!("same-{}", stride.unwrap_or(0)), stride);
        let (_, one) = InputReader::open(&split.one(), stride).unwrap();
        let (mut reader, three) = InputReader::open(&paths_of(&split.three), stride).unwrap();
        assert_eq!(three, one);
        assert_eq!(reader.frames(), one.frames);
        assert_eq!(reader.total_bytes(), one.total_bytes);
        assert_eq!(reader.inputs().files(), 3);
        // each file was opened, its frame 0 read, and closed
        assert_eq!(reader.stats().frames, 3);
        let mut direct = FrameReader::open_with(&split.one.0, stride).unwrap();
        let (mut want, mut got) = ((Vec::new(), Vec::new()), (Vec::new(), Vec::new()));
        for i in 0..one.frames {
            direct
                .read_records_into(i, &mut want.0, &mut want.1)
                .unwrap();
            reader.read_records_into(i, &mut got.0, &mut got.1).unwrap();
            assert_eq!(got, want, "frame {i}");
            direct.read_into(i, &mut want.0).unwrap();
            reader.read_into(i, &mut got.0).unwrap();
            assert_eq!(got.0, want.0, "frame {i}");
        }
    }
}

#[test]
fn a_worker_opens_each_file_once_reading_its_frames_in_order() {
    let split = Split::new("opens", None);
    let (reader, summary) = InputReader::open(&paths_of(&split.three), None).unwrap();
    let mut worker = InputReader::attach(reader.inputs().clone(), None);
    assert_eq!(worker.stats().frames, 0);
    let mut bytes = Vec::new();
    for i in 3..summary.frames {
        worker.read_into(i, &mut bytes).unwrap();
    }
    // the frames read, and frame 0 of each file opened: the 2nd and the 3rd
    let read = (summary.frames - 3) as u64;
    assert_eq!(worker.stats().frames, read + 2);
    // back in the first file: the 3rd closed, what it read kept
    worker.read_into(0, &mut bytes).unwrap();
    assert_eq!(worker.stats().frames, read + 2 + 2);
}

#[test]
fn open_names_the_first_file_off_frame_0_s_count() {
    let split = Split::new("off", None);
    let p = split.p as u64;
    let refused = |files: &[Seek]| match InputReader::open(&paths_of(files), None).err() {
        Some(InputError::Mismatch(mismatch, counts)) => (mismatch, counts),
        other => panic!("{other:?}"),
    };
    // a file but the last ending short of a whole frame
    let short = [
        write("off-short-0", 0..3 * split.p - 2, TARGET, None),
        write("off-short-1", 3 * split.p - 2..RECORDS, TARGET, None),
    ];
    let (mismatch, counts) = refused(&short);
    assert_eq!(
        mismatch,
        Mismatch::Count {
            file: 0,
            frame: 2,
            actual: p - 2
        }
    );
    assert_eq!(counts.len(), 2);
    let first = FileCounts {
        frames: 3,
        first: p,
        last: p - 2,
        tail_bytes: 0,
        empty_frame: None,
        middle: None,
        bytes: 8 * (3 * p - 2),
    };
    assert_eq!(counts[0], first);
    // a file of more records a frame than the first file
    let wide = [
        write("off-wide-0", 0..3 * split.p, TARGET, None),
        write("off-wide-1", 3 * split.p..5 * split.p, 2 * TARGET, None),
        write("off-wide-2", 5 * split.p..RECORDS, TARGET, None),
    ];
    let mut reader = FrameReader::open(&wide[1].0).unwrap();
    let wider = reader.records_per_frame(b"\n", None).unwrap();
    assert!(wider > p);
    let (mismatch, counts) = refused(&wide);
    assert_eq!(
        mismatch,
        Mismatch::Count {
            file: 1,
            frame: 0,
            actual: wider
        }
    );
    assert_eq!((counts.len(), counts[1].first), (3, wider));
    // a file that does not open
    let missing = vec![
        split.one.0.clone(),
        std::env::temp_dir().join("ppbl-inputs-missing.seek.zst"),
    ];
    match InputReader::open(&missing, None).err() {
        Some(InputError::Open { file: 1, .. }) => {}
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_fixed_length_middle_frame_off_frame_0_s_count_is_named_before_the_load() {
    // file 0's frame 1 holds 5 records, not frame 0's 4: read as 5, the
    // records of frame 2 on would be numbered one short
    let files = [uneven("middle-0", &[4, 5, 4]), uneven("middle-1", &[4, 2])];
    let off = Mismatch::Count {
        file: 0,
        frame: 1,
        actual: 5,
    };
    // the list, and the file alone as the single input
    for paths in [paths_of(&files), paths_of(&files[..1])] {
        match InputReader::open(&paths, Some(8)).err() {
            Some(InputError::Mismatch(mismatch, _)) => assert_eq!(mismatch, off),
            other => panic!("{} file(s): {other:?}", paths.len()),
        }
    }
}

#[test]
fn a_single_input_s_middle_frame_off_frame_0_s_count_names_no_file_of_all() {
    // its ERROR as a single CSV input's middle frame read off P
    let file = uneven("single-middle", &[4, 5, 4]);
    let paths = paths_of(std::slice::from_ref(&file));
    let (mismatch, files) = match InputReader::open(&paths, Some(8)).err() {
        Some(InputError::Mismatch(mismatch, files)) => (mismatch, files),
        other => panic!("{other:?}"),
    };
    let (error, _) = mismatch.describe(&paths, &files, Some(8));
    assert_eq!(
        error,
        format!(
            "input file \"{}\" frame 1 holds 5 records, not 4: every frame but the last holds \
             the records of frame 0",
            paths[0].display()
        )
    );
}

/// What the walk of `frames` past `skip` records, `first` kept, gives its
/// `f`: each frame, its first record, its bytes and its record ends.
macro_rules! walked {
    ($reader:expr, $frames:expr, $p:expr, $skip:expr, $first:expr) => {{
        let mut got = Vec::new();
        let f = |i: usize, record: u64, bytes: &mut Vec<u8>, ends: &[usize]| {
            got.push((i, record, bytes.clone(), ends.to_vec()))
        };
        let (stop, mut buf) = (|| false, Vec::new());
        $reader
            .walk_records_first($frames, $p, $skip, stop, &mut buf, $first, f)
            .unwrap();
        got
    }};
}

#[test]
fn three_files_walk_as_the_one_they_were_cut_from() {
    for stride in [None, Some(8)] {
        let split = Split::new(&format!("walk-{}", stride.unwrap_or(0)), stride);
        let p = split.p as u64;
        let mut direct = FrameReader::open_with(&split.one.0, stride).unwrap();
        let n = direct.table().len();
        let (mut single, _) = InputReader::open(&split.one(), stride).unwrap();
        let (mut three, _) = InputReader::open(&paths_of(&split.three), stride).unwrap();
        // the files hold frames 0..3, 3..5 and 5..n: ranges across them, and
        // SKIPs ending before, at and after the first frame of a file
        let ranges = [0..n, 2..6, 3..5, 4..n, 3..3];
        let skips = [0, 3 * p - 1, 3 * p, 3 * p + 1, 5 * p, n as u64 * p];
        for frames in ranges {
            for skip in skips {
                let want = walked!(direct, frames.clone(), p, skip, None);
                let mut worker = InputReader::attach(three.inputs().clone(), stride);
                let got = [
                    walked!(single, frames.clone(), p, skip, None),
                    walked!(three, frames.clone(), p, skip, None),
                    walked!(worker, frames.clone(), p, skip, None),
                ];
                assert_eq!(got, [want.clone(), want.clone(), want], "{frames:?} {skip}");
            }
        }
        assert_eq!(walked!(direct, 0..n, p, 0, None).len(), n);
    }
}

#[test]
fn a_first_frame_kept_carries_into_the_walk_of_three_files() {
    for stride in [None, Some(8)] {
        let split = Split::new(&format!("first-{}", stride.unwrap_or(0)), stride);
        let p = split.p as u64;
        let mut direct = FrameReader::open_with(&split.one.0, stride).unwrap();
        let n = direct.table().len();
        let (mut single, _) = InputReader::open(&split.one(), stride).unwrap();
        let (three, _) = InputReader::open(&paths_of(&split.three), stride).unwrap();
        let kept = |f: &Option<FirstFrame>| {
            let f = f.as_ref()?;
            Some((f.frame(), f.bytes().to_vec(), f.record_ends().to_vec()))
        };
        let cases = [
            (0..n, 0),
            (0..n, 3 * p),
            (2..6, 3 * p + 1),
            (4..n, 0),
            (0..n, n as u64 * p),
        ];
        for (frames, skip) in cases {
            let mut worker = InputReader::attach(three.inputs().clone(), stride);
            let want = direct.first(frames.clone(), p, skip).unwrap();
            for got in [
                single.first(frames.clone(), p, skip).unwrap(),
                worker.first(frames.clone(), p, skip).unwrap(),
            ] {
                assert_eq!(kept(&got), kept(&want), "{frames:?} {skip}");
            }
            let got = worker.first(frames.clone(), p, skip).unwrap();
            let without = walked!(direct, frames.clone(), p, skip, None);
            assert_eq!(walked!(worker, frames.clone(), p, skip, got), without);
        }
    }
}

#[test]
fn a_walk_opens_no_file_it_skips_or_stops_before() {
    let split = Split::new("walk-opens", None);
    let p = split.p as u64;
    let (reader, summary) = InputReader::open(&paths_of(&split.three), None).unwrap();
    let n = summary.frames;
    // the first file all skipped: the 2nd and the 3rd opened, once each
    let mut worker = InputReader::attach(reader.inputs().clone(), None);
    assert_eq!(walked!(worker, 0..n, p, 3 * p, None).len(), n - 3);
    assert_eq!(worker.stats().frames, (n - 3) as u64 + 2);
    // stopped at the end of the 2nd file: the 3rd not opened
    let mut worker = InputReader::attach(reader.inputs().clone(), None);
    let seen = Cell::new(0);
    worker
        .walk_records_first(
            0..n,
            p,
            0,
            || seen.get() == 5,
            &mut Vec::new(),
            None,
            |_, _, _, _| seen.set(seen.get() + 1),
        )
        .unwrap();
    assert_eq!((seen.get(), worker.stats().frames), (5, 5 + 2));
}

#[test]
fn a_worker_reads_no_frame_past_those_its_files_hold_now() {
    let split = Split::new("shrunk", None);
    let p = split.p as u64;
    // the first file alone, frames 0..3, where the leader counted 9; told
    // to start at it
    let first = paths_of(&split.three[..1]);
    let mut worker = InputReader::attach(Inputs::from_file(first, 0, 0), None);
    let got = walked!(worker, 2..5, p, 0, None);
    let frames: Vec<usize> = got.iter().map(|g| g.0).collect();
    assert_eq!(frames, [2]);
    assert_eq!(worker.count_frames().unwrap(), 3);
}

#[test]
fn a_worker_opens_the_files_of_its_frames_from_the_file_it_starts_at() {
    let split = Split::new("from", None);
    let p = split.p as u64;
    let three = paths_of(&split.three);
    let (leader, summary) = InputReader::open(&three, None).unwrap();
    let n = summary.frames;
    let mut direct = FrameReader::open(&split.one.0).unwrap();
    // the files hold frames 0..3, 3..5 and 5..n; no SKIP, or the first file's
    for skip in [0, 3 * p + 1] {
        for asked in 1..=4 {
            // where the leader says each worker starts, all asked registered
            let starts: Vec<(usize, usize)> = (0..asked)
                .map(|w| leader.inputs().first_file(share(n, w, asked), p, skip))
                .collect();
            for loading in 1..=asked {
                for (w, &(file, start)) in starts.iter().enumerate().take(loading) {
                    let case = format!("{skip} {asked} {loading} {w}");
                    let frames = share(n, w, loading);
                    let inputs = Inputs::from_file(three.clone(), file, start);
                    let mut worker = InputReader::attach(inputs.clone(), None);
                    let got = walked!(worker, frames.clone(), p, skip, None);
                    let alone = walked!(direct, frames.clone(), p, skip, None);
                    assert_eq!(got, alone, "{case}");
                    // frame 0 of each file opened: those of its frames, and of
                    // fewer loading than asked those from the one it starts at
                    let files: BTreeSet<usize> =
                        got.iter().map(|g| leader.inputs().locate(g.0).0).collect();
                    let before = files.first().map_or(0, |&first| first - file);
                    assert!(loading < asked || before == 0, "{case}");
                    let opened = (got.len() + files.len() + before) as u64;
                    assert_eq!(worker.stats().frames, opened, "{case}");
                    // its first frame kept, the same
                    let mut sampled = InputReader::attach(inputs, None);
                    let first = sampled.first(frames.clone(), p, skip).unwrap();
                    assert_eq!(walked!(sampled, frames.clone(), p, skip, first), got);
                    assert_eq!(sampled.stats().frames, opened, "{case}");
                    // the worker of the last frames has counted all the files'
                    if frames.end == n {
                        assert_eq!(worker.count_frames().unwrap(), n, "{case}");
                        assert_eq!(worker.stats().frames, opened, "{case}");
                    }
                }
            }
        }
    }
}

#[test]
fn a_file_that_does_not_open_in_a_walk_names_its_frame_of_all_the_files() {
    let split = Split::new("gone", None);
    let p = split.p as u64;
    let (reader, summary) = InputReader::open(&paths_of(&split.three), None).unwrap();
    std::fs::remove_file(&split.three[1].0).unwrap();
    let mut worker = InputReader::attach(reader.inputs().clone(), None);
    let mut walked = Vec::new();
    let failed = worker.walk_records_first(
        0..summary.frames,
        p,
        0,
        || false,
        &mut Vec::new(),
        None,
        |i, _, _, _| walked.push(i),
    );
    assert_eq!(walked, [0, 1, 2]);
    assert_eq!(failed.err().map(|e| e.0), Some(3));
    let mut worker = InputReader::attach(reader.inputs().clone(), None);
    let failed = worker.first(0..summary.frames, p, 3 * p + 1);
    assert_eq!(failed.err().map(|e| e.0), Some(3));
}

#[test]
fn record_bytes_of_three_files_read_a_record_of_any_of_them() {
    let split = Split::new("bytes", None);
    let p = split.p;
    let (reader, summary) = InputReader::open(&paths_of(&split.three), None).unwrap();
    let mut one = RecordBytes::open(&split.one.0).unwrap();
    let inputs = reader.inputs().clone();
    let mut three = RecordBytes::from_inputs(reader);
    // the files it reads, for an ERROR to name the one of a frame
    assert_eq!(three.inputs(), &inputs);
    // the 2nd file, the 3rd, the last frame, then back in the 1st
    let at = [(3, 8), (5, 0), (summary.frames - 1, 0), (1, 16), (1, 0)];
    for (frame, offset) in at {
        let want = one.at(raw_position(frame, offset), 8).unwrap().to_vec();
        let got = three.at(raw_position(frame, offset), 8).unwrap();
        assert_eq!(got, want, "frame {frame} byte {offset}");
    }
    // records are lines of 8 bytes: the 2nd of frame 3, in the 2nd file
    let record = format!("{:07}\n", 3 * p + 1);
    assert_eq!(three.at(raw_position(3, 8), 8).unwrap(), record.as_bytes());
}
