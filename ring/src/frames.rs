//! A seekable zstd input (the layout seekzstdsep writes): the seek table at
//! the end of the file lists every frame's compressed and decompressed size,
//! every frame ends at a record boundary and all frames but the last hold the
//! same number of records. Each processing worker opens its own reader and
//! reuses it for its assigned frames; nothing here calls into PostgreSQL.
//!
//! Format: <https://github.com/facebook/zstd/blob/dev/contrib/seekable_format/zstd_seekable_compression_format.md>

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use seekzstdsep::find::{by_fixed, by_separator, Boundary};
use seekzstdsep::seekzstdsep_lib::count_records_in_buf;
pub use seekzstdsep::RecordChainExt;
use seekzstdsep::{FrameSource, NoVerify, RecordReader, RecordReaderOpenOptions};

pub mod inputs;

type OpenedReader = RecordReader<NoVerify, FrameSource>;

pub const TARGET_FRAME_BYTES: usize = 1024 * 1024;

/// One data frame of the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame {
    /// the decompressed bytes
    pub size: u32,
}

#[derive(Debug)]
pub enum FrameError {
    Io(i32),
    /// what the seek table should have said at that point
    Format(&'static str),
    /// zstd's error name for frame `0`
    Decompress(usize, String),
    Library(String),
    /// a frame but the last off frame 0's record count: the ERROR and how to
    /// write the file again
    Count(String, String),
}

/// The seek table: the frames in file order.
#[derive(Clone, Debug)]
pub struct SeekTable {
    frames: Vec<Frame>,
    total: u64,
    max_size: u32,
}

fn library(e: anyhow::Error) -> FrameError {
    match e.downcast_ref::<std::io::Error>() {
        Some(e) => FrameError::Io(e.raw_os_error().unwrap_or(0)),
        None => FrameError::Library(format!("{e:#}")),
    }
}

impl SeekTable {
    fn from_reader(reader: &OpenedReader) -> Result<Self, FrameError> {
        let frames = (0..reader.frame_count())
            .map(|i| {
                let size = reader
                    .frame_decompressed_size(i)
                    .ok_or(FrameError::Format("a decompressed frame size"))?;
                Ok(Frame {
                    size: u32::try_from(size)
                        .map_err(|_| FrameError::Format("a 32-bit frame size"))?,
                })
            })
            .collect::<Result<Vec<_>, FrameError>>()?;
        Ok(Self {
            total: frames.iter().map(|f| u64::from(f.size)).sum(),
            max_size: frames.iter().map(|f| f.size).max().unwrap_or(0),
            frames,
        })
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    pub fn frame(&self, i: usize) -> Frame {
        self.frames[i]
    }

    /// The decompressed bytes of the whole file.
    pub fn total_bytes(&self) -> u64 {
        self.total
    }

    /// The largest decompressed frame size reported by the reader.
    pub fn max_frame_bytes(&self) -> u32 {
        self.max_size
    }

    /// Worker `w` of `n`'s frames: the contiguous `n`th part of the file.
    pub fn share(&self, w: usize, n: usize) -> Range<usize> {
        share(self.frames.len(), w, n)
    }
}

/// Worker `w` of `n`'s frames of `frames`: the contiguous `n`th part.
pub fn share(frames: usize, w: usize, n: usize) -> Range<usize> {
    (frames * w / n)..(frames * (w + 1) / n)
}

/// The input record number (0-based) of frame `i`'s first record, given
/// every frame but the last holds `per_frame` records.
pub fn first_record(i: usize, per_frame: u64) -> u64 {
    i as u64 * per_frame
}

/// Whether frame `i` holds no record past the first `skip` of the input
/// (pg_bulkload's SKIP/OFFSET): a whole frame to leave unread.  True for
/// the last frame too, whose records are fewer.
pub fn skipped(i: usize, per_frame: u64, skip: u64) -> bool {
    (i as u64 + 1) * per_frame <= skip
}

/// A record's place in the input as one number: frame `frame`, byte
/// `offset` of its decompressed bytes.
pub fn raw_position(frame: usize, offset: usize) -> u64 {
    ((frame as u64) << 32) | offset as u64
}

/// The frame and the byte offset `raw_position` packed.
pub fn raw_frame_offset(position: u64) -> (usize, usize) {
    ((position >> 32) as usize, (position & 0xffff_ffff) as usize)
}

/// How a sample of `positions` random positions reads a file of `nframes`
/// frames: the frames to decompress and the positions taken from each, so
/// that no frame is decompressed for one position while others would do.
/// Fewer positions than frames: that many frames, one position each;
/// otherwise every frame, with the positions spread over them.
pub fn sample_plan(positions: usize, nframes: usize) -> (usize, usize) {
    if nframes == 0 || positions == 0 {
        (0, 0)
    } else if positions < nframes {
        (positions, 1)
    } else {
        (nframes, positions.div_ceil(nframes))
    }
}

/// The heap pages a loading process claims at a time (an extent) when it
/// loads `share_bytes` of input: the share in `claims` pieces, taking the
/// heap's bytes for the input's, so that its loadstatus writes (one per
/// claim, an fsync each) and the empty pages of its last extent are both
/// bounded by 1/`claims` of the share.  Never below `min_blocks` (a small
/// load) nor above `max_blocks` (the pages buffered at once).
pub fn extent_blocks(
    share_bytes: u64,
    block_bytes: u64,
    claims: u64,
    min_blocks: u32,
    max_blocks: u32,
) -> u32 {
    let blocks = share_bytes / block_bytes / claims.max(1);
    (blocks.min(max_blocks as u64) as u32).max(min_blocks)
}

/// Frames consumed and library iterator time (including I/O). The library
/// does not expose separate I/O timing, so read_ns is zero on this path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameStats {
    pub frames: u64,
    pub read_ns: u64,
    pub decompress_ns: u64,
}

/// A file and its seek table, with the state to decompress one frame at a time.
#[derive(Clone)]
pub struct FrameReader {
    path: PathBuf,
    table: Arc<SeekTable>,
    records: Arc<Mutex<OpenedReader>>,
    per_frame: usize,
    total: Option<u64>,
    stride: Option<u32>,
    whole: bool,
    stats: FrameStats,
    /// of one of several input files, the file (from 0) and the files, which
    /// an ERROR names (inputs::input_file)
    of_list: Option<(usize, usize)>,
}

struct RecordBuffer<'a> {
    bytes: &'a mut Vec<u8>,
    ends: Option<&'a mut Vec<usize>>,
}

/// A worker's first input frame, kept intact while its sample is inspected.
/// Moving this into `walk_first` transfers the buffer, without copying it.
pub struct FirstFrame {
    frame: usize,
    bytes: Vec<u8>,
    ends: Vec<usize>,
}

impl FirstFrame {
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn frame(&self) -> usize {
        self.frame
    }

    pub fn record_ends(&self) -> &[usize] {
        &self.ends
    }
}

impl FrameReader {
    pub fn first(
        &mut self,
        mut frames: Range<usize>,
        per_frame: u64,
        skip: u64,
    ) -> Result<Option<FirstFrame>, (usize, FrameError)> {
        let Some(frame) = frames.find(|&i| !skipped(i, per_frame, skip)) else {
            return Ok(None);
        };
        let mut bytes = Vec::with_capacity(self.table.max_frame_bytes() as usize + 1);
        let mut ends = Vec::with_capacity(self.per_frame);
        self.read_records_into(frame, &mut bytes, &mut ends)
            .map_err(|e| (frame, e))?;
        Ok(Some(FirstFrame { frame, bytes, ends }))
    }

    pub fn open(path: impl AsRef<Path>) -> Result<FrameReader, FrameError> {
        Self::open_with(path, None)
    }

    pub fn open_with(path: impl AsRef<Path>, stride: Option<u32>) -> Result<Self, FrameError> {
        let path = path.as_ref().to_path_buf();
        let open = |boundary| {
            let mut opts = RecordReaderOpenOptions::new();
            opts.path = Some(path.clone());
            opts.boundary = Some(boundary);
            RecordReader::open_with_opts(opts)
        };
        let started = Instant::now();
        let boundary = match stride {
            Some(n) => Boundary::Finder(Box::new(by_fixed(n as usize))),
            None => Boundary::Separator(b"\n".to_vec()),
        };
        let result = open(boundary);
        let result = if stride.is_none() {
            result.or_else(|_| open(Boundary::Separator(b"\r".to_vec())))
        } else {
            result
        };
        let (result, whole) = if stride.is_none() && result.is_err() {
            (open(Boundary::Finder(Box::new(by_fixed(1)))), true)
        } else {
            (result, false)
        };
        let reader = result.map_err(library)?;
        if whole && reader.frame_count() > 1 {
            return Err(FrameError::Format(
                "CSV records must end at frame boundaries",
            ));
        }
        let table = SeekTable::from_reader(&reader)?;
        let per_frame = if whole { 1 } else { reader.records_per_frame() };
        Ok(Self {
            path,
            table: Arc::new(table),
            records: Arc::new(Mutex::new(reader)),
            per_frame,
            total: None,
            stride,
            whole,
            stats: FrameStats {
                frames: 1,
                read_ns: 0,
                decompress_ns: started.elapsed().as_nanos() as u64,
            },
            of_list: None,
        })
    }

    pub fn table(&self) -> &SeekTable {
        &self.table
    }

    /// The complete record count before starting processing workers: the
    /// whole fixed-length records, without the tail (`tail_bytes`), or the
    /// opened library reader's count. A whole-file fallback is one CSV record.
    pub fn total_records(&mut self) -> Result<u64, FrameError> {
        if self.whole {
            return Ok(1);
        }
        if let Some(total) = self.total {
            return Ok(total);
        }
        // the library refuses a fixed-length file with a tail
        if let Some(stride) = self.stride {
            return Ok(self.table.total_bytes() / stride as u64);
        }
        let total = self
            .records
            .lock()
            .map_err(|_| FrameError::Library("frame reader factory panicked".into()))?
            .total_records()
            .map(|n| n as u64)
            .map_err(library)?;
        self.total = Some(total);
        Ok(total)
    }

    /// The bytes after the last whole fixed-length record, which no record
    /// holds (0 for lines).
    pub fn tail_bytes(&self) -> u64 {
        self.stride
            .map_or(0, |stride| self.table.total_bytes() % stride as u64)
    }

    pub fn stats(&self) -> FrameStats {
        self.stats
    }

    /// Decompress frame `i` into `out`, replacing its contents.
    pub fn read_into(&mut self, i: usize, out: &mut Vec<u8>) -> Result<(), FrameError> {
        out.clear();
        self.read_to(
            i,
            &mut RecordBuffer {
                bytes: out,
                ends: None,
            },
        )?;
        if let Some(stride) = self.stride {
            let size = self.table.frame(i).size as usize;
            let tail = size % stride as usize;
            if tail != 0 {
                let mut opts = RecordReaderOpenOptions::new();
                opts.path = Some(self.path.clone());
                opts.boundary = Some(Boundary::Finder(Box::new(by_fixed(1))));
                let mut bytes = RecordReader::open_with_opts(opts).map_err(library)?;
                let from = i * bytes.records_per_frame() + size - tail;
                bytes.records_to(from, tail, out).map_err(library)?;
            }
        }
        Ok(())
    }

    pub fn read_records_into(
        &mut self,
        i: usize,
        bytes: &mut Vec<u8>,
        ends: &mut Vec<usize>,
    ) -> Result<(), FrameError> {
        bytes.clear();
        ends.clear();
        self.read_to(
            i,
            &mut RecordBuffer {
                bytes,
                ends: Some(ends),
            },
        )
    }

    fn read_to(&mut self, i: usize, out: &mut RecordBuffer<'_>) -> Result<(), FrameError> {
        let mut records = self
            .records
            .lock()
            .map_err(|_| FrameError::Library("input reader panicked".into()))?;
        let start = Instant::now();
        if self.whole {
            let start = i * records.records_per_frame();
            let count = if i + 1 == self.table.len() {
                usize::MAX
            } else {
                records.records_per_frame()
            };
            for record in records.records_from(start).take(count) {
                let record = record.map_err(|e| FrameError::Decompress(i, format!("{e:#}")))?;
                out.bytes.extend_from_slice(&record);
            }
            if let Some(ends) = &mut out.ends {
                ends.push(out.bytes.len());
            }
        } else {
            let count = if let Some(stride) = self.stride {
                self.table.frame(i).size as usize / stride as usize
            } else if i + 1 == self.table.len() {
                usize::MAX
            } else {
                self.per_frame
            };
            for record in records.records_from(i * self.per_frame).take(count) {
                let record = record.map_err(|e| FrameError::Decompress(i, format!("{e:#}")))?;
                out.bytes.extend_from_slice(&record);
                if let Some(ends) = &mut out.ends {
                    ends.push(out.bytes.len());
                }
            }
            // the read starts at the frame's first record: P of them end
            // where the frame does only if it holds P
            let (read, size) = (out.bytes.len(), self.table.frame(i).size as usize);
            if self.stride.is_none() && i + 1 < self.table.len() && read != size {
                // counted for the ERROR alone: the records ending in the frame
                let actual = records
                    .records_from(i * self.per_frame)
                    .map_while(Result::ok)
                    .scan(0, |end, record| {
                        *end += record.len();
                        Some(*end)
                    })
                    .take_while(|&end| end <= size)
                    .count();
                let file = match self.of_list {
                    Some((k, n)) => inputs::input_file(&self.path, k, n),
                    None => format!("input file \"{}\"", self.path.display()),
                };
                return Err(FrameError::Count(
                    format!(
                        "{file} frame {i} holds {actual} records, not {}: every frame but the \
                         last holds the records of frame 0",
                        self.per_frame
                    ),
                    // a record takes a byte at least
                    inputs::rewrite_hint(
                        &self.path,
                        self.per_frame as u64,
                        self.table.total_bytes(),
                        "",
                        "",
                    ),
                ));
            }
        }
        self.stats.frames += 1;
        self.stats.decompress_ns += start.elapsed().as_nanos() as u64;
        Ok(())
    }

    /// The records of every frame but the last: frame 0's, counted by
    /// `separator`, or by `stride` bytes per record when it is given.
    pub fn records_per_frame(
        &mut self,
        separator: &[u8],
        stride: Option<u32>,
    ) -> Result<u64, FrameError> {
        if self.table.is_empty() {
            return Ok(0);
        }
        match stride {
            Some(s) if Some(s) == self.stride => Ok(self.per_frame as u64),
            Some(s) => Ok(self.table.frame(0).size as u64 / s as u64),
            // a lone frame's takes its last record unended too: counted
            // when asked, not to open the file
            None if separator == b"\n" && self.table.len() == 1 => self.total_records(),
            None if separator == b"\n" => Ok(self.per_frame as u64),
            None => {
                let mut out = Vec::new();
                self.read_into(0, &mut out)?;
                Ok(count_records(&out, separator))
            }
        }
    }

    /// Call `f` with each frame of `frames` in order, skipping the whole
    /// frames before the input's first `skip` records, until `stop` says so
    /// (asked before each frame is read).  `f` gets the frame, its first
    /// record and its bytes in `buf`.  A read that fails names its frame.
    pub fn walk(
        &mut self,
        frames: Range<usize>,
        per_frame: u64,
        skip: u64,
        stop: impl Fn() -> bool,
        buf: &mut Vec<u8>,
        f: impl FnMut(usize, u64, &mut Vec<u8>),
    ) -> Result<(), (usize, FrameError)> {
        self.walk_first(frames, per_frame, skip, stop, buf, None, f)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn walk_first(
        &mut self,
        frames: Range<usize>,
        per_frame: u64,
        skip: u64,
        stop: impl Fn() -> bool,
        buf: &mut Vec<u8>,
        first: Option<FirstFrame>,
        mut f: impl FnMut(usize, u64, &mut Vec<u8>),
    ) -> Result<(), (usize, FrameError)> {
        self.walk_records_first(
            frames,
            per_frame,
            skip,
            stop,
            buf,
            first,
            |frame, record, bytes, _| f(frame, record, bytes),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn walk_records_first(
        &mut self,
        frames: Range<usize>,
        per_frame: u64,
        skip: u64,
        stop: impl Fn() -> bool,
        buf: &mut Vec<u8>,
        first: Option<FirstFrame>,
        mut f: impl FnMut(usize, u64, &mut Vec<u8>, &[usize]),
    ) -> Result<(), (usize, FrameError)> {
        if let Some(first) = &first {
            assert_eq!(
                Some(first.frame),
                frames.clone().find(|&i| !skipped(i, per_frame, skip)),
                "the retained frame must be the first frame consumed"
            );
        }
        let mut ends = Vec::new();
        let first = first.map(|first| {
            *buf = first.bytes;
            ends = first.ends;
            first.frame
        });
        for i in frames {
            if skipped(i, per_frame, skip) {
                continue;
            }
            if stop() {
                break;
            }
            if first != Some(i) {
                self.read_records_into(i, buf, &mut ends)
                    .map_err(|e| (i, e))?;
            }
            f(i, first_record(i, per_frame), buf, &ends);
        }
        Ok(())
    }
}

/// Reads a record back by its `raw_position`, for the bad file: the frame
/// is decompressed again and kept for the next record of the same frame.
pub struct RecordBytes {
    reader: inputs::InputReader,
    frame: Option<usize>,
    buf: Vec<u8>,
}

impl RecordBytes {
    pub fn open(path: impl AsRef<Path>) -> Result<RecordBytes, FrameError> {
        Self::open_with(path, None)
    }

    pub fn open_with(
        path: impl AsRef<Path>,
        stride: Option<u32>,
    ) -> Result<RecordBytes, FrameError> {
        let reader = FrameReader::open_with(path, stride)?;
        Ok(Self::from_reader(reader))
    }

    pub fn from_reader(reader: FrameReader) -> Self {
        let buf = Vec::with_capacity(reader.table().max_frame_bytes() as usize);
        RecordBytes {
            reader: inputs::InputReader::from_reader(reader),
            frame: None,
            buf,
        }
    }

    /// The bytes of the input files `reader` reads, by their position in
    /// the frames of all of them.
    pub fn from_inputs(reader: inputs::InputReader) -> RecordBytes {
        RecordBytes {
            reader,
            frame: None,
            buf: Vec::new(),
        }
    }

    /// The input files it reads.
    pub fn inputs(&self) -> &inputs::Inputs {
        self.reader.inputs()
    }

    /// The `len` bytes at `position`.
    pub fn at(&mut self, position: u64, len: usize) -> Result<&[u8], FrameError> {
        let (frame, offset) = raw_frame_offset(position);
        if self.frame != Some(frame) {
            self.reader.read_into(frame, &mut self.buf)?;
            self.frame = Some(frame);
        }
        self.buf
            .get(offset..offset + len)
            .ok_or(FrameError::Format("a record inside its frame"))
    }
}

/// The records in a frame's bytes, including an unterminated final record.
pub fn count_records(data: &[u8], separator: &[u8]) -> u64 {
    if separator.is_empty() {
        return data.len() as u64 + 1;
    }
    let finder = memchr::memmem::Finder::new(separator);
    let find = by_separator(&finder);
    count_records_in_buf(data, |rest| {
        find(rest).or_else(|| (!rest.is_empty()).then_some(rest.len()))
    })
    .expect("buffer counting is infallible") as u64
}
