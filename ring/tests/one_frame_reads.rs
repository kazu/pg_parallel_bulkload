//! Files of one frame, opened and read the way the load does.  Every
//! decompression of a frame reads its compressed bytes from the file again,
//! so the bytes this process reads (`rchar` of /proc/self/io) count them:
//! - the leader checks the files before the load (`InputReader::open`),
//!   asking each its counts;
//! - a reading process (a worker, or the leader of PARALLEL_WORKERS=1, which
//!   opens a list's files again) opens each file and walks its frame.
//!
//! The counter is the process's: this file holds one test.

use std::fs::File;
use std::ops::Range;
use std::path::PathBuf;

use ppbl_ring::frames::inputs::InputReader;
use ppbl_ring::frames::FrameReader;

const LINES: usize = 4000;

/// The bytes this process has read so far.
fn rchar() -> u64 {
    let io = std::fs::read_to_string("/proc/self/io").unwrap();
    io.lines()
        .find_map(|l| l.strip_prefix("rchar: "))
        .unwrap()
        .parse()
        .unwrap()
}

/// How many times `f` reads files of `bytes` bytes in all: what else it
/// reads (the seek tables, /proc/self/io) is far under half of them.
fn reads<T>(bytes: u64, f: impl FnOnce() -> T) -> (u64, T) {
    let before = rchar();
    let out = f();
    ((rchar() - before + bytes / 2) / bytes, out)
}

/// File `k` of `name`: `LINES` lines of digits in one frame, the last
/// ending with `end`; its path and its bytes.
fn write(name: &str, k: u64, end: &[u8]) -> (PathBuf, u64) {
    let mut x = k + 1;
    let mut data = Vec::new();
    for line in 0..LINES {
        for _ in 0..48 {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            data.push(b'0' + ((x >> 33) % 10) as u8);
        }
        data.extend_from_slice(if line + 1 < LINES { b"\n" } else { end });
    }
    let path = std::env::temp_dir().join(format!(
        "ppbl-one-frame-{name}-{k}-{}.csv.seek.zst",
        std::process::id()
    ));
    let mut file = File::create(&path).unwrap();
    seekzstdsep::convert_to_seekable_zst_reader(&data[..], &mut file, 1 << 20, true, b"\n", None)
        .unwrap();
    let bytes = file.metadata().unwrap().len();
    (path, bytes)
}

/// The records of `frames`, walked as a reading process does.
fn walk(reader: &mut InputReader, frames: Range<usize>, per_frame: u64) -> usize {
    let (mut buf, mut records) = (Vec::new(), 0);
    reader
        .walk_records_first(
            frames,
            per_frame,
            0,
            || false,
            &mut buf,
            None,
            |_, _, _, ends| records += ends.len(),
        )
        .unwrap();
    records
}

#[test]
fn a_reader_decompresses_a_lone_frame_once_to_open_it() {
    for (name, end) in [("lf", &b"\n"[..]), ("no-lf", &b""[..])] {
        let files: Vec<_> = (0..3).map(|k| write(name, k, end)).collect();
        let paths: Vec<_> = files.iter().map(|(path, _)| path.clone()).collect();
        let bytes = files.iter().map(|(_, bytes)| bytes).sum();
        // the leader's check: frame 0 counted to open, and again for its
        // last record
        let (n, (leader, summary)) = reads(bytes, || InputReader::open(&paths, None).unwrap());
        assert_eq!(n, 2, "{name}: the leader's check of a list");
        assert_eq!(summary.total_records, 3 * LINES as u64);
        // a list's reader: frame 0 counted to open, and read
        let mut reader = InputReader::attach(leader.inputs().clone(), None);
        let (n, records) = reads(bytes, || walk(&mut reader, 0..3, summary.per_frame));
        assert_eq!(n, 2, "{name}: a list's reader");
        assert_eq!(records, 3 * LINES);
        // a worker's single input: its own reader of the file
        let (path, bytes) = &files[0];
        let (n, records) = reads(*bytes, || {
            let reader = FrameReader::open_with(path, None).unwrap();
            walk(&mut InputReader::from_reader(reader), 0..1, LINES as u64)
        });
        assert_eq!(n, 2, "{name}: a worker's single input");
        assert_eq!(records, LINES);
        for path in paths {
            std::fs::remove_file(path).unwrap();
        }
    }
}
