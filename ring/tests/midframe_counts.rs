//! A seek.zst whose middle frame holds another record count than frame 0's
//! (P), read the way the load reads its input:
//! - the leader opens it, takes P and the total (load.rs `load`),
//! - each worker opens its own reader and takes `SeekTable::share(w, n)`,
//!   the formula of load.rs `worker_run`,
//! - reads its first frame (`FrameReader::first`, as `worker_run`) and walks
//!   its frames (`walk_records_first`, as input.rs `Reader::walk`).
//!
//! The read of every frame but the last starts at the frame's first record
//! and takes P: a frame of fewer would give the next frame's first record
//! again, one of more would leave its last ones out.  The reader stops at
//! that frame with the file (of a list, its place in it), the frame, the
//! records it holds, P and how to write the file again.

use std::fs::File;
use std::ops::Range;
use std::path::{Path, PathBuf};

use ppbl_ring::frames::inputs::InputReader;
use ppbl_ring::frames::{FrameError, FrameReader};

/// Every frame but the last ends with this long record, so that the
/// library's byte target (`FRAME_TARGET`) cuts the frame right after it:
/// the short records before it never reach the target.
const PAD: usize = 80;
const FRAME_TARGET: usize = 64;

/// Frame `f` holds `counts[f]` records, numbered `r00`, `r01`, ... across
/// the file; the last record of every frame but the last is padded with
/// dots to `PAD` bytes.
fn records(counts: &[usize]) -> Vec<Vec<String>> {
    let mut n = 0;
    counts
        .iter()
        .enumerate()
        .map(|(f, &count)| {
            (0..count)
                .map(|k| {
                    let mut r = format!("r{n:02}");
                    n += 1;
                    if k + 1 == count && f + 1 < counts.len() {
                        while r.len() + 1 < PAD {
                            r.push('.');
                        }
                    }
                    r.push('\n');
                    r
                })
                .collect()
        })
        .collect()
}

/// The file of `counts`, its records without padding and its bytes.
fn write(name: &str, counts: &[usize]) -> (PathBuf, Vec<String>, usize) {
    let frames = records(counts);
    let data: String = frames.iter().flatten().map(String::as_str).collect();
    let path = std::env::temp_dir().join(format!(
        "ppbl-midframe-{name}-{}.csv.seek.zst",
        std::process::id()
    ));
    let mut file = File::create(&path).unwrap();
    seekzstdsep::convert_to_seekable_zst_reader(
        data.as_bytes(),
        &mut file,
        FRAME_TARGET,
        false,
        b"\n",
        // the library's bound on unprocessed data, FRAME_TARGET times this,
        // has to hold its 32768-byte read buffer
        Some(1024),
    )
    .unwrap();
    // the frames are the groups asked for: their decompressed sizes
    let table = FrameReader::open(&path).unwrap().table().clone();
    let sizes: Vec<u32> = (0..table.len()).map(|i| table.frame(i).size).collect();
    let wanted: Vec<u32> = frames
        .iter()
        .map(|f| f.iter().map(String::len).sum::<usize>() as u32)
        .collect();
    assert_eq!(sizes, wanted, "{name}: the frames are not as asked");
    let expected = frames.iter().flatten().map(|r| label(r.as_bytes()));
    (path, expected.collect(), data.len())
}

/// A record without its padding and line feed.
fn label(record: &[u8]) -> String {
    String::from_utf8_lossy(record)
        .trim_end_matches('\n')
        .trim_end_matches('.')
        .to_string()
}

/// The records `nworkers` workers read, in order, or the frame whose count
/// stopped them with its ERROR and HINT.
fn load_like(path: &Path, nworkers: usize) -> Result<Vec<String>, (usize, String, String)> {
    let mut leader = FrameReader::open_with(path, None).unwrap();
    let per_frame = leader.records_per_frame(b"\n", None).unwrap();
    leader.total_records().unwrap();
    let off = |(frame, e)| match e {
        FrameError::Count(error, hint) => (frame, error, hint),
        e => panic!("frame {frame}: {e:?}"),
    };
    let mut rows = Vec::new();
    for w in 0..nworkers {
        let mut reader = FrameReader::open_with(path, None).unwrap();
        let frames: Range<usize> = leader.table().share(w, nworkers);
        let first = reader.first(frames.clone(), per_frame, 0).map_err(off)?;
        let mut buf = Vec::new();
        reader
            .walk_records_first(
                frames,
                per_frame,
                0,
                || false,
                &mut buf,
                first,
                |_, _, bytes, ends| {
                    let mut start = 0;
                    for &end in ends {
                        rows.push(label(&bytes[start..end]));
                        start = end;
                    }
                },
            )
            .map_err(off)?;
    }
    Ok(rows)
}

#[test]
fn a_uniform_input_is_read_as_it_is() {
    let (path, expected, _) = write("uniform", &[4, 4, 4, 1]);
    for n in 1..=4 {
        assert_eq!(load_like(&path, n), Ok(expected.clone()), "{n} worker(s)");
    }
    std::fs::remove_file(path).unwrap();
}

/// `counts` with frame 1 off P = 4, read by 1 to 4 workers: the ERROR at
/// frame 1 says the frame holds its `counts[1]` records, not 4.
fn stops_at_frame_1(name: &str, counts: &[usize]) {
    let (path, _, bytes) = write(name, counts);
    let path_name = path.display();
    let stopped = (
        1,
        format!(
            "input file \"{path_name}\" frame 1 holds {} records, not 4: every frame but \
             the last holds the records of frame 0",
            counts[1]
        ),
        format!(
            "Write the file again with 4 records a frame: seekzstdsep cat --from 0 --cnt \
             {bytes} '{path_name}' | seekzstdsep convert -c 4 -k > <new>"
        ),
    );
    for n in 1..=4 {
        assert_eq!(load_like(&path, n), Err(stopped.clone()), "{name}, {n}");
    }
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn a_middle_frame_of_fewer_records_stops_the_read() {
    // read on, frame 1 gives frame 2's first record twice
    stops_at_frame_1("short", &[4, 3, 4, 2]);
}

#[test]
fn a_middle_frame_of_more_records_stops_the_read() {
    // read on, frame 1 leaves its fifth record out
    stops_at_frame_1("long", &[4, 5, 4, 2]);
}

#[test]
fn a_middle_frame_of_a_list_names_its_file_of_all_and_its_records() {
    // the second file's frame 1, frame 3 of both, holds 3 records: frame 0
    // and the last frame of each are what the leader checks, and pass
    let (a, _, _) = write("list-0", &[4, 4]);
    let (b, _, _) = write("list-1", &[4, 3, 4, 2]);
    let (mut reader, summary) = InputReader::open(&[a.clone(), b.clone()], None).unwrap();
    let walked = reader.walk_records_first(
        0..summary.frames,
        summary.per_frame,
        0,
        || false,
        &mut Vec::new(),
        None,
        |_, _, _, _| {},
    );
    match walked {
        Err((3, FrameError::Count(error, _))) => assert_eq!(
            error,
            format!(
                "input file \"{}\" (file 2 of 2) frame 1 holds 3 records, not 4: every frame \
                 but the last holds the records of frame 0",
                b.display()
            )
        ),
        other => panic!("{other:?}"),
    }
    for path in [a, b] {
        std::fs::remove_file(path).unwrap();
    }
}
