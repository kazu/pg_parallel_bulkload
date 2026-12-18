//! The seek table and the frames of a seekzstdsep file, against fixtures
//! written by `seekzstdsep convert --frame-size 8192` (tests/fixtures).

use std::fs::File;
use std::path::PathBuf;

use ppbl_ring::frames::{
    count_records, first_record, raw_frame_offset, raw_position, skipped, FrameError, FrameReader,
    RecordBytes,
};
use seekzstdsep::find::{by_fixed, Boundary};
use seekzstdsep::{RecordReader, RecordReaderOpenOptions};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

#[test]
fn reused_record_buffer() {
    let path = fixture("small.csv.seek.zst");
    let mut leader = FrameReader::open(&path).unwrap();
    let mut worker = FrameReader::open(&path).unwrap();
    let capacity = leader.table().max_frame_bytes() as usize + 1;
    let mut bytes = Vec::with_capacity(capacity);
    let pointer = bytes.as_ptr();
    let mut ends = Vec::new();
    for i in 0..leader.table().len() {
        worker.read_records_into(i, &mut bytes, &mut ends).unwrap();
        let mut expected = Vec::new();
        leader.read_into(i, &mut expected).unwrap();
        assert_eq!(bytes, expected);
        assert_eq!(bytes.as_ptr(), pointer);
        let expected_ends: Vec<_> = bytes
            .iter()
            .enumerate()
            .filter_map(|(i, b)| (*b == b'\n').then_some(i + 1))
            .collect();
        assert_eq!(ends, expected_ends);
    }
}

#[test]
fn fixed_records_leave_the_partial_tail_out_of_iteration() {
    let path = std::env::temp_dir().join(format!("ppbl-fixed-tail-{}.zst", std::process::id()));
    let mut file = File::create(&path).unwrap();
    seekzstdsep::convert_to_seekable_zst_reader(
        &b"abc\ndef\nxx"[..],
        &mut file,
        1024,
        true,
        b"\n",
        None,
    )
    .unwrap();
    let mut reader = FrameReader::open_with(&path, Some(4)).unwrap();
    let mut bytes = Vec::new();
    let mut ends = Vec::new();
    reader.read_records_into(0, &mut bytes, &mut ends).unwrap();
    assert_eq!(bytes, b"abc\ndef\n");
    assert_eq!(ends, [4, 8]);
    reader.read_into(0, &mut bytes).unwrap();
    assert_eq!(bytes, b"abc\ndef\nxx");
    std::fs::remove_file(path).unwrap();
}

#[test]
fn unterminated_records_are_counted_and_not_skipped() {
    for data in [&b"only"[..], &b"one\ntwo"[..]] {
        let path = std::env::temp_dir().join(format!("ppbl-no-lf-{}.zst", std::process::id()));
        let mut file = File::create(&path).unwrap();
        seekzstdsep::convert_to_seekable_zst_reader(data, &mut file, 1024, true, b"\n", None)
            .unwrap();
        let mut reader = FrameReader::open(&path).unwrap();
        let per_frame = reader.records_per_frame(b"\n", None).unwrap();
        let expected = if data == b"only" { 1 } else { 2 };
        assert_eq!(per_frame, expected);
        assert_eq!(count_records(data, b"\n"), expected);
        let first = reader
            .first(0..1, per_frame, expected - 1)
            .unwrap()
            .unwrap();
        assert_eq!(first.bytes(), data);
        std::fs::remove_file(path).unwrap();
    }
}

/// A file of one frame: its count takes the last record, ended or not, in
/// either order the two are asked.
#[test]
fn a_lone_frame_counts_its_last_record_whichever_is_asked_first() {
    for (data, n) in [
        (&b"only"[..], 1),
        (b"one\ntwo", 2),
        (b"one\ntwo\n", 2),
        (b"one\rtwo", 2),
    ] {
        let path = std::env::temp_dir().join(format!("ppbl-lone-{}.zst", std::process::id()));
        let mut file = File::create(&path).unwrap();
        seekzstdsep::convert_to_seekable_zst_reader(data, &mut file, 1024, true, b"\n", None)
            .unwrap();
        let mut leader = FrameReader::open(&path).unwrap();
        assert_eq!(leader.records_per_frame(b"\n", None).unwrap(), n);
        assert_eq!(leader.total_records().unwrap(), n);
        let mut other = FrameReader::open(&path).unwrap();
        assert_eq!(other.total_records().unwrap(), n);
        assert_eq!(other.records_per_frame(b"\n", None).unwrap(), n);
        std::fs::remove_file(path).unwrap();
    }
}

/// A file of one frame: the library's open counts the records of frame 0
/// that end with the separator (`records_per_frame`), so it misses the
/// leader's total by an unended last record, which only a count of the last
/// frame takes; BINARY's total is the whole records the bytes hold.
#[test]
fn a_lone_frame_s_open_count_misses_the_total_by_an_unended_last_record() {
    for (name, data, stride, opened, total) in [
        ("csv ended", &b"a,1\nb,2\n"[..], None, 2, 2),
        ("csv unended", b"a,1\nb,2", None, 1, 2),
        ("tbl ended", b"1|a|\n2|b|\n", None, 2, 2),
        ("tbl unended", b"1|a|\n2|b|", None, 1, 2),
        ("binary", b"abc\ndef\nghi\n", Some(4), 3, 3),
        ("binary with a tail", b"abc\ndef\nxx", Some(4), 2, 2),
    ] {
        let path = std::env::temp_dir().join(format!("ppbl-lone-open-{}.zst", std::process::id()));
        let mut file = File::create(&path).unwrap();
        seekzstdsep::convert_to_seekable_zst_reader(data, &mut file, 1024, true, b"\n", None)
            .unwrap();
        // the boundary FrameReader::open_with opens it with
        let mut opts = RecordReaderOpenOptions::new();
        opts.path = Some(path.clone());
        opts.boundary = Some(match stride {
            Some(n) => Boundary::Finder(Box::new(by_fixed(n as usize))),
            None => Boundary::Separator(b"\n".to_vec()),
        });
        let library = RecordReader::open_with_opts(opts).unwrap();
        assert_eq!(library.frame_count(), 1, "{name}");
        assert_eq!(library.records_per_frame(), opened, "{name}");
        let mut leader = FrameReader::open_with(&path, stride).unwrap();
        assert_eq!(leader.total_records().unwrap(), total, "{name}");
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn empty_separator_count_preserves_the_public_contract() {
    assert_eq!(count_records(b"", b""), 1);
    assert_eq!(count_records(b"abc", b""), 4);
}

#[test]
fn csv_rejects_unterminated_record_split_across_frames() {
    let path = std::env::temp_dir().join(format!("ppbl-split-csv-{}.zst", std::process::id()));
    let data = b"abcdefgh".repeat(4096);
    let mut file = File::create(&path).unwrap();
    seekzstdsep::convert_records_to_seekable_zst_reader_with_opts(
        &data[..],
        &mut file,
        1024,
        true,
        seekzstdsep::find::by_fixed(8),
        Some(128),
        None,
    )
    .unwrap();
    drop(file);

    // The file is valid for fixed records, but its frames split a CSV record.
    let fixed = FrameReader::open_with(&path, Some(8)).unwrap();
    assert!(fixed.table().len() > 1);
    let result = FrameReader::open(&path);
    std::fs::remove_file(path).unwrap();
    assert!(matches!(
        result,
        Err(ppbl_ring::frames::FrameError::Format(
            "CSV records must end at frame boundaries"
        ))
    ));
}

#[test]
fn cr_records_keep_their_counts_across_frames() {
    let path = std::env::temp_dir().join(format!("ppbl-cr-{}.zst", std::process::id()));
    let mut file = File::create(&path).unwrap();
    let data = b"a\rb\r".repeat(10000);
    let finder = memchr::memmem::Finder::new(b"\r");
    seekzstdsep::convert_records_to_seekable_zst_reader_with_opts(
        &data[..],
        &mut file,
        8192,
        true,
        seekzstdsep::find::by_separator(&finder),
        None,
        None,
    )
    .unwrap();
    let mut reader = FrameReader::open(&path).unwrap();
    let frames = reader.table().len();
    assert!(frames > 1);
    let per_frame = reader.records_per_frame(b"\n", None).unwrap();
    let (mut bytes, mut ends) = (Vec::new(), Vec::new());
    reader
        .read_records_into(frames - 1, &mut bytes, &mut ends)
        .unwrap();
    assert_eq!((frames as u64 - 1) * per_frame + ends.len() as u64, 20000);
    let mut all = Vec::new();
    reader
        .walk_records_first(
            0..frames,
            per_frame,
            0,
            || false,
            &mut bytes,
            None,
            |_, _, bytes, _| all.extend_from_slice(bytes),
        )
        .unwrap();
    assert_eq!(all, data);
    std::fs::remove_file(path).unwrap();
}

fn read_all(reader: &mut FrameReader) -> Vec<Vec<u8>> {
    let mut frames = Vec::new();
    for i in 0..reader.table().len() {
        let mut out = Vec::new();
        reader.read_into(i, &mut out).unwrap();
        frames.push(out);
    }
    frames
}

#[test]
fn csv_frames_restore_the_input_and_end_at_records() {
    let original = std::fs::read(fixture("small.csv")).unwrap();
    let mut reader = FrameReader::open(fixture("small.csv.seek.zst")).unwrap();
    let table = reader.table().clone();
    assert_eq!(table.len(), 3);
    assert_eq!(table.total_bytes(), original.len() as u64);
    let frames = read_all(&mut reader);
    assert_eq!(frames.concat(), original);
    for (i, f) in frames.iter().enumerate() {
        assert_eq!(f.len(), table.frame(i).size as usize);
        assert_eq!(f.last(), Some(&b'\n'), "frame {i} ends at a record");
    }
    // the same record count in every frame but the last
    assert_eq!(
        table.max_frame_bytes() as usize,
        frames.iter().map(Vec::len).max().unwrap()
    );
    let counts: Vec<u64> = frames.iter().map(|f| count_records(f, b"\n")).collect();
    assert_eq!(counts[0], 302);
    assert_eq!(counts[1], 302);
    assert_eq!(counts[2], 700 - 2 * 302);
}

#[test]
fn tbl_frames_count_by_the_two_byte_separator() {
    let original = std::fs::read(fixture("small.tbl")).unwrap();
    let mut reader = FrameReader::open(fixture("small.tbl.seek.zst")).unwrap();
    let frames = read_all(&mut reader);
    assert_eq!(frames.len(), 2);
    assert_eq!(frames.concat(), original);
    assert_eq!(count_records(&frames[0], b"|\n"), 553);
    assert_eq!(count_records(&frames[1], b"|\n"), 700 - 553);
    // a lone '|' is a field delimiter, not a record
    assert_eq!(count_records(b"1|a|\n2|b|\n", b"|\n"), 2);
    assert_eq!(count_records(b"", b"|\n"), 0);
}

#[test]
fn a_frame_is_read_again_into_a_reused_buffer() {
    let mut reader = FrameReader::open(fixture("small.csv.seek.zst")).unwrap();
    let mut out = b"stale".to_vec();
    reader.read_into(2, &mut out).unwrap();
    let last = out.clone();
    reader.read_into(0, &mut out).unwrap();
    assert!(out.starts_with(b"1,name1,"));
    reader.read_into(2, &mut out).unwrap();
    assert_eq!(out, last);
}

#[test]
fn shares_cover_the_frames_in_order() {
    let reader = FrameReader::open(fixture("small.csv.seek.zst")).unwrap();
    let table = reader.table();
    assert_eq!(table.share(0, 1), 0..3);
    assert_eq!(table.share(0, 2), 0..1);
    assert_eq!(table.share(1, 2), 1..3);
    // more workers than frames: the extra ones get an empty share
    let shares: Vec<_> = (0..5).map(|w| table.share(w, 5)).collect();
    assert_eq!(shares[0], 0..0);
    assert_eq!(shares[4], 2..3);
    let covered: usize = shares.iter().map(|r| r.len()).sum();
    assert_eq!(covered, 3);
    for w in 1..5 {
        assert_eq!(shares[w - 1].end, shares[w].start);
    }
}

#[test]
fn records_per_frame_is_counted_once_from_frame_zero() {
    let mut csv = FrameReader::open(fixture("small.csv.seek.zst")).unwrap();
    assert_eq!(csv.records_per_frame(b"\n", None).unwrap(), 302);
    assert_eq!(csv.stats().frames, 1);
    let mut tbl = FrameReader::open(fixture("small.tbl.seek.zst")).unwrap();
    assert_eq!(tbl.records_per_frame(b"|\n", None).unwrap(), 553);
    // TYPE = BINARY: the frame's bytes over the record length
    assert_eq!(tbl.records_per_frame(b"|\n", Some(100)).unwrap(), 82);
    assert_eq!(tbl.stats().frames, 2);
}

#[test]
fn record_numbers_and_skipped_frames_are_arithmetic() {
    assert_eq!(first_record(0, 302), 0);
    assert_eq!(first_record(2, 302), 604);
    // SKIP = 302 leaves frame 0 unread, frame 1 is read for its records past it
    assert!(skipped(0, 302, 302));
    assert!(!skipped(1, 302, 302));
    assert!(!skipped(0, 302, 301));
    assert!(skipped(1, 302, 604));
    assert!(!skipped(0, 302, 0));
}

#[test]
fn walk_visits_the_share_in_order_and_stops_when_told() {
    use std::cell::Cell;
    let mut reader = FrameReader::open(fixture("small.csv.seek.zst")).unwrap();
    let mut buf = Vec::new();
    let mut seen = Vec::new();
    reader
        .walk(
            0..3,
            302,
            0,
            || false,
            &mut buf,
            |i, first, bytes| {
                seen.push((i, first, bytes.len()));
            },
        )
        .unwrap();
    assert_eq!(seen, [(0, 0, 8201), (1, 302, 8525), (2, 604, 2712)]);
    assert_eq!(reader.stats().frames, 4);
    assert_eq!(reader.stats().read_ns, 0); // the library reports no separate I/O timer
    assert!(reader.stats().decompress_ns > 0);
    // SKIP past frame 0; the stop (a cut) is asked before each read, so frame 2 is not read
    let visited = Cell::new(0);
    reader
        .walk(
            0..3,
            302,
            302,
            || visited.get() >= 1,
            &mut buf,
            |i, first, _| {
                visited.set(visited.get() + 1);
                assert_eq!((i, first), (1, 302));
            },
        )
        .unwrap();
    assert_eq!(visited.get(), 1);
    assert_eq!(reader.stats().frames, 5);
    // an empty share reads nothing
    reader
        .walk(
            1..1,
            302,
            0,
            || false,
            &mut buf,
            |_, _, _| panic!("no frame"),
        )
        .unwrap();
}

#[test]
fn raw_position_packs_the_frame_and_the_offset() {
    assert_eq!(raw_frame_offset(raw_position(0, 0)), (0, 0));
    assert_eq!(raw_frame_offset(raw_position(7, 1234)), (7, 1234));
    assert_eq!(
        raw_frame_offset(raw_position(u32::MAX as usize, u32::MAX as usize)),
        (u32::MAX as usize, u32::MAX as usize)
    );
}

#[test]
fn record_bytes_are_read_back_by_position() {
    let original = std::fs::read(fixture("small.csv")).unwrap();
    let mut rb = RecordBytes::open(fixture("small.csv.seek.zst")).unwrap();
    // record 302 is the first of frame 1: its bytes in the input are at 8201
    let line = b"303,name303,\"quoted, 303\",2\n";
    assert_eq!(&original[8201..8201 + line.len()], line);
    assert_eq!(rb.at(raw_position(1, 0), line.len()).unwrap(), line);
    // a later record of the same frame, then one of another frame
    let next = rb.at(raw_position(1, line.len()), 4).unwrap().to_vec();
    assert_eq!(next, b"304,");
    assert_eq!(rb.at(raw_position(0, 0), 8).unwrap(), b"1,name1,");
    match rb.at(raw_position(2, 2712), 1) {
        Err(FrameError::Format(what)) => assert_eq!(what, "a record inside its frame"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_plain_file_is_not_a_seek_table() {
    match FrameReader::open(fixture("small.csv")).map(|_| ()) {
        Err(FrameError::Library(_)) => {}
        other => panic!("{other:?}"),
    }
    match FrameReader::open(fixture("missing.seek.zst")).map(|_| ()) {
        Err(FrameError::Io(errno)) => assert_eq!(errno, libc::ENOENT),
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_empty_input_returns_the_library_error() {
    assert!(matches!(FrameReader::open(fixture("empty.csv.seek.zst")),
        Err(FrameError::Library(message)) if message.contains("no record ends in frame 0")));
}

#[test]
fn fixed_records_are_counted_by_their_length_and_the_tail_is_left() {
    // 1,000 records of 35 bytes and a 3-byte tail, as TYPE = BINARY reads them
    let mut reader = FrameReader::open_with(fixture("small.fixed.seek.zst"), Some(35)).unwrap();
    assert_eq!(reader.table().total_bytes(), 35_003);
    assert_eq!(reader.records_per_frame(b"", Some(35)).unwrap(), 235);
    let last = reader.table().len() - 1;
    let mut buf = Vec::new();
    reader.read_into(last, &mut buf).unwrap();
    assert_eq!(buf.len() % 35, 3);
    assert!(buf.ends_with(b"cut"));
}

#[test]
fn fixed_records_are_totalled_without_their_tail() {
    // pg_bulkload loads the 1,000 whole records, warning of the 3 bytes after them
    let mut reader = FrameReader::open_with(fixture("small.fixed.seek.zst"), Some(35)).unwrap();
    assert_eq!(reader.total_records().unwrap(), 1000);
    assert_eq!(reader.tail_bytes(), 3);
}

#[test]
fn lines_have_no_tail() {
    let reader = FrameReader::open(fixture("small.csv.seek.zst")).unwrap();
    assert_eq!(reader.tail_bytes(), 0);
}

#[test]
fn empty_fixed_input_returns_the_library_error() {
    assert!(
        matches!(FrameReader::open_with(fixture("empty.csv.seek.zst"), Some(35)),
        Err(FrameError::Library(message)) if message.contains("no record ends in frame 0"))
    );
}

#[test]
fn an_extent_is_a_claims_th_of_the_share_within_bounds() {
    use ppbl_ring::frames::extent_blocks;
    // 256 MiB by one worker, 64 claims: 512 pages (4 MiB) an extent
    assert_eq!(extent_blocks(256 << 20, 8192, 64, 128, 1024), 512);
    // 16 MiB: below the minimum
    assert_eq!(extent_blocks(16 << 20, 8192, 64, 128, 1024), 128);
    // 4 GiB over 8 workers: 1024 pages, the buffer's bound
    assert_eq!(extent_blocks(4 << 30 >> 3, 8192, 64, 128, 1024), 1024);
    assert_eq!(extent_blocks(0, 8192, 64, 128, 1024), 128);
    assert_eq!(extent_blocks(256 << 20, 8192, 0, 128, 1024), 1024);
}
