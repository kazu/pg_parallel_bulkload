//! The entries of a run file (loader/src/runs.rs): each entry is its
//! IndexTuple image padded to MAXALIGN, then, in an index with sort keys,
//! their length (a native u32) and bytes, padded to MAXALIGN.  A run file
//! holds one key range of one run and nothing else: its entries in lz4
//! blocks, each of whole entries, `RECORD_BYTES` at most (an entry past
//! that alone) and compressed alone, so that a merge reads the run a block
//! at a time from where one starts (`RunDecompressor::read_block`) as well
//! as whole (`read_run`).  A block follows its header, which holds its
//! checksum and its entries' chained to the blocks' before it, as the lz4
//! frame a run file was held a checksum each block and one its contents.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::fs::FileExt;
use std::path::Path;

use anyhow::Context;
use lz4::block::{compress_bound, compress_to_buffer, decompress_to_buffer};
use xxhash_rust::xxh3::xxh3_64_with_seed;

use crate::exchange::maxalign;
use crate::merge_budget::RECORD_BYTES;

/// PostgreSQL's `INDEX_SIZE_MASK`: the bits of `t_info` holding the size.
pub const INDEX_SIZE_MASK: u16 = 0x1fff;

/// A block's header: its compressed bytes, its entries', the `checksum` of
/// its compressed bytes, as an lz4 frame's block checksum, and that of its
/// entries seeded with the block's before it (0 for the first), as the
/// frame's content checksum (native u32s).
const BLOCK_HEADER: usize = 16;

/// A run file refused for holding fewer entries' bytes than its name says
/// (or a block lz4 refuses or whose block checksum differs, as the lz4 frame
/// was refused), or more, or whose entries' checksum differs (as the lz4
/// frame's content checksum refused it).
const LESS: &str = "a run file holds less than its name says";
const MORE: &str = "a run file holds more than its name says: the buffer is too small";
const CONTENT: &str = "a run file's content checksum is invalid";

/// The parts of an entry, from its start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntrySpan {
    /// the image's size (`IndexTupleSize`)
    pub size: usize,
    /// the sort keys' length; 0 without them
    pub keys: usize,
    /// the whole entry, its padding included
    pub len: usize,
}

/// The bytes of an entry whose image has `size` bytes, with `keys` bytes
/// of sort keys when it has them.
pub fn entry_len(size: usize, keys: Option<usize>) -> usize {
    maxalign(size) + keys.map_or(0, |k| maxalign(4 + k))
}

/// The bytes a run writes for an entry of an `image_len`-byte image and
/// `keys` (none when empty).
pub fn entry_bytes(image_len: usize, keys: &[u8]) -> usize {
    entry_len(image_len, (!keys.is_empty()).then_some(keys.len()))
}

/// The entry at the start of `bytes`, or `None` when they end inside it.
pub fn entry_span(bytes: &[u8], keyed: bool) -> Option<EntrySpan> {
    // IndexTupleData: the 6-byte TID, then t_info
    let info = u16::from_ne_bytes(bytes.get(6..8)?.try_into().ok()?);
    let size = (info & INDEX_SIZE_MASK) as usize;
    let keys = if keyed {
        let at = maxalign(size);
        Some(u32::from_ne_bytes(bytes.get(at..at + 4)?.try_into().ok()?) as usize)
    } else {
        None
    };
    let len = entry_len(size, keys);
    (bytes.len() >= len).then_some(EntrySpan {
        size,
        keys: keys.unwrap_or(0),
        len,
    })
}

/// The ranges of a run of `len` entries cut at `cuts` (where ranges 1..
/// begin): each range that has entries, with its first and past-last entry.
pub fn ranges(cuts: &[usize], len: usize) -> impl Iterator<Item = (usize, usize, usize)> + '_ {
    (0..=cuts.len()).filter_map(move |range| {
        let start = if range == 0 { 0 } else { cuts[range - 1] };
        let end = cuts.get(range).copied().unwrap_or(len);
        (end > start).then_some((range, start, end))
    })
}

/// The name of the subdirectory of index `index`'s range `range`.
pub fn range_dir_name(index: usize, range: usize) -> String {
    format!("i{index}-r{range}")
}

/// A run file's name: the process that wrote it, its run's number, the
/// number of the first run of its chain (the runs that follow one another
/// in key order), its entries' bytes before compression and its largest
/// entry's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunName {
    pub worker: usize,
    pub k: u32,
    pub chain: u32,
    pub bytes: u64,
    pub largest: u64,
}

impl RunName {
    pub fn to_name(self) -> String {
        format!(
            "w{}-k{}-s{}-b{}-e{}",
            self.worker, self.k, self.chain, self.bytes, self.largest
        )
    }

    /// The name a run file has while it is written (its bytes unknown).
    pub fn writing_name(worker: usize, k: u32) -> String {
        format!("w{worker}-k{k}.part")
    }

    /// A run file's name, or `None` for anything else (a run being written).
    pub fn parse(name: &str) -> Option<RunName> {
        let mut parts = name.split('-');
        let mut field = |tag: char| parts.next()?.strip_prefix(tag)?.parse::<u64>().ok();
        let name = RunName {
            worker: field('w')? as usize,
            k: field('k')? as u32,
            chain: field('s')? as u32,
            bytes: field('b')?,
            largest: field('e')?,
        };
        parts.next().is_none().then_some(name)
    }
}

/// Write an entry (`image`, then `keys` with their length when there are
/// any, each padded) into `out`, which has its exact length.
fn put_entry(out: &mut [u8], image: &[u8], keys: &[u8]) {
    let image_end = maxalign(image.len());
    out[..image.len()].copy_from_slice(image);
    out[image.len()..image_end].fill(0);
    if !keys.is_empty() {
        out[image_end..image_end + 4].copy_from_slice(&(keys.len() as u32).to_ne_bytes());
        out[image_end + 4..image_end + 4 + keys.len()].copy_from_slice(keys);
        out[image_end + 4 + keys.len()..].fill(0);
    }
}

/// A process's compression of its run files: the buffers a block's entries
/// are put in and compressed into, made once and used for every run.
#[derive(Default)]
pub struct RunCompressor {
    input: Vec<u8>,
    output: Vec<u8>,
}

impl RunCompressor {
    /// Write one key range of a run, its entries in key order (each one's
    /// image, then its sort keys or nothing), to `out` as lz4 blocks.
    /// The entries' bytes before compression, and the largest entry's.
    pub fn compress_run<'a>(
        &mut self,
        mut out: impl Write,
        entries: impl Iterator<Item = (&'a [u8], &'a [u8])>,
    ) -> anyhow::Result<(u64, u64)> {
        if self.input.len() < RECORD_BYTES {
            self.input.resize(RECORD_BYTES, 0);
        }
        let (mut at, mut bytes, mut largest, mut sum) = (0, 0, 0, 0);
        for (image, keys) in entries {
            let len = entry_bytes(image.len(), keys);
            largest = largest.max(len);
            if at > 0 && at + len > RECORD_BYTES {
                sum = self.write_block(&mut out, at, sum)?;
                at = 0;
            }
            if len > self.input.len() {
                self.input.resize(len, 0);
            }
            put_entry(&mut self.input[at..at + len], image, keys);
            at += len;
            bytes += len as u64;
        }
        if at > 0 {
            self.write_block(&mut out, at, sum)?;
        }
        Ok((bytes, largest as u64))
    }

    /// The first `len` bytes put in compressed, written to `out` after
    /// their header, their checksum seeded with `seed` (the blocks' before
    /// them): that checksum.
    fn write_block(&mut self, out: &mut impl Write, len: usize, seed: u32) -> anyhow::Result<u32> {
        let most = BLOCK_HEADER + compress_bound(len)?;
        if self.output.len() < most {
            self.output.resize(most, 0);
        }
        let (header, block) = self.output.split_at_mut(BLOCK_HEADER);
        // LZ4_compress_default, lz4's default fast mode
        let compressed = compress_to_buffer(&self.input[..len], None, false, block)?;
        header[..4].copy_from_slice(&(compressed as u32).to_ne_bytes());
        header[4..8].copy_from_slice(&(len as u32).to_ne_bytes());
        header[8..12].copy_from_slice(&checksum(&block[..compressed], 0).to_ne_bytes());
        let sum = checksum(&self.input[..len], seed);
        header[12..].copy_from_slice(&sum.to_ne_bytes());
        out.write_all(&self.output[..BLOCK_HEADER + compressed])?;
        Ok(sum)
    }
}

/// The bytes a merge reads an input of `bytes`, whose largest entry has
/// `largest`, in a part at a time: `RECORD_BYTES`, or the input when it is
/// smaller, yet the largest entry at least; 8-byte aligned.
pub fn part_bytes(bytes: u64, largest: u64) -> usize {
    let part = (RECORD_BYTES as u64).min(bytes).max(largest);
    part.next_multiple_of(8) as usize
}

/// The errno of the failed system call behind `err`, if one failed (not when
/// a run file's contents are wrong).
pub fn errno_of(err: &anyhow::Error) -> Option<i32> {
    err.chain()
        .find_map(|e| e.downcast_ref::<io::Error>()?.raw_os_error())
}

/// A process's reading of run files: a buffer for a file's compressed
/// bytes, or a block's (as large as the most it held so far), made once
/// and used for every run.
#[derive(Default)]
pub struct RunDecompressor {
    input: Vec<u8>,
}

impl RunDecompressor {
    /// The bytes its buffer has room for: as many as the most a file or a
    /// block held so far.
    pub fn capacity(&self) -> usize {
        self.input.capacity()
    }

    /// The entries of the run file at `path`, whole, into `dst` (their bytes
    /// as its name says).
    pub fn read_run(&mut self, path: &Path, dst: &mut [u8]) -> anyhow::Result<()> {
        self.input.clear();
        File::open(path)?.read_to_end(&mut self.input)?;
        let (mut at, mut filled, mut sum) = (0, 0, 0);
        while at < self.input.len() {
            let header = self.input.get(at..at + BLOCK_HEADER).context(LESS)?;
            let end = at + BLOCK_HEADER + fields(header).0;
            let block = self.input.get(at + BLOCK_HEADER..end).context(LESS)?;
            let len;
            (len, sum) = decompress(header, block, sum, &mut dst[filled..])?;
            filled += len;
            at = end;
        }
        anyhow::ensure!(filled == dst.len(), LESS);
        Ok(())
    }

    /// The block of the run file at `path` that starts at `at` into the
    /// start of `dst`, the file open only meanwhile: its entries' bytes, and
    /// where the next block starts.  Of those the file's name says, `left`
    /// are still to come from `at` on; `sum` is the checksum of those
    /// before `at` (0 at the start), made that of those through the block.
    /// The file is refused as `read_run` refuses it.
    pub fn read_block(
        &mut self,
        path: &Path,
        at: u64,
        dst: &mut [u8],
        left: u64,
        sum: &mut u32,
    ) -> anyhow::Result<(usize, u64)> {
        let file = File::open(path)?;
        let mut header = [0u8; BLOCK_HEADER];
        read_at(&file, &mut header, at)?;
        let (compressed, len, _, _) = fields(&header);
        let room = dst.len().min(left as usize);
        // the buffer no wider than what the entries `dst` holds compress to
        anyhow::ensure!(len <= room, MORE);
        anyhow::ensure!(compressed <= compress_bound(len)?, LESS);
        if self.input.len() < compressed {
            self.input.resize(compressed, 0);
        }
        let block = &mut self.input[..compressed];
        read_at(&file, block, at + BLOCK_HEADER as u64)?;
        let len;
        (len, *sum) = decompress(&header, block, *sum, &mut dst[..room])?;
        let next = at + (BLOCK_HEADER + compressed) as u64;
        let more = len as u64 == left && file.read_at(&mut [0u8; 1], next)? > 0;
        anyhow::ensure!(!more, MORE);
        Ok((len, next))
    }
}

/// The fields of a block's `header`: its compressed bytes, its entries',
/// and its checksums, of the compressed bytes and of the entries.
fn fields(header: &[u8]) -> (usize, usize, u32, u32) {
    let field = |at: usize| u32::from_ne_bytes(header[at..at + 4].try_into().unwrap());
    (field(0) as usize, field(4) as usize, field(8), field(12))
}

/// The position and checksum state needed to read one block of a run.
#[derive(Clone, Copy)]
pub struct BlockLocation {
    pub offset: u64,
    pub left: u64,
    pub seed: u32,
}

/// Read a run's block headers without decompressing its entries.
pub fn block_locations(
    path: &Path,
    mut left: u64,
    largest: u64,
) -> anyhow::Result<Vec<BlockLocation>> {
    let file = File::open(path)?;
    let end = file.metadata()?.len();
    let cap = part_bytes(left, largest);
    let mut locations = Vec::new();
    let mut offset = 0;
    let mut seed = 0;
    while offset < end {
        let mut header = [0; BLOCK_HEADER];
        read_at(&file, &mut header, offset)?;
        let (compressed, len, _, sum) = fields(&header);
        anyhow::ensure!(len != 0 && len <= cap && len as u64 <= left, MORE);
        anyhow::ensure!(compressed <= compress_bound(len)?, LESS);
        locations.push(BlockLocation { offset, left, seed });
        offset += (BLOCK_HEADER + compressed) as u64;
        left -= len as u64;
        seed = sum;
    }
    anyhow::ensure!(offset == end && left == 0, LESS);
    Ok(locations)
}

/// The `compressed` block `header` heads into the start of `dst`, its
/// entries' checksum seeded with `seed` (the blocks' before it): the bytes
/// it gave and that checksum.
fn decompress(
    header: &[u8],
    compressed: &[u8],
    seed: u32,
    dst: &mut [u8],
) -> anyhow::Result<(usize, u32)> {
    let (_, len, block_sum, sum) = fields(header);
    anyhow::ensure!(checksum(compressed, 0) == block_sum, LESS);
    anyhow::ensure!(len <= dst.len(), MORE);
    let len = decompress_to_buffer(compressed, Some(len as i32), dst)
        .ok()
        .context(LESS)?;
    anyhow::ensure!(checksum(&dst[..len], seed) == sum, CONTENT);
    Ok((len, sum))
}

/// The checksum of `bytes` seeded with `seed`: their XXH3 cut to its low
/// 32 bits, as wide as an lz4 frame's XXH32 checksums.
fn checksum(bytes: &[u8], seed: u32) -> u32 {
    xxh3_64_with_seed(bytes, seed.into()) as u32
}

/// `buf.len()` bytes of `file` from `at` into `buf`, refused as a run file
/// holding less than its name says where it ends before.
fn read_at(file: &File, buf: &mut [u8], at: u64) -> anyhow::Result<()> {
    match file.read_exact_at(buf, at) {
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => anyhow::bail!(LESS),
        read => Ok(read?),
    }
}
