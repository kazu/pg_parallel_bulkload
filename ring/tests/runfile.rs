use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use ppbl_ring::exchange::maxalign;
use ppbl_ring::merge_budget::RECORD_BYTES;
use ppbl_ring::runfile::{
    default_level, entry_bytes, entry_span, errno_of, largest_record, map_bytes, range_bounds,
    split_records, EntrySpan, Recency, RunFileName, RunFileWriter, RunReader, BIT_MAP_RANGES,
};

/// An entry as a run file holds it: an image of `size` bytes whose t_info
/// says so (with the null bit set, which the size leaves out), padded, then
/// `keys` with their length when there are any.
fn entry(size: usize, keys: Option<&[u8]>) -> Vec<u8> {
    let mut e = vec![0xa5u8; size];
    e[6..8].copy_from_slice(&(size as u16 | 0x8000).to_ne_bytes());
    e.resize(maxalign(size), 0);
    if let Some(keys) = keys {
        e.extend_from_slice(&(keys.len() as u32).to_ne_bytes());
        e.extend_from_slice(keys);
        e.resize(maxalign(size) + maxalign(4 + keys.len()), 0);
    }
    e
}

#[test]
fn an_entry_without_keys_is_its_padded_image() {
    let e = entry(13, None);
    assert_eq!(
        entry_span(&e, false),
        Some(EntrySpan {
            size: 13,
            keys: 0,
            len: 16
        })
    );
}

#[test]
fn an_entry_with_keys_adds_their_padded_length_and_bytes() {
    let e = entry(16, Some(b"abcde"));
    assert_eq!(
        entry_span(&e, true),
        Some(EntrySpan {
            size: 16,
            keys: 5,
            len: 32
        })
    );
}

#[test]
fn only_the_first_entry_counts() {
    let mut e = entry(24, Some(b"k"));
    e.extend(entry(40, Some(b"longer key")));
    assert_eq!(entry_span(&e, true).map(|s| s.len), Some(32));
}

#[test]
fn bytes_ending_inside_an_entry_are_none() {
    let e = entry(16, Some(b"abcdefgh"));
    for cut in [0, 5, 8, 15, 16, 19, 20, 27] {
        assert_eq!(entry_span(&e[..cut], true), None, "cut at {cut}");
    }
    assert!(entry_span(&e, true).is_some());
    assert_eq!(entry_span(&entry(13, None)[..15], false), None);
}

/// Entries as the writer hands them over: (image, keys).
type Handed = Vec<(Vec<u8>, Vec<u8>)>;

/// `count` entries of varying sizes (with keys of varying lengths when
/// `keyed`, `big` bytes of them every 97th): as a run file holds them, and
/// as the writer hands them over.
fn entries(count: usize, keyed: bool, big: usize) -> (Vec<Vec<u8>>, Handed) {
    let mut written = Vec::new();
    let mut handed = Vec::new();
    for n in 0..count {
        let size = 16 + n % 29;
        let keys: Vec<u8> = if !keyed {
            Vec::new()
        } else if big > 0 && n % 97 == 0 {
            vec![n as u8; big]
        } else {
            (0..(1 + n % 11)).map(|b| b as u8 ^ n as u8).collect()
        };
        let mut e = entry(size, keyed.then_some(keys.as_slice()));
        // tell the entries apart beyond their size
        e[0..4].copy_from_slice(&(n as u32).to_ne_bytes());
        handed.push((e[..size].to_vec(), keys));
        written.push(e);
    }
    (written, handed)
}

fn path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("ppbl-runfile-{}-{name}", std::process::id()))
}

/// A run's pieces: `handed` cut at `cuts` into every range, the empty ones
/// too, each its entries.
type Pieces<'h> = Vec<Vec<(&'h [u8], &'h [u8])>>;

fn pieces<'h>(handed: &'h Handed, cuts: &[usize]) -> Pieces<'h> {
    range_bounds(cuts, handed.len())
        .map(|(start, end)| {
            handed[start..end]
                .iter()
                .map(|(i, k)| (i.as_slice(), k.as_slice()))
                .collect()
        })
        .collect()
}

/// A run's records of `cap` bytes at most, and how many each range is in,
/// as the loader cuts them.
fn records_of(pieces: &Pieces, cap: usize) -> (Vec<u32>, Vec<u32>) {
    let mut records = Vec::new();
    let mut split = |e: &Vec<(&[u8], &[u8])>| {
        let lens = e.iter().map(|(i, k)| entry_bytes(i.len(), k));
        split_records(lens, cap, &mut records)
    };
    let counts = pieces.iter().map(&mut split).collect();
    (records, counts)
}

/// Append a run of `pieces` with `writer`, in records of `cap` bytes at
/// most, marked `continues`: its bytes before compression.
fn append_capped(
    writer: &mut RunFileWriter,
    pieces: &Pieces,
    cap: usize,
    continues: bool,
) -> anyhow::Result<u64> {
    let (records, counts) = records_of(pieces, cap);
    let ranges = pieces.iter().map(|e| e.iter().copied());
    writer.append_run(&records, &counts, continues, ranges)
}

/// Append a run of `pieces` with `writer` as the loader does: its bytes
/// before compression.
fn append(writer: &mut RunFileWriter, pieces: &Pieces) -> u64 {
    append_capped(writer, pieces, RECORD_BYTES, false).unwrap()
}

/// A new run file at `path`, open to read too, as the loader opens one.
fn file(path: &Path) -> File {
    File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .unwrap()
}

/// The bound of a writer whose runs all fit its compression.
const BOUND: usize = 4 << 20;

/// A new writer of a run file at `path`, compressing records of `max_record`
/// bytes at most, at zstd `level`.
fn writer(path: &Path, max_record: usize, level: i32) -> RunFileWriter {
    RunFileWriter::create(file(path), max_record, level, || Ok(())).unwrap()
}

/// The bound of a file whose first run is `first`, as the loader makes it:
/// the records' cap, or the run's largest record when larger.
fn bound_of(first: &Pieces) -> usize {
    let (records, counts) = records_of(first, RECORD_BYTES);
    RECORD_BYTES.max(largest_record(&records, &counts))
}

/// A run file at `path`, `runs` (each `handed` and its cuts) appended one
/// after another at zstd `level`, finished, its bound `bound_of` the first,
/// past which a later run's record goes on by append.
fn write_runs(path: &Path, level: i32, runs: &[(&Handed, &[usize])]) {
    let runs: Vec<Pieces> = runs.iter().map(|(h, c)| pieces(h, c)).collect();
    let mut w = writer(path, bound_of(&runs[0]), level);
    for run in &runs {
        append(&mut w, run);
    }
    w.finish().unwrap();
}

/// What a run file holds of a run's range, read whole.
fn read(reader: &mut RunReader, run: usize, range: usize) -> Vec<u8> {
    let mut got = vec![0u8; reader.bytes(run, range) as usize];
    reader.read(run, range, &mut got).unwrap();
    got
}

/// What a run file holds of a run's range, read a record at a time: each
/// record's bytes.
fn read_records(reader: &mut RunReader, run: usize, range: usize) -> Vec<Vec<u8>> {
    reader
        .find_records(run, range)
        .map(|frame| {
            let mut got = vec![0u8; reader.record_bytes(frame)];
            reader
                .read_records(&mut (frame..frame + 1), &mut got)
                .unwrap();
            got
        })
        .collect()
}

#[test]
fn a_run_file_name_reads_back() {
    let name = RunFileName {
        worker: 7,
        index: 3,
    };
    assert_eq!(name.to_name(), "w7-i3");
    assert_eq!(RunFileName::parse(&name.to_name()), Some(name));
    assert_eq!(RunFileName::parse("w7"), None);
    assert_eq!(RunFileName::parse("w7-i3-f2"), None);
    assert_eq!(RunFileName::parse("w7-k12-b5"), None);
}

#[test]
fn an_empty_range_writes_no_frame() {
    let (_, handed) = entries(1000, false, 0);
    let path = path("frames");
    // 2 + 1 + 4 ranges holding entries, and a bit map a run
    let cuts: [&[usize]; 3] = [&[0, 500, 1000], &[1000, 1000, 1000], &[250, 500, 750]];
    let runs: Vec<(&Handed, &[usize])> = cuts.iter().map(|c| (&handed, *c)).collect();
    write_runs(&path, default_level(), &runs);
    let file = seekzstdsep::RecordReader::open_with(
        path.clone(),
        Box::new(seekzstdsep::find::by_le32_prefix),
    )
    .unwrap();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(file.frame_count(), 3 + 2 + 1 + 4);
}

#[test]
fn range_bounds_are_every_range_the_cuts_make() {
    let r: Vec<_> = range_bounds(&[2, 2, 5], 8).collect();
    assert_eq!(r, vec![(0, 2), (2, 2), (2, 5), (5, 8)]);
    let r: Vec<_> = range_bounds(&[0, 8], 8).collect();
    assert_eq!(r, vec![(0, 0), (0, 8), (8, 8)]);
    assert_eq!(range_bounds(&[], 3).collect::<Vec<_>>(), vec![(0, 3)]);
}

#[test]
fn an_entrys_bytes_are_those_a_run_writes_of_it() {
    let (written, handed) = entries(200, true, 0);
    let path = path("bytes");
    let run = pieces(&handed, &[]);
    let mut w = writer(&path, BOUND, default_level());
    let raw = append(&mut w, &run);
    w.finish().unwrap();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(raw, written.concat().len() as u64);
    for ((image, keys), w) in handed.iter().zip(&written) {
        assert_eq!(entry_bytes(image.len(), keys), w.len());
    }
}

/// Runs of `count` entries cut into 4 ranges three ways (the middle one
/// with an empty range, the last with only one range holding entries),
/// read back by run and range.
fn runs_read_back(name: &str, count: usize, keyed: bool, big: usize) {
    let (written, handed) = entries(count, keyed, big);
    let q = count / 4;
    let cuts: [&[usize]; 3] = [&[q, 2 * q, 3 * q], &[q, q, 3 * q], &[0, 0, count]];
    let path = path(name);
    let runs: Vec<(&Handed, &[usize])> = cuts.iter().map(|c| (&handed, *c)).collect();
    write_runs(&path, default_level(), &runs);
    let expected: Vec<(&[Vec<u8>], &[usize])> = cuts.iter().map(|c| (&written[..], *c)).collect();
    read_back(&path, &expected);
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn runs_with_keys_read_back_by_run_and_range() {
    runs_read_back("keyed", 5000, true, 0);
}

#[test]
fn runs_without_keys_read_back_by_run_and_range() {
    runs_read_back("plain", 5000, false, 0);
}

#[test]
fn entries_wider_than_the_chunk_read_back() {
    runs_read_back("wide", 300, true, (1 << 20) + 3);
}

#[test]
fn a_run_of_several_chunks_reads_back() {
    runs_read_back("long", 100_000, true, 0);
}

#[test]
fn a_range_past_the_files_ranges_has_no_bytes() {
    let (_, handed) = entries(10, false, 0);
    let path = path("past");
    write_runs(&path, default_level(), &[(&handed, &[5])]);
    let reader = RunReader::open(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(reader.bytes(0, 2), 0);
}

#[test]
fn a_writer_dropped_unfinished_leaves_its_runs_readable() {
    let (written, handed) = entries(1000, true, 0);
    let path = path("dropped");
    let run = pieces(&handed, &[]);
    let mut w = writer(&path, BOUND, default_level());
    append(&mut w, &run);
    drop(w);
    let mut reader = RunReader::open(&path).unwrap();
    assert!(read(&mut reader, 0, 0) == written.concat());
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn a_range_is_cut_between_its_entries_into_records_of_the_cap() {
    let mut out = vec![7];
    // 3 + 3 fit 8, 4 does not join them; 9 is past it, alone; then 2 + 2 + 2
    let lens = [3, 3, 4, 9, 2, 2, 2];
    assert_eq!(split_records(lens.into_iter(), 8, &mut out), 4);
    assert_eq!(out, [7, 6, 4, 9, 6]);
    assert_eq!(split_records(std::iter::empty(), 8, &mut out), 0);
    assert_eq!(out.len(), 5);
    // a range past zeekstd's 1 GiB frame, once refused, is records of the cap
    let (entry, count) = (8192, (1 << 30) / 8192 + 1);
    let mut big = Vec::new();
    let n = split_records(std::iter::repeat_n(entry, count), RECORD_BYTES, &mut big);
    assert_eq!(n as usize, big.len());
    assert!(big.iter().all(|&r| r as usize <= RECORD_BYTES));
    let total: u64 = big.iter().map(|&r| u64::from(r)).sum();
    assert_eq!(total, (entry * count) as u64);
}

#[test]
fn a_range_past_the_cap_reads_back_whole_and_by_record() {
    const CAP: usize = 1000;
    let (written, handed) = entries(2000, true, 0);
    let path = path("records");
    let cuts: &[usize] = &[500, 500, 1900];
    let mut w = writer(&path, BOUND, default_level());
    append_capped(&mut w, &pieces(&handed, cuts), CAP, false).unwrap();
    w.finish().unwrap();
    read_back(&path, &[(&written[..], cuts)]);
    let mut reader = RunReader::open(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    for (range, (start, end)) in range_bounds(cuts, written.len()).enumerate() {
        // each record whole entries in their order, at most the cap
        let mut at = start;
        for record in read_records(&mut reader, 0, range) {
            assert!(record.len() <= CAP, "{range}: {}", record.len());
            let first = at;
            while written[first..at].concat().len() < record.len() {
                at += 1;
            }
            assert!(record == written[first..at].concat(), "{range} at {first}");
        }
        assert_eq!(at, end, "{range}");
    }
    assert!(reader.find_records(0, 3).len() > 1);
    assert!(reader.find_records(0, 1).is_empty());
}

/// A merge's file at `path` of the entries `handed`, in records of `cap`
/// bytes at most, finished: the entries' bytes.
fn write_records(path: &Path, handed: &[(Vec<u8>, Vec<u8>)], cap: usize) -> u64 {
    let mut w = writer(path, BOUND, default_level());
    let entries = handed.iter().map(|(i, k)| (i.as_slice(), k.as_slice()));
    let bytes = w.append_records(entries, cap).unwrap();
    w.finish().unwrap();
    bytes
}

#[test]
fn a_merges_records_read_back_as_one_run_of_its_range() {
    const CAP: usize = 1000;
    // every 97th entry's keys 3,000 bytes: a record of its own
    let (written, handed) = entries(2000, true, 3000);
    let merged = path("merged");
    let bytes = write_records(&merged, &handed, CAP);
    let mut reader = RunReader::open_records(&merged, 9).unwrap();
    std::fs::remove_file(&merged).unwrap();
    assert_eq!(bytes, written.concat().len() as u64);
    assert_eq!((reader.runs(), reader.continues(0)), (1, false));
    assert_eq!(read(&mut reader, 0, 9), written.concat());
    let mut at = 0;
    for record in read_records(&mut reader, 0, 9) {
        // whole entries in their order, at most the cap or one larger
        let first = at;
        while written[first..at].concat().len() < record.len() {
            at += 1;
        }
        assert!(record == written[first..at].concat(), "at {first}");
        assert!(record.len() <= CAP || at == first + 1, "at {first}");
    }
    assert_eq!(at, written.len());
    assert!(reader.find_records(0, 8).is_empty());
    // one record
    let one = path("merged-one");
    write_records(&one, &handed[1..4], CAP);
    let mut reader = RunReader::open_records(&one, 0).unwrap();
    std::fs::remove_file(&one).unwrap();
    assert_eq!(reader.find_records(0, 0), 0..1);
    assert_eq!(read(&mut reader, 0, 0), written[1..4].concat());
}

/// A range read into a room as large as its largest record (one past the
/// cap) takes at each read, one arming, the records that follow as long as
/// they fit, the range's last one too: fewer reads than records.
#[test]
fn a_room_reads_the_records_that_fit_at_once() {
    const CAP: usize = 1000;
    // every 97th entry's keys 3,000 bytes: a record of its own
    let (written, handed) = entries(2000, true, 3000);
    let path = path("room");
    write_records(&path, &handed, CAP);
    let mut reader = RunReader::open_records(&path, 0).unwrap();
    std::fs::remove_file(&path).unwrap();
    let mut frames = reader.find_records(0, 0);
    let records = frames.len();
    let largest = frames.clone().map(|f| reader.record_bytes(f)).max();
    let mut room = vec![0u8; largest.unwrap()];
    let (mut got, mut reads, mut short) = (Vec::new(), 0, Vec::new());
    while !frames.is_empty() {
        let len = reader.read_records(&mut frames, &mut room).unwrap();
        got.extend_from_slice(&room[..len]);
        reads += 1;
        // the next record did not fit
        if !frames.is_empty() && len + reader.record_bytes(frames.start) <= room.len() {
            short.push(frames.start);
        }
    }
    assert!(reads < records, "{reads} reads of {records} records");
    assert!(
        short.is_empty(),
        "stopped before records that fit: {short:?}"
    );
    assert!(got == written.concat(), "every record, the last one too");
}

#[test]
fn a_ranges_and_a_merges_records_are_cut_alike_at_the_cap() {
    // an entry past the cap a record of its own; two making the cap exactly
    // one record, a byte past it two
    let lens = [72, 32, 32];
    let handed: Handed = lens.iter().map(|&s| (entry(s, None), Vec::new())).collect();
    for (cap, want) in [(64, vec![72, 64]), (63, vec![72, 32, 32])] {
        let mut out = Vec::new();
        split_records(lens.into_iter(), cap, &mut out);
        assert_eq!(out, want, "cap {cap}");
        let path = path("cut");
        write_records(&path, &handed, cap);
        let mut reader = RunReader::open_records(&path, 0).unwrap();
        std::fs::remove_file(&path).unwrap();
        let got: Vec<u32> = read_records(&mut reader, 0, 0)
            .iter()
            .map(|r| r.len() as u32)
            .collect();
        assert_eq!(got, want, "cap {cap}");
    }
}

#[test]
fn a_merges_next_record_is_filled_while_the_thread_compresses_the_one_before() {
    // grown, as the thread takes the first record, waits for the merge to
    // fill the second past its first entry, which it does not when the
    // merge waits for the first to be compressed
    let (filling, filled) = std::sync::mpsc::channel();
    let overlapped = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let told = Arc::clone(&overlapped);
    let mut first = true;
    let grown = move || {
        if std::mem::take(&mut first) {
            let waited = filled.recv_timeout(std::time::Duration::from_secs(10));
            told.store(waited.is_ok(), Ordering::Relaxed);
        }
        Ok(())
    };
    let path = path("overlap");
    let mut w = RunFileWriter::create(file(&path), BOUND, default_level(), grown).unwrap();
    // records of two entries at a cap of 64
    let handed: Handed = (0..4).map(|_| (entry(32, None), Vec::new())).collect();
    let entries = handed.iter().enumerate().map(|(i, (image, keys))| {
        if i == 3 {
            filling.send(()).unwrap();
        }
        (image.as_slice(), keys.as_slice())
    });
    w.append_records(entries, 64).unwrap();
    w.finish().unwrap();
    std::fs::remove_file(&path).unwrap();
    assert!(overlapped.load(Ordering::Relaxed));
}

#[test]
fn a_merges_records_after_the_first_go_to_the_thread_a_buffer_at_a_time() {
    let path = path("records-buffered");
    let (mut w, calls) = grown_writer(&path, 0);
    // 2,000 records of two entries at a cap of 64, 128 KB in all
    let handed: Handed = (0..4000).map(|_| (entry(32, None), Vec::new())).collect();
    let entries = handed.iter().map(|(i, k)| (i.as_slice(), k.as_slice()));
    w.append_records(entries, 64).unwrap();
    w.finish().unwrap();
    let mut reader = RunReader::open_records(&path, 0).unwrap();
    std::fs::remove_file(&path).unwrap();
    let records = read_records(&mut reader, 0, 0);
    assert_eq!(records.len(), 2000);
    let two = [entry(32, None), entry(32, None)].concat();
    assert!(records.iter().all(|r| *r == two));
    // the first record, the rest in one buffer, and the end
    assert_eq!(calls.load(Ordering::Relaxed), 3);
}

#[test]
fn a_runs_mark_reads_back() {
    let (_, handed) = entries(100, false, 0);
    let path = path("mark");
    let run = pieces(&handed, &[50]);
    let mut w = writer(&path, BOUND, default_level());
    let marks = [false, true, true, false];
    for continues in marks {
        // its ranges in several records each, listed in its head with the mark
        append_capped(&mut w, &run, 500, continues).unwrap();
    }
    w.finish().unwrap();
    let reader = RunReader::open(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(reader.runs(), marks.len());
    for (run, &mark) in marks.iter().enumerate() {
        assert_eq!(reader.continues(run), mark, "{run}");
    }
}

#[test]
fn a_head_listing_a_range_in_no_records_is_not_a_run_file() {
    let path = path("head-count");
    // a head alone: its length, no mark, one range listed, range 0 in 0 records, no bit map
    let mut head = 13u32.to_le_bytes().to_vec();
    head.push(0);
    head.extend(1u32.to_le_bytes());
    head.extend(0u64.to_le_bytes());
    let out = File::create(&path).unwrap();
    let by_length = seekzstdsep::find::by_le32_prefix;
    seekzstdsep::convert_records_to_seekable_zst_reader_with_opts(
        &head[..],
        out,
        1 << 20,
        true,
        by_length,
        Some(1),
        None,
    )
    .unwrap();
    let opened = RunReader::open(&path);
    std::fs::remove_file(&path).unwrap();
    let error = opened.err().expect("a head of 0 records opens");
    assert!(error.to_string().starts_with("not a run file"), "{error}");
}

#[test]
fn the_index_used_the_longest_ago_is_closed_first() {
    let mut used = Recency::default();
    for index in [3, 1, 4, 1, 5] {
        used.touch(index);
    }
    // 3 was used first, then 4, then 1 (again), then 5; 4 is no longer open
    let open = [false, true, false, true, false, true];
    assert_eq!(used.take_oldest(|i| open[i]), Some(3));
    assert_eq!(used.take_oldest(|i| open[i]), Some(1));
    assert_eq!(used.take_oldest(|i| open[i]), Some(5));
    assert_eq!(used.take_oldest(|i| open[i]), None);
}

#[test]
fn a_record_of_the_bound_past_a_read_is_compressed_and_reads_back() {
    // a bit map of 300,000 ranges is 37,500 bytes, past seekzstdsep's 32 KiB
    // reads: a writer of that bound compresses it.  Every 60th range holds
    // an entry: their 5,000 spans would be 40,008 bytes
    const RANGES: usize = 300_000;
    let (written, handed) = entries(RANGES / 60, false, 0);
    let cuts: Vec<usize> = (1..RANGES).map(|range| range.div_ceil(60)).collect();
    let run = pieces(&handed, &cuts);
    let (records, counts) = records_of(&run, RECORD_BYTES);
    let path = path("record-of-the-bound");
    // the head (its bit map) exactly the bound: compressed, not appended
    let head = largest_record(&records, &counts);
    assert_eq!(head, 1 + 4 + map_bytes(RANGES));
    let mut w = writer(&path, head, default_level());
    let ranges = run.iter().map(|e| e.iter().copied());
    w.append_run(&records, &counts, false, ranges).unwrap();
    w.finish().unwrap();
    let mut reader = RunReader::open(&path).unwrap();
    assert_eq!(reader.runs(), 1);
    assert_eq!(reader.bytes(0, RANGES - 1), 0);
    let last = written.last().unwrap();
    let mut got = vec![0; last.len()];
    reader.read(0, RANGES - 60, &mut got).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(&got, last);
}

#[test]
fn a_later_range_past_a_buffer_reads_back() {
    // the last run's one range holds every entry, more than a buffer's MiB:
    // records of the cap, which the compression takes
    runs_read_back("past-a-buffer", 1 << 16, false, 0);
}

/// The run file at `path` read back by run and range, whole and a record at
/// a time: each run's entries (as a run file holds them) and its cuts.
fn read_back(path: &Path, runs: &[(&[Vec<u8>], &[usize])]) {
    let mut reader = RunReader::open(path).unwrap();
    assert_eq!(reader.runs(), runs.len());
    for (run, (written, cuts)) in runs.iter().enumerate() {
        for (range, (start, end)) in range_bounds(cuts, written.len()).enumerate() {
            let want = written[start..end].concat();
            assert_eq!(reader.bytes(run, range), want.len() as u64, "{run} {range}");
            assert!(
                read(&mut reader, run, range) == want,
                "run {run} range {range} differs"
            );
            assert!(
                read_records(&mut reader, run, range).concat() == want,
                "run {run} range {range} differs by record"
            );
        }
    }
}

/// Two runs whose range r holds `held[r]` entries, written in records of
/// `cap` bytes at most and read back: their heads mark the ranges holding
/// entries in `map` bytes, by their spans when `spans`, and each range's
/// records follow the run's head and those of the ranges below it (none past
/// the ranges).
fn marked_runs_read_back(name: &str, held: &[usize], cap: usize, spans: bool, map: usize) {
    let mut cuts: Vec<usize> = held
        .iter()
        .scan(0, |at, &n| {
            *at += n;
            Some(*at)
        })
        .collect();
    let (written, handed) = entries(cuts.pop().unwrap(), false, 0);
    let appended = pieces(&handed, &cuts);
    let (_, counts) = records_of(&appended, cap);
    let path = path(name);
    let mut w = writer(&path, BOUND, default_level());
    for _ in 0..2 {
        append_capped(&mut w, &appended, cap, false).unwrap();
    }
    w.finish().unwrap();
    let reader = RunReader::open(&path).unwrap();
    // the mark, the ranges in several records with how many, then the
    // ranges holding entries
    let split = counts.iter().filter(|&&n| n > 1).count();
    assert_eq!(reader.record_bytes(0), 1 + 4 + 8 * split + map);
    // the mark's bit 1 set when by their spans
    let by_length = Box::new(seekzstdsep::find::by_le32_prefix);
    let mut file = seekzstdsep::RecordReader::open_with(path.clone(), by_length).unwrap();
    let head = file.records_from(0).next().unwrap().unwrap().to_vec();
    assert_eq!(head[4] & 2 != 0, spans);
    if spans {
        // the last pair the range past the last span and the ranges holding
        // entries, the ranges not written
        let end = held.iter().rposition(|&n| n > 0).map_or(0, |r| r + 1) as u64;
        let holding = held.iter().filter(|&&n| n > 0).count() as u64;
        let last = ((holding << 32) | end).to_le_bytes();
        assert_eq!(head[head.len() - 8..], last);
    }
    let mut frame = 0;
    for run in 0..2 {
        // the run's head
        frame += 1;
        for (range, &n) in counts.iter().enumerate() {
            let records = frame..frame + n as usize;
            assert_eq!(reader.find_records(run, range), records, "{run} {range}");
            frame = records.end;
        }
        assert!(reader.find_records(run, held.len()).is_empty());
    }
    read_back(&path, &[(&written[..], &cuts[..]); 2]);
    std::fs::remove_file(&path).unwrap();
}

/// `ranges` ranges, range r holding 1 + r % 3 entries when `holds(r)`.
fn held(ranges: usize, holds: impl Fn(usize) -> bool) -> Vec<usize> {
    (0..ranges)
        .map(|r| if holds(r) { 1 + r % 3 } else { 0 })
        .collect()
}

#[test]
fn a_runs_ranges_up_to_the_bit_maps_are_marked_a_bit_each() {
    let ranges = BIT_MAP_RANGES;
    // all holding entries: a bit each, however small their one span
    let bits = map_bytes(ranges);
    let all = held(ranges, |_| true);
    marked_runs_read_back("bits-at", &all, RECORD_BYTES, false, bits);
}

#[test]
fn a_runs_ranges_past_the_bit_maps_are_marked_by_their_spans_unless_larger() {
    let ranges = BIT_MAP_RANGES + 1;
    let bits = map_bytes(ranges);
    // all holding entries: their one span and its end, 16 bytes, when not
    // larger than the bits
    let all = held(ranges, |_| true);
    marked_runs_read_back("spans-past", &all, RECORD_BYTES, 16 <= bits, bits.min(16));
    // every other range: a span each and the last one's end, more than the
    // bits
    let alternate = held(ranges, |r| r % 2 == 0);
    marked_runs_read_back("bits-past", &alternate, RECORD_BYTES, false, bits);
}

#[test]
fn a_runs_ranges_past_the_bit_maps_are_marked_by_their_spans_as_large_as_the_bits() {
    // a multiple of 64 ranges past the bit maps': a span in each 64 ranges
    // but the last and the last one's end, a pair each 64 ranges, are as
    // large as the bits
    let ranges = 64 * (BIT_MAP_RANGES / 64 + 2);
    let even = held(ranges, |r| r % 64 < 4 && r < ranges - 64);
    marked_runs_read_back("spans-even", &even, RECORD_BYTES, true, map_bytes(ranges));
}

/// `ranges` ranges, or more to be past the bit maps'.
fn past_the_bit_maps(ranges: usize) -> usize {
    ranges.max(BIT_MAP_RANGES + 1)
}

#[test]
fn a_run_of_ranges_all_holding_entries_is_marked_by_one_span() {
    let ranges = past_the_bit_maps(1000);
    marked_runs_read_back("one-span", &held(ranges, |_| true), RECORD_BYTES, true, 16);
}

/// 1,024 ranges or more (past the bit maps') holding entries in 4 spans,
/// with ranges holding none before the first, between them and after the
/// last.
fn four_spans() -> Vec<usize> {
    let spans = [10..100, 300..310, 500..900, 1000..1010];
    let ranges = past_the_bit_maps(1024);
    held(ranges, |r| spans.iter().any(|s| s.contains(&r)))
}

#[test]
fn a_runs_ranges_marked_by_their_spans_find_their_records() {
    // 4 spans and the last one's end are 40 bytes, fewer than the bits
    marked_runs_read_back("spans", &four_spans(), RECORD_BYTES, true, 40);
}

#[test]
fn a_runs_ranges_marked_by_their_spans_in_several_records_find_them() {
    // a record an entry: the ranges of 2 or 3 entries listed in the head
    marked_runs_read_back("spans-split", &four_spans(), 1, true, 40);
}

/// Entries with keys whose every 97th entry is past the records' cap.
fn wide_entries(count: usize) -> (Vec<Vec<u8>>, Handed) {
    entries(count, true, RECORD_BYTES + 3)
}

#[test]
fn runs_after_the_switch_to_the_append_read_back() {
    // a small first run, whose bound is the cap; then a run of entries past
    // it: its records go on by the append, and the later runs' with them
    let (small_written, small) = entries(40, true, 0);
    let (wide_written, wide) = wide_entries(200);
    let (big_written, big) = entries(4000, false, 0);
    let path = path("after-the-switch");
    let small_cuts: &[usize] = &[10, 20, 30];
    let wide_cuts: &[usize] = &[50, 100, 150];
    let one_range: &[usize] = &[0, 0, 4000];
    write_runs(
        &path,
        default_level(),
        &[
            (&small, small_cuts),
            (&wide, wide_cuts),
            (&big, one_range),
            (&small, small_cuts),
        ],
    );
    read_back(
        &path,
        &[
            (&small_written[..], small_cuts),
            (&wide_written[..], wide_cuts),
            (&big_written[..], one_range),
            (&small_written[..], small_cuts),
        ],
    );
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn a_writer_dropped_after_the_switch_leaves_its_runs_to_read_back() {
    let (small_written, small) = entries(40, true, 0);
    let (wide_written, wide) = wide_entries(200);
    let path = path("dropped-after-the-switch");
    let small_cuts: &[usize] = &[10, 20, 30];
    let wide_cuts: &[usize] = &[50, 100, 150];
    let first = pieces(&small, small_cuts);
    let mut w = writer(&path, bound_of(&first), default_level());
    append(&mut w, &first);
    append(&mut w, &pieces(&wide, wide_cuts));
    // unfinished, as an ERROR's unwinding drops it: its thread ends the file
    drop(w);
    read_back(
        &path,
        &[
            (&small_written[..], small_cuts),
            (&wide_written[..], wide_cuts),
        ],
    );
    std::fs::remove_file(&path).unwrap();
}

/// A run file at `path` written through a `grown` that counts its calls
/// and refuses the `refuse`th.
fn grown_writer(path: &Path, refuse: usize) -> (RunFileWriter, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let grown = move || match counted.fetch_add(1, Ordering::Relaxed) + 1 {
        n if n == refuse => Err(std::io::Error::other("past the limit")),
        _ => Ok(()),
    };
    let w = RunFileWriter::create(file(path), BOUND, default_level(), grown).unwrap();
    (w, calls)
}

#[test]
fn grown_is_told_of_each_buffer_and_the_end() {
    let (_, handed) = entries(20, false, 0);
    let path = path("grown");
    let run = pieces(&handed, &[10]);
    let (mut w, calls) = grown_writer(&path, 0);
    // each run in one buffer
    append(&mut w, &run);
    append(&mut w, &run);
    w.finish().unwrap();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 3);
}

#[test]
fn a_refusal_of_grown_stops_the_file() {
    let (_, handed) = entries(20, false, 0);
    let path = path("grown-refused");
    let run = pieces(&handed, &[10]);
    let (mut w, calls) = grown_writer(&path, 1);
    let err = append_err(&mut w, &run);
    drop(w);
    std::fs::remove_file(&path).unwrap();
    assert!(format!("{err:#}").contains("past the limit"), "{err:#}");
    // told once more of what reached the file, though the writing failed
    assert_eq!(calls.load(Ordering::Relaxed), 2);
}

/// A writer into `out` whose `grown` counts its calls, panicking at the
/// `panic_at`th (0: never).
fn counting_writer(out: File, panic_at: usize) -> (RunFileWriter, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let grown = move || {
        let n = counted.fetch_add(1, Ordering::Relaxed) + 1;
        assert_ne!(n, panic_at, "grown panics");
        Ok(())
    };
    let w = RunFileWriter::create(out, BOUND, default_level(), grown).unwrap();
    (w, calls)
}

/// Append `run` to `w`, its error.
fn append_err(w: &mut RunFileWriter, run: &Pieces) -> anyhow::Error {
    append_capped(w, run, RECORD_BYTES, false).unwrap_err()
}

#[test]
fn a_failed_write_is_the_error_and_grown_is_told_of_what_reached_the_file() {
    let (_, handed) = entries(20, false, 0);
    let run = pieces(&handed, &[10]);
    let full = File::options()
        .read(true)
        .write(true)
        .open("/dev/full")
        .unwrap();
    let (mut w, calls) = counting_writer(full, 0);
    // the compressed frame reaches the file by then or at the finish
    let err = match append_capped(&mut w, &run, RECORD_BYTES, false) {
        Err(e) => e,
        Ok(_) => w.finish().unwrap_err(),
    };
    assert!(format!("{err:#}").contains("No space left"), "{err:#}");
    // the run's buffer, then the end of the writing
    assert_eq!(calls.load(Ordering::Relaxed), 2);
}

#[test]
fn a_panic_on_the_thread_is_the_error_and_grown_is_told_of_what_reached_the_file() {
    let (_, handed) = entries(20, false, 0);
    let path = path("grown-panics");
    let run = pieces(&handed, &[10]);
    let (mut w, calls) = counting_writer(file(&path), 1);
    let err = append_err(&mut w, &run);
    drop(w);
    std::fs::remove_file(&path).unwrap();
    assert!(format!("{err:#}").contains("panicked"), "{err:#}");
    // the call that panicked, then the one of the unwinding
    assert_eq!(calls.load(Ordering::Relaxed), 2);
}

#[test]
fn a_first_run_past_the_compressions_bound_is_refused() {
    let (_, handed) = entries(20, false, 0);
    let path = path("first-past-the-bound");
    let run = pieces(&handed, &[]);
    let mut w = writer(&path, 8, default_level());
    let err = append_err(&mut w, &run);
    drop(w);
    std::fs::remove_file(&path).unwrap();
    assert!(format!("{err:#}").contains("does not fit"), "{err:#}");
}

#[test]
fn a_range_whose_bytes_are_not_its_entries_is_refused() {
    let (_, handed) = entries(20, false, 0);
    let path = path("misstated");
    let run = pieces(&handed, &[]);
    let mut w = writer(&path, BOUND, default_level());
    let (records, counts) = records_of(&run, RECORD_BYTES);
    let ranges = run.iter().map(|e| e.iter().copied());
    let err = w
        .append_run(&[records[0] + 8], &counts, false, ranges)
        .unwrap_err();
    drop(w);
    std::fs::remove_file(&path).unwrap();
    assert!(format!("{err:#}").contains("less than it says"), "{err:#}");
}

#[test]
fn a_range_said_to_be_empty_but_holding_entries_is_refused() {
    let (_, handed) = entries(20, false, 0);
    let path = path("not-empty");
    let run = pieces(&handed, &[]);
    let mut w = writer(&path, BOUND, default_level());
    let err = w
        .append_run(&[], &[0], false, run.iter().map(|e| e.iter().copied()))
        .unwrap_err();
    drop(w);
    std::fs::remove_file(&path).unwrap();
    assert!(format!("{err:#}").contains("more than it says"), "{err:#}");
}

/// The bytes of a run file of one run of `handed` (one range) at zstd `level`.
fn compressed(name: &str, handed: &Handed, level: i32) -> Vec<u8> {
    let path = path(name);
    write_runs(&path, level, &[(handed, &[])]);
    let bytes = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    bytes
}

#[test]
fn a_run_at_any_level_reads_back() {
    let (written, handed) = entries(5000, true, 0);
    // seekzstdsep takes any level, zstd's least to its greatest and beyond
    for level in [i32::MIN, -131072, -1, 1, default_level(), 22, 23, i32::MAX] {
        let path = path(&format!("level{level}"));
        write_runs(&path, level, &[(&handed, &[])]);
        let mut reader = RunReader::open(&path).unwrap();
        assert!(read(&mut reader, 0, 0) == written.concat(), "level {level}");
        std::fs::remove_file(&path).unwrap();
    }
}

#[test]
fn a_higher_level_writes_less() {
    let (_, handed) = entries(100_000, true, 0);
    let high = compressed("high", &handed, 19);
    let low = compressed("low", &handed, 1);
    assert!(high.len() < low.len(), "{} >= {}", high.len(), low.len());
}

#[test]
fn a_buffer_of_another_size_is_refused() {
    let (written, handed) = entries(20, false, 0);
    let bytes = written.concat().len();
    let path = path("short");
    write_runs(&path, default_level(), &[(&handed, &[])]);
    let mut reader = RunReader::open(&path).unwrap();
    for len in [bytes - 16, bytes + 16] {
        let mut got = vec![0u8; len];
        let err = reader.read(0, 0, &mut got).unwrap_err();
        let says = format!("holds {bytes} bytes, its buffer takes {len}");
        assert!(format!("{err:#}").contains(&says), "{err:#}");
    }
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn a_missing_run_file_fails_with_its_errno() {
    let err = RunReader::open(&path("missing"))
        .err()
        .expect("no such file");
    assert_eq!(errno_of(&err), Some(libc::ENOENT));
}

#[test]
fn a_run_file_with_wrong_contents_fails_without_an_errno() {
    let path = path("garbage");
    std::fs::write(&path, b"not a zstd stream at all").unwrap();
    let err = RunReader::open(&path).err().expect("not a run file");
    std::fs::remove_file(&path).unwrap();
    assert_eq!(errno_of(&err), None, "{err:#}");
}
