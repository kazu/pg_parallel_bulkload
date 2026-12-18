use std::fs::File;
use std::path::PathBuf;

use ppbl_ring::exchange::maxalign;
use ppbl_ring::merge_budget::RECORD_BYTES;
use ppbl_ring::runfile::{
    entry_bytes, entry_span, errno_of, part_bytes, range_dir_name, ranges, EntrySpan,
    RunCompressor, RunDecompressor, RunName,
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

/// Write the entries to a run file with `writer`; its bytes before
/// compression, and its largest entry's.
fn write(writer: &mut RunCompressor, name: &str, handed: &Handed) -> (PathBuf, u64, u64) {
    let path = path(name);
    let entries = handed.iter().map(|(i, k)| (i.as_slice(), k.as_slice()));
    let (bytes, largest) = writer
        .compress_run(File::create(&path).unwrap(), entries)
        .unwrap();
    (path, bytes, largest)
}

#[test]
fn an_entrys_bytes_are_those_a_run_writes_of_it() {
    for keyed in [false, true] {
        let (_, handed) = entries(300, keyed, 70_000);
        let (path, written, largest) = write(&mut RunCompressor::default(), "entry-bytes", &handed);
        let counted: usize = handed.iter().map(|(i, k)| entry_bytes(i.len(), k)).sum();
        assert_eq!(counted as u64, written, "keyed: {keyed}");
        let most = handed.iter().map(|(i, k)| entry_bytes(i.len(), k)).max();
        assert_eq!(most, Some(largest as usize), "keyed: {keyed}");
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn an_input_is_read_in_parts_of_a_record_its_largest_entry_at_least() {
    let record = RECORD_BYTES as u64;
    assert_eq!(part_bytes(10 * record, 100), RECORD_BYTES);
    assert_eq!(part_bytes(1000, 100), 1000);
    assert_eq!(part_bytes(1001, 100), 1008);
    assert_eq!(part_bytes(10 * record, 70_001), 70_008);
    assert_eq!(part_bytes(70_001, 70_001), 70_008);
}

/// Write the entries to a run file, read it back whole, each with the
/// context and buffers given (made once, as a process makes them).
fn round_trip(
    writer: &mut RunCompressor,
    reader: &mut RunDecompressor,
    name: &str,
    count: usize,
    keyed: bool,
    big: usize,
) {
    let (written, handed) = entries(count, keyed, big);
    let raw: Vec<u8> = written.concat();
    let (path, bytes, _) = write(writer, name, &handed);
    assert_eq!(bytes, raw.len() as u64);
    // `read_run` refuses a file holding more or less than this
    let mut got = vec![0u8; raw.len()];
    reader.read_run(&path, &mut got).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert!(got == raw, "{name}: the entries read back differ");
}

fn round_trip_alone(name: &str, count: usize, keyed: bool, big: usize) {
    let (mut writer, mut reader) = (RunCompressor::default(), RunDecompressor::default());
    round_trip(&mut writer, &mut reader, name, count, keyed, big);
}

#[test]
fn a_run_with_keys_reads_back_whole() {
    round_trip_alone("keyed", 5000, true, 0);
}

#[test]
fn a_run_without_keys_reads_back_whole() {
    round_trip_alone("bare", 5000, false, 0);
}

#[test]
fn entries_wider_than_the_chunk_read_back_whole() {
    // keys of 1.5 MiB every 97th entry: an entry wider than the 1 MiB the
    // entries are gathered in for a compression call
    round_trip_alone("wide", 400, true, 3 << 19);
}

#[test]
fn a_run_of_several_chunks_reads_back_whole() {
    // about 3 MiB: several calls before the stream ends
    round_trip_alone("chunks", 100_000, true, 0);
}

#[test]
fn a_small_run_reads_back_whole() {
    round_trip_alone("small", 10, false, 0);
}

#[test]
fn one_context_serves_run_after_run() {
    let (mut writer, mut reader) = (RunCompressor::default(), RunDecompressor::default());
    for (n, (count, keyed)) in [(5000, true), (10, false), (100_000, true), (1, false)]
        .into_iter()
        .enumerate()
    {
        round_trip(
            &mut writer,
            &mut reader,
            &format!("reused-{n}"),
            count,
            keyed,
            0,
        );
    }
}

#[test]
fn a_run_read_a_block_at_a_time_reads_back_as_whole() {
    // about 3.6 MiB, every 97th entry past RECORD_BYTES
    let (written, handed) = entries(5000, true, RECORD_BYTES + 4000);
    let raw = written.concat();
    let (path, bytes, largest) = write(&mut RunCompressor::default(), "blocks", &handed);
    let mut whole = vec![0u8; bytes as usize];
    RunDecompressor::default()
        .read_run(&path, &mut whole)
        .unwrap();
    assert!(whole == raw, "the run read whole differs from its entries");
    // each block from the file opened anew, only where it starts kept
    let mut part = vec![0u8; part_bytes(bytes, largest)];
    let (mut got, mut at, mut left, mut sum) = (Vec::new(), 0, bytes, 0);
    while left > 0 {
        let (len, next) = RunDecompressor::default()
            .read_block(&path, at, &mut part, left, &mut sum)
            .unwrap();
        let (mut pos, mut count) = (0, 0);
        while let Some(entry) = entry_span(&part[pos..len], true) {
            (pos, count) = (pos + entry.len, count + 1);
        }
        assert_eq!(pos, len, "a block of whole entries");
        assert!(len <= RECORD_BYTES || count == 1, "{count} entries");
        got.extend_from_slice(&part[..len]);
        (at, left) = (next, left - len as u64);
    }
    assert!(got == raw, "the blocks differ from the run's entries");
    // bytes other than its name's are refused, as `read_run` refuses them
    for (len, says) in [(bytes - 16, "more than"), (bytes + 16, "less than")] {
        let (mut at, mut left, mut sum) = (0, len, 0);
        let err = loop {
            match RunDecompressor::default().read_block(&path, at, &mut part, left, &mut sum) {
                Ok((n, next)) => (at, left) = (next, left - n as u64),
                Err(err) => break err,
            }
        };
        assert!(err.to_string().contains(says), "{err}");
    }
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn a_buffer_of_another_size_is_refused() {
    let (written, handed) = entries(20, false, 0);
    let bytes = written.concat().len();
    let (path, _, _) = write(&mut RunCompressor::default(), "short", &handed);
    // a block past the buffer, or the file ending before it is full
    for (len, says) in [(bytes - 16, "too small"), (bytes + 16, "less than")] {
        let mut got = vec![0u8; len];
        let err = RunDecompressor::default()
            .read_run(&path, &mut got)
            .unwrap_err();
        assert!(err.to_string().contains(says), "{err}");
    }
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn a_missing_run_file_fails_with_its_errno() {
    let err = RunDecompressor::default()
        .read_run(&path("missing"), &mut [0u8; 8])
        .expect_err("no such file");
    assert_eq!(errno_of(&err), Some(libc::ENOENT));
}

#[test]
fn a_run_file_with_wrong_contents_fails_without_an_errno() {
    let path = path("garbage");
    std::fs::write(&path, b"not a zstd stream at all").unwrap();
    let err = RunDecompressor::default()
        .read_run(&path, &mut [0u8; 8])
        .expect_err("not a run file");
    std::fs::remove_file(&path).unwrap();
    assert_eq!(errno_of(&err), None, "{err:#}");
}

#[test]
fn a_run_file_with_a_byte_changed_is_refused_whole_and_a_block_at_a_time() {
    // bytes no earlier entry holds, so that a block holds them as they are
    // (an lz4 literal) and lz4 alone decompresses it with one changed
    const MARK: &[u8] = b"\x01\x23\x45\x67\x89\xab\xcd\xef";
    let (_, mut handed) = entries(5000, true, RECORD_BYTES + 4000);
    handed[2500].0[8..16].copy_from_slice(MARK);
    let (path, bytes, largest) = write(&mut RunCompressor::default(), "changed", &handed);
    let mut file = std::fs::read(&path).unwrap();
    let mark = file.windows(MARK.len()).position(|w| w == MARK);
    file[mark.expect("the bytes as they are") + 4] ^= 0xff;
    assert_refused(&path, &file, bytes, largest, LESS);
}

/// A run file refused as holding less than its name says, and one refused
/// for its content checksum.
const LESS: &str = "a run file holds less than its name says";
const CONTENT: &str = "a run file's content checksum is invalid";

/// The run file at `path`, its contents made `file`, is refused with
/// `says`, read whole and a block at a time.
fn assert_refused(path: &PathBuf, file: &[u8], bytes: u64, largest: u64, says: &str) {
    std::fs::write(path, file).unwrap();
    let whole = RunDecompressor::default().read_run(path, &mut vec![0u8; bytes as usize]);
    let mut part = vec![0u8; part_bytes(bytes, largest)];
    let (mut at, mut left, mut sum, mut block) = (0, bytes, 0, Ok(()));
    while left > 0 && block.is_ok() {
        block = RunDecompressor::default()
            .read_block(path, at, &mut part, left, &mut sum)
            .map(|(len, next)| (at, left) = (next, left - len as u64));
    }
    std::fs::remove_file(path).unwrap();
    let (Err(whole), Err(block)) = (&whole, &block) else {
        panic!("not refused: whole {whole:?}, a block at a time {block:?}");
    };
    for err in [whole, block] {
        assert_eq!(err.to_string(), says);
        assert_eq!(errno_of(err), None, "{err:#}");
    }
}

/// A block's header (runfile.rs `BLOCK_HEADER`).
const HEADER: usize = 16;

/// Where each block of `file` starts, its header first, and where it ends.
fn blocks(file: &[u8]) -> Vec<(usize, usize)> {
    let mut at = 0;
    std::iter::from_fn(|| {
        let compressed = u32::from_ne_bytes(file.get(at..at + 4)?.try_into().unwrap());
        let block = (at, at + HEADER + compressed as usize);
        at = block.1;
        Some(block)
    })
    .collect()
}

#[test]
fn a_run_file_with_two_blocks_swapped_is_refused_whole_and_a_block_at_a_time() {
    // as an lz4 frame's content checksum refused it: each block whole,
    // its checksum with it, but the entries out of order
    let (_, handed) = entries(5000, true, RECORD_BYTES + 4000);
    let (path, bytes, largest) = write(&mut RunCompressor::default(), "swapped", &handed);
    let file = std::fs::read(&path).unwrap();
    let [(a, b), (_, c), ..] = blocks(&file)[..] else {
        panic!("fewer than two blocks");
    };
    let swapped = [&file[b..c], &file[a..b], &file[c..]].concat();
    assert_refused(&path, &swapped, bytes, largest, CONTENT);
}

#[test]
fn a_block_header_short_of_its_entries_is_refused_whole_and_a_block_at_a_time() {
    let (_, handed) = entries(5000, true, RECORD_BYTES + 4000);
    let (path, bytes, largest) = write(&mut RunCompressor::default(), "short", &handed);
    let mut file = std::fs::read(&path).unwrap();
    // the first block's entries' bytes, one less
    let len = u32::from_ne_bytes(file[4..8].try_into().unwrap());
    file[4..8].copy_from_slice(&(len - 1).to_ne_bytes());
    assert_refused(&path, &file, bytes, largest, LESS);
}

#[test]
fn a_block_header_past_what_its_entries_compress_to_is_refused_unread() {
    let (_, handed) = entries(5000, true, RECORD_BYTES + 4000);
    let (path, bytes, largest) = write(&mut RunCompressor::default(), "header", &handed);
    let mut file = std::fs::read(&path).unwrap();
    // the first block's compressed bytes, 256 MiB
    file[..4].copy_from_slice(&(256u32 << 20).to_ne_bytes());
    std::fs::write(&path, &file).unwrap();
    let whole = RunDecompressor::default().read_run(&path, &mut vec![0u8; bytes as usize]);
    let mut part = vec![0u8; part_bytes(bytes, largest)];
    let mut reader = RunDecompressor::default();
    let block = reader.read_block(&path, 0, &mut part, bytes, &mut 0);
    std::fs::remove_file(&path).unwrap();
    for (read, err) in [("whole", whole), ("a block", block.map(|_| ()))] {
        let err = err.expect_err(read);
        assert_eq!(err.to_string(), LESS);
    }
    // the buffer no wider than a part's entries compress to at most
    let most = lz4::block::compress_bound(part.len()).unwrap();
    let capacity = reader.capacity();
    assert!(capacity <= most, "{capacity} bytes, past {most}");
}

#[test]
fn ranges_are_the_cuts_with_entries() {
    let r: Vec<_> = ranges(&[2, 2, 5], 8).collect();
    assert_eq!(r, vec![(0, 0, 2), (2, 2, 5), (3, 5, 8)]);
    let r: Vec<_> = ranges(&[0, 8], 8).collect();
    assert_eq!(r, vec![(1, 0, 8)]);
    assert_eq!(ranges(&[], 3).collect::<Vec<_>>(), vec![(0, 0, 3)]);
}

#[test]
fn a_range_directory_names_its_index_and_range() {
    assert_eq!(range_dir_name(3, 17), "i3-r17");
}

#[test]
fn a_run_name_reads_back() {
    let name = RunName {
        worker: 7,
        k: 12,
        chain: 9,
        bytes: 123456,
        largest: 70008,
    };
    assert_eq!(name.to_name(), "w7-k12-s9-b123456-e70008");
    assert_eq!(RunName::parse(&name.to_name()), Some(name));
    // a run being written, and anything else, is no run
    assert_eq!(RunName::parse(&RunName::writing_name(7, 12)), None);
    assert_eq!(RunName::parse("w7-k12-b5"), None);
    assert_eq!(RunName::parse("w7-k12-s9-b5"), None);
    assert_eq!(RunName::parse("w7-k12-s9-b5-e8-x"), None);
    assert_eq!(RunName::parse("i3-r1"), None);
}
