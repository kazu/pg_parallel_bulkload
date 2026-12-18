use std::fs::File;
use std::ops::Range;
use std::path::{Path, PathBuf};

use ppbl_ring::exchange::maxalign;
use ppbl_ring::read_ahead::ReadAhead;
use ppbl_ring::runfile::{default_level, RunFileWriter, RunReader};

/// An entry of an image of `size` bytes whose t_info says so, padded.
fn entry(size: usize, fill: u8) -> Vec<u8> {
    let mut e = vec![fill; size];
    e[6..8].copy_from_slice(&(size as u16 | 0x8000).to_ne_bytes());
    e.resize(maxalign(size), 0);
    e
}

/// A merge's file at a path of `name` of 300 entries of 8 to 400 bytes in
/// records of 256 bytes at most.
fn written(name: &str) -> PathBuf {
    let pid = std::process::id();
    let path = std::env::temp_dir().join(format!("ppbl-read-ahead-{pid}-{name}"));
    let out = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .unwrap();
    let mut w = RunFileWriter::create(out, 1 << 16, default_level(), || Ok(())).unwrap();
    let handed: Vec<_> = (0..300).map(|i| entry(8 + i % 50 * 8, i as u8)).collect();
    let entries = handed.iter().map(|e| (e.as_slice(), &[][..]));
    w.append_records(entries, 256).unwrap();
    w.finish().unwrap();
    path
}

/// What `RunReader::read_records` reads of `frames` into a buffer of `len`
/// bytes: the frames left and the bytes.
fn read_now(path: &Path, frames: Range<usize>, len: usize) -> (Range<usize>, Vec<u8>) {
    let mut reader = RunReader::open_records(path, 0).unwrap();
    let (mut frames, mut buf) = (frames, vec![0; len]);
    let read = reader.read_records(&mut frames, &mut buf).unwrap();
    buf.truncate(read);
    (frames, buf)
}

#[test]
fn asks_read_what_read_records_reads_in_the_order_asked() {
    let path = written("order");
    let frames = RunReader::open_records(&path, 0)
        .unwrap()
        .find_records(0, 0);
    assert!(frames.len() > 20);
    let asks = [
        (7, 0..frames.end, 1000),
        (3, 5..frames.end, 600),
        (9, 0..3, 4000),
    ];
    let files = vec![RunReader::open_records(&path, 0).unwrap()];
    let ahead = ReadAhead::start(files).unwrap();
    for (key, frames, len) in asks.clone() {
        ahead.ask(key, 0, frames, vec![0; len]);
    }
    for (key, frames, len) in asks {
        let got = ahead.next().unwrap();
        let got_len = *got.read.as_ref().unwrap();
        assert_eq!(got.key, key);
        let (left, bytes) = read_now(&path, frames, len);
        assert_eq!((got.frames, &got.buf[..got_len]), (left, &bytes[..]));
    }
    // the files back, to read on
    let mut files = ahead.finish().unwrap();
    assert_eq!(files.len(), 1);
    let mut at = frames.end - 1..frames.end;
    let mut last = vec![0; files[0].record_bytes(at.start)];
    files[0].read_records(&mut at, &mut last).unwrap();
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn an_ask_of_a_buffer_smaller_than_its_first_record_reads_that_record() {
    let path = written("small");
    let reader = RunReader::open_records(&path, 0).unwrap();
    let first = reader.record_bytes(0);
    assert!(first > 64);
    let ahead = ReadAhead::start(vec![reader]).unwrap();
    ahead.ask(2, 0, 0..4, vec![0; 64]);
    let got = ahead.next().unwrap();
    let got_len = *got.read.as_ref().unwrap();
    assert_eq!((got.frames.clone(), got_len), (1..4, first));
    assert_eq!(&got.buf[..got_len], &read_now(&path, 0..4, first).1[..]);
    drop(ahead);
    std::fs::remove_file(&path).unwrap();
}
