//! The run files (loader/src/runs.rs): a process writes one seekzstdsep
//! file for each index, each of its records a frame of its own.  The
//! runs come one after another, each a head record, then the records of
//! each range holding entries in key order: an empty range writes nothing.
//! A range's entries are cut between them into records of a cap at most
//! (`split_records`), an entry past the cap a record of its own.  A head is
//! the run's mark (bit 0 set when the run continues the one before it in
//! key order, bit 1 when it marks its ranges holding entries by their
//! spans), how many of its ranges are in more than one record and, for
//! each, the range and its records (little-endian u32s), then its ranges
//! holding entries: one bit per range of the index (bit r of byte r / 8 set
//! when range r holds entries) or, past `BIT_MAP_RANGES` ranges when that
//! is no larger, a pair of u32s for each span of them, its first range and
//! the ranges holding entries below it, then one of the range past the
//! last span and those holding entries (`holding_spans`; the index's ranges
//! are known to the reader, not written): the frames of a range are found
//! by counting the records below it.  A
//! record is its bytes' length (a little-endian u32), then entries: each its
//! IndexTuple image padded to MAXALIGN, then, in an index with sort keys,
//! their length (a native u32) and bytes, padded to MAXALIGN.  A file is
//! written on a thread of its own that reads the runs as they are appended
//! (`RunFileWriter`): by `convert_records_to_seekable_zst_reader_with_opts`
//! until a run's record outgrows its frame, the rest then by one
//! `append_records_with_opts`; a range of a run is read whole
//! (`RunReader::read`) or the records that fit a buffer at a time
//! (`RunReader::read_records`).
//! A merge's file of its own is records alone with no head
//! (`RunFileWriter::append_records`), read as one run holding one range
//! (`RunReader::open_records`).

use std::cmp::Ordering;
use std::fs::File;
use std::io::{self, Read};
use std::ops::Range;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread::JoinHandle;

use seekzstdsep::find::{by_le32_prefix, Boundary};
use seekzstdsep::{
    append_records_with_opts, convert_records_to_seekable_zst_reader_with_opts, AppendOptions,
    CompressOptions, FrameSource, NoVerify, OnMissingSeparator, RecordReader,
    RecordReaderOpenOptions,
};

use crate::exchange::maxalign;

/// PostgreSQL's `INDEX_SIZE_MASK`: the bits of `t_info` holding the size.
pub const INDEX_SIZE_MASK: u16 = 0x1fff;

/// The entries' bytes put in place before each read of them by the
/// compression: the 1 MiB the run files were written in before they were
/// compressed.
const CHUNK: usize = 1 << 20;

/// The bytes of a record's length.
const LEN: usize = 4;

/// Whether an entry of `len` bytes starts a new record after one of
/// `record` bytes: records are cut between entries at `cap` bytes at most,
/// an entry larger a record of its own.
#[inline]
fn starts_record(record: usize, len: usize, cap: usize) -> bool {
    record > 0 && record + len > cap
}

/// The records a range of entries of `lens` bytes is written in, their bytes
/// added to `out`: cut between its entries at `cap` bytes at most, an entry
/// larger a record of its own.  How many it added.
pub fn split_records(lens: impl Iterator<Item = usize>, cap: usize, out: &mut Vec<u32>) -> u32 {
    let before = out.len();
    let mut record = 0;
    for len in lens {
        if starts_record(record, len, cap) {
            out.push(record as u32);
            record = 0;
        }
        record += len;
    }
    if record > 0 {
        out.push(record as u32);
    }
    (out.len() - before) as u32
}

/// The ranges of a run in more than one record, with how many, of its
/// ranges' `counts`.
fn split_ranges(counts: &[u32]) -> impl Iterator<Item = (usize, u32)> + '_ {
    counts.iter().copied().enumerate().filter(|&(_, n)| n > 1)
}

/// Add a pair of a head, `low` then `high` (little-endian u32s), to `out`.
fn put_pair(out: &mut Vec<u8>, low: u32, high: u32) {
    let pair = (u64::from(high) << 32) | u64::from(low);
    out.extend_from_slice(&pair.to_le_bytes());
}

/// A pair of a head in `bytes`, as `put_pair` added it: (low, high).
fn read_pair(bytes: &[u8; 8]) -> (u32, u32) {
    let pair = u64::from_le_bytes(*bytes);
    (pair as u32, (pair >> 32) as u32)
}

/// The ranges past which a run's head marks those holding entries by their
/// spans when that is no larger than a bit each: 128 ranges' bits are 16
/// bytes, the fewest spans' too.
pub const BIT_MAP_RANGES: usize = 128;

/// A run's spans of ranges holding entries, of its ranges' `counts`: each
/// span's first range and the ranges holding entries below it, in range
/// order, then the range past the last span and those holding entries.
fn holding_spans(counts: &[u32]) -> impl Iterator<Item = (u32, u32)> + '_ {
    let end = counts.iter().rposition(|&n| n > 0).map_or(0, |r| r + 1);
    let below = std::cell::Cell::new((0, false));
    (0..=end).filter_map(move |range| {
        let holds = counts.get(range).is_some_and(|&n| n > 0);
        let (holding, held) = below.replace((below.get().0 + u32::from(holds), holds));
        (range == end || (holds && !held)).then_some((range as u32, holding))
    })
}

/// Whether a run's head marks its ranges holding entries by their spans,
/// and in how many bytes, of its ranges' `counts`: past `BIT_MAP_RANGES`
/// ranges when no larger than a bit each, a bit each otherwise.
fn choose_map(counts: &[u32]) -> (bool, usize) {
    let bits = map_bytes(counts.len());
    (counts.len() > BIT_MAP_RANGES)
        .then(|| 8 * holding_spans(counts).count())
        .map_or((false, bits), |spans| (spans <= bits, spans.min(bits)))
}

/// The bytes of a run's head (after its length), its ranges in `counts`
/// records.
fn head_bytes(counts: &[u32]) -> usize {
    1 + 4 + 8 * split_ranges(counts).count() + choose_map(counts).1
}

/// The largest record of a run, its head's included, whose ranges are in
/// `counts` records (none for an empty one) of `records` bytes in order.
pub fn largest_record(records: &[u32], counts: &[u32]) -> usize {
    let largest = records.iter().copied().max().unwrap_or(0) as usize;
    largest.max(head_bytes(counts))
}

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

/// Every range of a run of `len` entries cut at `cuts` (where ranges 1..
/// begin), the empty ones too: its first and past-last entry.
pub fn range_bounds(cuts: &[usize], len: usize) -> impl Iterator<Item = (usize, usize)> + '_ {
    (0..=cuts.len()).map(move |range| {
        let start = if range == 0 { 0 } else { cuts[range - 1] };
        (start, cuts.get(range).copied().unwrap_or(len))
    })
}

/// A run file's name: the process that writes it and its index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunFileName {
    pub worker: usize,
    pub index: usize,
}

impl RunFileName {
    pub fn to_name(self) -> String {
        format!("w{}-i{}", self.worker, self.index)
    }

    /// A run file's name, or `None` for anything else.
    pub fn parse(name: &str) -> Option<RunFileName> {
        let mut parts = name.split('-');
        let mut field = |tag: char| parts.next()?.strip_prefix(tag)?.parse::<u64>().ok();
        let name = RunFileName {
            worker: field('w')? as usize,
            index: field('i')? as usize,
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

/// The zstd level of the runs when none is set (RUN_COMPRESSION_LEVEL):
/// seekzstdsep's, which is zstd's default.
pub fn default_level() -> i32 {
    CompressOptions::default().level
}

/// What seekzstdsep reads of its input at a time: a record the size of a
/// file's bound and the start of the next one can be buffered together
/// before the record's end is looked for.
const READ_BUF: usize = 32 * 1024;

/// The bytes of a run's bit map of `ranges` ranges, a bit each.
pub fn map_bytes(ranges: usize) -> usize {
    ranges.div_ceil(8)
}

/// A run file being written, on a thread of its own, compressing into `out`
/// at zstd `level` as the runs are appended: by one
/// `convert_records_to_seekable_zst_reader_with_opts`, its frame sized to
/// `max_record` (`create`'s), until a run's record is larger than that; that run and the
/// rest then by one `append_records_with_opts`, whose frames take a record
/// of any size (it cuts the seek table off the file first, after which XFS
/// writes the file out when it is closed: only those files).  The file's
/// writes are seekzstdsep's, so the thread calls `grown` as it takes each
/// buffer and once the writing ends, however it ends (a panic included),
/// for what was written by then; its error stops the file.  Dropped
/// unfinished (an ERROR unwinding), it ends its stream and waits for its
/// thread.
pub struct RunFileWriter {
    /// the buffer the run's bytes are put in, handed to the thread and back
    buf: Vec<u8>,
    to: Option<SyncSender<Handing>>,
    from: Receiver<Vec<u8>>,
    thread: Option<JoinHandle<anyhow::Result<()>>>,
    max_record: usize,
    /// nothing appended yet: a first run has to fit the compression, a
    /// first record goes to the thread without waiting (`hand_record`)
    empty: bool,
    /// the compression not ended for the append yet
    compressing: bool,
}

/// What the writer hands its thread: the runs' bytes, or the end of the
/// compression, after which they go to the append.
enum Handing {
    Bytes(Vec<u8>),
    CompressionEnded,
}

/// The run file's thread failed (or went: its error is in its result).
fn gone() -> io::Error {
    io::Error::other("a run file's writer stopped")
}

impl RunFileWriter {
    /// A new run file into `out`, open to read too (an append reads the seek
    /// table), compressing records of `max_record` bytes at most (the first
    /// run's have to fit), its writes reported to `grown`; the error when its
    /// thread cannot be made.
    pub fn create<G>(
        mut out: File,
        max_record: usize,
        level: i32,
        grown: G,
    ) -> io::Result<RunFileWriter>
    where
        G: FnMut() -> io::Result<()> + Send + 'static,
    {
        let (to, input) = mpsc::sync_channel::<Handing>(1);
        let (back, from) = mpsc::channel();
        let frame_size = max_record + LEN + READ_BUF;
        let thread = std::thread::Builder::new().spawn(move || {
            let mut reader = Handed {
                input,
                back,
                buf: Vec::new(),
                at: 0,
                compression_ended: false,
                grown,
            };
            let written = write_file(&mut reader, &mut out, frame_size, level);
            // what reached the file counted, however the writing ended
            let grown = (reader.grown)();
            written?;
            Ok(grown?)
        })?;
        Ok(RunFileWriter {
            buf: Vec::with_capacity(CHUNK),
            to: Some(to),
            from,
            thread: Some(thread),
            max_record,
            empty: true,
            compressing: true,
        })
    }

    /// The buffer to the thread, and back once it read it whole and
    /// compressed the records ending in it (the one handed before, once
    /// `hand_record` handed a first without waiting).
    fn hand(&mut self) -> anyhow::Result<()> {
        let buf = std::mem::take(&mut self.buf);
        let handed = self.to.as_ref().expect("writing").send(Handing::Bytes(buf));
        match handed.ok().and_then(|()| self.from.recv().ok()) {
            Some(mut buf) => {
                buf.clear();
                self.buf = buf;
                Ok(())
            }
            None => Err(self.failed()),
        }
    }

    /// The compression ended (all handed so far compressed): the next
    /// buffers go to the append.
    fn end_compression(&mut self) -> anyhow::Result<()> {
        self.compressing = false;
        let sent = self
            .to
            .as_ref()
            .expect("writing")
            .send(Handing::CompressionEnded);
        sent.map_err(|_| self.failed())
    }

    /// The thread's error, once it stopped.
    fn failed(&mut self) -> anyhow::Error {
        self.join().err().unwrap_or_else(|| gone().into())
    }

    /// The thread told to stop (its input ended) and joined: what it ended with.
    fn join(&mut self) -> anyhow::Result<()> {
        self.to = None;
        match self.thread.take().map(JoinHandle::join) {
            Some(Ok(result)) => result,
            Some(Err(_)) => Err(anyhow::anyhow!("a run file's writer panicked")),
            None => Err(gone().into()),
        }
    }

    /// Append a run, marked `continues` when it continues the one before it
    /// in key order: its ranges in key order, each in `counts` records (none
    /// for an empty one) of `records` bytes in order, and its entries (each
    /// one's image, then its sort keys or nothing) in `ranges`.  Returns once
    /// the run is compressed (its last frame is ended by the next record or
    /// `finish`).  The entries' bytes.
    pub fn append_run<'a, E>(
        &mut self,
        records: &[u32],
        counts: &[u32],
        continues: bool,
        ranges: impl Iterator<Item = E>,
    ) -> anyhow::Result<u64>
    where
        E: Iterator<Item = (&'a [u8], &'a [u8])>,
    {
        let largest = largest_record(records, counts);
        if self.compressing && largest > self.max_record {
            anyhow::ensure!(
                !self.empty,
                "a first run's record of {largest} bytes does not fit its file's {}",
                self.max_record
            );
            // what was handed is compressed: the last run's buffer came back
            self.end_compression()?;
        }
        self.empty = false;
        // the head: the mark, the ranges in more than one record with how
        // many, the ranges holding entries by their spans or a bit each
        let head = head_bytes(counts) as u32;
        let (spans, map) = choose_map(counts);
        self.buf.extend_from_slice(&head.to_le_bytes());
        self.buf.push(u8::from(continues) | (u8::from(spans) << 1));
        let split = split_ranges(counts).count() as u32;
        self.buf.extend_from_slice(&split.to_le_bytes());
        for (range, n) in split_ranges(counts) {
            put_pair(&mut self.buf, range as u32, n);
        }
        if spans {
            for (range, holding) in holding_spans(counts) {
                put_pair(&mut self.buf, range, holding);
            }
        } else {
            let at = self.buf.len();
            self.buf.resize(at + map, 0);
            for (range, _) in counts.iter().enumerate().filter(|(_, &n)| n > 0) {
                self.buf[at + range / 8] |= 1 << (range % 8);
            }
        }
        let mut raw = 0;
        let mut records = records.iter();
        for (&n, mut entries) in counts.iter().zip(ranges) {
            for &bytes in records.by_ref().take(n as usize) {
                self.buf.extend_from_slice(&bytes.to_le_bytes());
                let mut left = bytes as usize;
                while left > 0 {
                    let Some((image, keys)) = entries.next() else {
                        anyhow::bail!("a run's range holds less than it says");
                    };
                    let len = entry_bytes(image.len(), keys);
                    anyhow::ensure!(len <= left, "a run's range holds more than it says");
                    if self.buf.len() + len > CHUNK && !self.buf.is_empty() {
                        self.hand()?;
                    }
                    let at = self.buf.len();
                    self.buf.resize(at + len, 0);
                    put_entry(&mut self.buf[at..], image, keys);
                    left -= len;
                }
                raw += u64::from(bytes);
            }
            anyhow::ensure!(
                entries.next().is_none(),
                "a run's range holds more than it says"
            );
        }
        self.hand()?;
        Ok(raw)
    }

    /// Append the `entries` (each one's image, then its sort keys or
    /// nothing), in key order, as records cut between them at `cap` bytes
    /// (an entry larger one of its own) with no head: a merge's file of
    /// its own (`RunReader::open_records`).  The thread compresses the
    /// first record while the next are filled in a second buffer, handed
    /// once one more of `cap` bytes would pass the chunk, and so on, so it
    /// returns once the last is handed (`finish` waits for its
    /// compression).  The entries' bytes.
    pub fn append_records<'a>(
        &mut self,
        entries: impl Iterator<Item = (&'a [u8], &'a [u8])>,
        cap: usize,
    ) -> anyhow::Result<u64> {
        let mut raw = 0;
        // where the record being filled starts in the buffer, its length first
        let mut start = 0;
        for (image, keys) in entries {
            let len = entry_bytes(image.len(), keys);
            if starts_record(self.buf.len().saturating_sub(start + LEN), len, cap) {
                self.end_record(start);
                if self.empty || self.buf.len() + LEN + cap > CHUNK {
                    self.hand_record()?;
                }
                start = self.buf.len();
            }
            if self.buf.len() == start {
                self.buf.resize(start + LEN, 0);
            }
            let at = self.buf.len();
            self.buf.resize(at + len, 0);
            put_entry(&mut self.buf[at..], image, keys);
            raw += len as u64;
        }
        if self.buf.len() > start {
            self.end_record(start);
        }
        if !self.buf.is_empty() {
            self.hand_record()?;
        }
        Ok(raw)
    }

    /// The record filled from `start` in the buffer, its length put before it.
    fn end_record(&mut self, start: usize) {
        let len = (self.buf.len() - start - LEN) as u32;
        self.buf[start..start + LEN].copy_from_slice(&len.to_le_bytes());
    }

    /// The records in the buffer to the thread: the first one without
    /// waiting, the next ones filled in a second buffer then, each hand
    /// taking back the one handed before.
    fn hand_record(&mut self) -> anyhow::Result<()> {
        if !std::mem::replace(&mut self.empty, false) {
            return self.hand();
        }
        let buf = std::mem::take(&mut self.buf);
        let handed = self.to.as_ref().expect("writing").send(Handing::Bytes(buf));
        handed.map_err(|_| self.failed())
    }

    /// The run file finished: its last frame ended, its seek table written.
    pub fn finish(mut self) -> anyhow::Result<()> {
        self.join()
    }
}

impl Drop for RunFileWriter {
    fn drop(&mut self) {
        let _ = self.join();
    }
}

/// The file's records read from `reader` into `out`: compressed, its frame
/// `frame_size`, until the writer ends the compression; then appended.
fn write_file<G: FnMut() -> io::Result<()>>(
    reader: &mut Handed<G>,
    out: &mut File,
    frame_size: usize,
    level: i32,
) -> anyhow::Result<()> {
    let options = CompressOptions {
        max_of_separator: Some(1),
        // as the run files had none
        checksum: false,
        level,
        ..CompressOptions::default()
    };
    convert_records_to_seekable_zst_reader_with_opts(
        &mut *reader,
        &mut *out,
        frame_size,
        true,
        by_le32_prefix,
        Some(1),
        Some(options),
    )?;
    if reader.compression_ended {
        append_records_with_opts(
            out,
            &mut *reader,
            // not looked for: the finder ends the records
            b"\n",
            OnMissingSeparator::Refuse,
            level,
            Some(1),
            AppendOptions::new()
                .trust_records_per_frame(true)
                .with_finder(by_le32_prefix),
        )?;
    }
    Ok(())
}

/// The runs' bytes as the writer hands them over, read on its thread: each
/// buffer goes back once it is read whole and the next one is asked for (the
/// records ending in it compressed by then, and `grown` called for their
/// writes); the compression's stream ends when the writer ends it or stops
/// handing, the append's when it stops handing.
struct Handed<G: FnMut() -> io::Result<()>> {
    input: Receiver<Handing>,
    back: mpsc::Sender<Vec<u8>>,
    buf: Vec<u8>,
    at: usize,
    /// the compression's stream ended by the writer, for the append
    compression_ended: bool,
    grown: G,
}

impl<G: FnMut() -> io::Result<()>> Drop for Handed<G> {
    /// A panic on the thread skips its last `grown`: what reached the file
    /// is counted here then (the panic is what the writer reports).
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = (self.grown)();
        }
    }
}

impl<G: FnMut() -> io::Result<()>> Read for Handed<G> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.at == self.buf.len() {
            if self.buf.capacity() > 0 {
                let read = std::mem::take(&mut self.buf);
                self.back.send(read).map_err(|_| gone())?;
                self.at = 0;
            }
            match self.input.recv() {
                Ok(Handing::Bytes(buf)) => {
                    (self.grown)()?;
                    (self.buf, self.at) = (buf, 0);
                }
                Ok(Handing::CompressionEnded) => {
                    self.compression_ended = true;
                    return Ok(0);
                }
                Err(_) => return Ok(0),
            }
        }
        let n = out.len().min(self.buf.len() - self.at);
        out[..n].copy_from_slice(&self.buf[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

/// The errno of the failed system call behind `err`, if one failed (not when
/// a run file's contents are wrong).
pub fn errno_of(err: &anyhow::Error) -> Option<i32> {
    err.chain()
        .find_map(|e| e.downcast_ref::<io::Error>()?.raw_os_error())
}

/// The indexes whose run files a process opened, the one used the longest
/// ago first: whose files to close when it can open no more.
#[derive(Default)]
pub struct Recency(Vec<usize>);

impl Recency {
    /// Index `index` used now.
    pub fn touch(&mut self, index: usize) {
        self.0.retain(|&i| i != index);
        self.0.push(index);
    }

    /// The index used the longest ago whose files are `open`, taken out.
    pub fn take_oldest(&mut self, open: impl Fn(usize) -> bool) -> Option<usize> {
        let at = self.0.iter().position(|&i| open(i))?;
        Some(self.0.remove(at))
    }
}

/// A run file open for reading its runs' ranges.
pub struct RunReader {
    reader: RecordReader<NoVerify, FrameSource>,
    runs: Vec<RunHead>,
}

/// A run's head, read: the frame after it, its mark, its ranges in more
/// than one record (with how many, in range order) and its ranges holding
/// entries as it marks them, by their spans (`spans`) or a bit each.
struct RunHead {
    first: usize,
    continues: bool,
    spans: bool,
    split: Vec<(u32, u32)>,
    map: Vec<u8>,
}

impl RunHead {
    /// The head in `bytes` (its record's, after their length) of a run whose
    /// first range is at frame `first`.
    fn read(bytes: &[u8], first: usize) -> anyhow::Result<RunHead> {
        let short = || anyhow::anyhow!("not a run file: a run's head of {} bytes", bytes.len());
        let ([mark, n @ ..], rest) = bytes.split_first_chunk::<5>().ok_or_else(short)?;
        let n = u32::from_le_bytes(*n) as usize;
        let (split, map) = rest.split_at_checked(8 * n).ok_or_else(short)?;
        // each a range, then how many records
        let (split, _) = split.as_chunks::<8>();
        let split = split.iter().map(read_pair);
        if let Some((_, n)) = split.clone().find(|&(_, n)| n < 2) {
            anyhow::bail!("not a run file: a range in {n} records listed");
        }
        Ok(RunHead {
            first,
            continues: mark & 1 != 0,
            spans: mark & 2 != 0,
            split: split.collect(),
            map: map.to_vec(),
        })
    }

    /// The ranges below `range` holding entries, and whether it holds any
    /// (none past a bit map).
    fn count_below(&self, range: usize) -> Option<(usize, bool)> {
        if self.spans {
            // the last span starting at `range` or below (none before the
            // first, whose ranges below hold none), and the next one's
            let (pairs, _) = self.map.as_chunks::<8>();
            let at = pairs.partition_point(|p| read_pair(p).0 as usize <= range);
            let (start, holding) = at.checked_sub(1).map_or((0, 0), |at| read_pair(&pairs[at]));
            let next = pairs.get(at).map_or(holding, |p| read_pair(p).1) as usize;
            let below = (holding as usize + (range - start as usize)).min(next);
            return Some((below, below < next));
        }
        let (byte, bit) = (range / 8, range % 8);
        let &at = self.map.get(byte)?;
        let below: u32 = self.map[..byte].iter().map(|b| b.count_ones()).sum();
        let below = below + (at & ((1 << bit) - 1)).count_ones();
        Some((below as usize, at & (1 << bit) != 0))
    }

    /// The ranges holding entries: by spans, their last pair's.
    fn count_holding(&self) -> usize {
        if self.spans {
            return self.map.last_chunk().map_or(0, |p| read_pair(p).1) as usize;
        }
        self.map.iter().map(|b| b.count_ones()).sum::<u32>() as usize
    }
}

/// The records of the file at `path`, each found by its length.
fn record_reader(path: &Path) -> anyhow::Result<RecordReader<NoVerify, FrameSource>> {
    RecordReader::open_with_opts(RecordReaderOpenOptions {
        path: Some(path.to_path_buf()),
        boundary: Some(Boundary::Finder(Box::new(by_le32_prefix))),
        ..RecordReaderOpenOptions::new()
    })
}

impl RunReader {
    /// The run file at `path`, its runs' heads read.
    pub fn open(path: &Path) -> anyhow::Result<RunReader> {
        let mut reader = record_reader(path)?;
        let frames = reader.frame_count();
        let mut runs = Vec::new();
        let mut frame = 0;
        while frame < frames {
            // the head in seekzstdsep's window: its bytes after their length read out
            let head = match reader.records_from(frame).next() {
                Some(record) => RunHead::read(&record?[LEN..], frame + 1)?,
                None => anyhow::bail!("a run file ends before its frame {frame}"),
            };
            // a record for each range holding entries, more for a range in several
            let more: usize = head.split.iter().map(|&(_, n)| n as usize - 1).sum();
            frame += 1 + head.count_holding() + more;
            runs.push(head);
        }
        anyhow::ensure!(
            frame == frames,
            "not a run file: its heads count {frame} frames of {frames}"
        );
        Ok(RunReader { reader, runs })
    }

    /// The file of records alone at `path` (`RunFileWriter::append_records`'),
    /// read as one run whose range `range` they all hold.
    pub fn open_records(path: &Path, range: usize) -> anyhow::Result<RunReader> {
        let reader = record_reader(path)?;
        let frames = reader.frame_count() as u32;
        // one span of the one range, then the range past it and the one
        // range holding entries
        let mut map = Vec::new();
        put_pair(&mut map, range as u32, 0);
        put_pair(&mut map, range as u32 + 1, 1);
        let split = (frames > 1).then_some((range as u32, frames));
        let head = RunHead {
            first: 0,
            continues: false,
            spans: true,
            split: split.into_iter().collect(),
            map,
        };
        Ok(RunReader {
            reader,
            runs: vec![head],
        })
    }

    pub fn runs(&self) -> usize {
        self.runs.len()
    }

    /// Whether run `run` continues the one before it in key order.
    pub fn continues(&self, run: usize) -> bool {
        self.runs[run].continues
    }

    /// The frames of run `run`'s range `range`, its records (none past the
    /// file's runs or ranges, or when it holds no entries): after the run's
    /// head, those of the ranges below it.
    pub fn find_records(&self, run: usize, range: usize) -> Range<usize> {
        let Some(head) = self.runs.get(run) else {
            return 0..0;
        };
        let Some((below, holds)) = head.count_below(range) else {
            return 0..0;
        };
        let mut start = head.first + below;
        let mut count = usize::from(holds);
        for &(r, n) in &head.split {
            match (r as usize).cmp(&range) {
                Ordering::Less => start += n as usize - 1,
                Ordering::Equal => count = n as usize,
                Ordering::Greater => break,
            }
        }
        start..start + count
    }

    /// The entries' bytes of the record at `frame`.
    pub fn record_bytes(&self, frame: usize) -> usize {
        let size = self.reader.frame_decompressed_size(frame);
        size.map_or(0, |n| n.saturating_sub(LEN as u64)) as usize
    }

    /// The entries' bytes run `run` holds of range `range`.
    pub fn bytes(&self, run: usize, range: usize) -> u64 {
        let frames = self.find_records(run, range);
        frames.map(|frame| self.record_bytes(frame) as u64).sum()
    }

    /// Run `run`'s range `range` whole into `dst`, which has its bytes.
    pub fn read(&mut self, run: usize, range: usize, dst: &mut [u8]) -> anyhow::Result<()> {
        let bytes = self.bytes(run, range);
        anyhow::ensure!(
            bytes == dst.len() as u64,
            "a run's range holds {bytes} bytes, its buffer takes {}",
            dst.len()
        );
        self.read_frames(self.find_records(run, range), dst)
    }

    /// The records at `frames` one after another into `dst`, through one
    /// iterator, which arms once.
    fn read_frames(&mut self, frames: Range<usize>, dst: &mut [u8]) -> anyhow::Result<()> {
        let mut records = self.reader.records_from(frames.start);
        let mut at = 0;
        for frame in frames {
            let record = match records.next() {
                Some(record) => record?,
                None => anyhow::bail!("a run file ends before its frame {frame}"),
            };
            // the record in seekzstdsep's window: its bytes after their length copied out
            let entries = &record[LEN..];
            dst[at..at + entries.len()].copy_from_slice(entries);
            at += entries.len();
        }
        Ok(())
    }

    /// The records of `frames` (of `find_records`') that fit `dst` one after
    /// another from the first, which it holds (`record_bytes`), read into it
    /// through one iterator, `frames` then after them: their bytes.
    pub fn read_records(
        &mut self,
        frames: &mut Range<usize>,
        dst: &mut [u8],
    ) -> anyhow::Result<usize> {
        let (start, mut len) = (frames.start, 0);
        for frame in start..frames.end {
            let bytes = self.record_bytes(frame);
            if frame > start && len + bytes > dst.len() {
                break;
            }
            len += bytes;
            frames.start = frame + 1;
        }
        self.read_frames(start..frames.start, &mut dst[..len])?;
        Ok(len)
    }
}
