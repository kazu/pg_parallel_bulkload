//! Several input files read as one, in their given order.

use std::cmp::Ordering;
use std::ops::Range;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use glob::{MatchOptions, Pattern};

use super::{first_record, skipped, FirstFrame, FrameError, FrameReader, FrameStats};

/// The input files in their order, and where each one's frames are in the
/// frames of all of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inputs {
    paths: Vec<PathBuf>,
    /// file k's frames are `starts[k]..starts[k + 1]` of all of them
    starts: Vec<usize>,
    total_bytes: u64,
}

impl Inputs {
    /// The files at `paths` of the counts `files`, their bytes the sum of
    /// the files'.
    pub fn new(paths: Vec<PathBuf>, files: &[FileCounts]) -> Self {
        let total_bytes = files.iter().map(|c| c.bytes).sum();
        let ends = files.iter().scan(0, |end, c| {
            *end += c.frames;
            Some(*end)
        });
        Inputs {
            paths,
            starts: std::iter::once(0).chain(ends).collect(),
            total_bytes,
        }
    }

    /// A worker's files at `paths` from file `k`, its first frame `start` of
    /// all of them (`first_file`): the files before `k` hold none of its
    /// frames, and those of each from `k` on are counted as it opens it
    /// (InputReader).  Their bytes are not known.
    pub fn from_file(paths: Vec<PathBuf>, k: usize, start: usize) -> Self {
        Inputs {
            paths,
            starts: vec![start; k + 1],
            total_bytes: 0,
        }
    }

    pub fn files(&self) -> usize {
        self.paths.len()
    }

    /// The frames of all the files.
    pub fn frames(&self) -> usize {
        self.starts[self.paths.len()]
    }

    pub fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    pub fn path(&self, k: usize) -> &Path {
        &self.paths[k]
    }

    /// The file of `frame` of all the files, and the frame in that file.
    pub fn locate(&self, frame: usize) -> (usize, usize) {
        let k = self.starts.partition_point(|&s| s <= frame) - 1;
        (k, frame - self.starts[k])
    }

    /// The file a worker of `frames` (of all the files) opens first and its
    /// first frame of all of them: the first holding one of them past the
    /// first `skip` records, or, holding none, the file of `frames.end`.
    pub fn first_file(&self, frames: Range<usize>, per_frame: u64, skip: u64) -> (usize, usize) {
        let k = (0..self.files())
            .find(|&k| self.span(k, &frames, per_frame, skip).is_some())
            .unwrap_or_else(|| self.locate(frames.end).0);
        (k, self.starts[k])
    }

    /// File `k`'s part of `frames` (of all the files), its frames counted,
    /// if it holds a frame past the first `skip` records: its first frame of
    /// all of them, and `frames` and `skip` counted in the file.
    fn span(
        &self,
        k: usize,
        frames: &Range<usize>,
        per_frame: u64,
        skip: u64,
    ) -> Option<(usize, Range<usize>, u64)> {
        let start = self.starts[k];
        let (from, to) = (start.max(frames.start), self.starts[k + 1].min(frames.end));
        let in_file = skip.saturating_sub(first_record(start, per_frame));
        (from < to && !skipped(to - 1, per_frame, skip))
            .then(|| (start, from - start..to - start, in_file))
    }
}

/// How a glob of input files matches: `*`, `?` and `[...]` match no `/`
/// and no `.` that begins a name.
const GLOB: MatchOptions = MatchOptions {
    case_sensitive: true,
    require_literal_separator: true,
    require_literal_leading_dot: true,
};

/// Why a glob gives no input files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GlobError {
    /// the pattern is not one: why, in the glob crate's words
    Pattern(&'static str),
    /// a directory to read that does not read, and its errno
    Dir(PathBuf, i32),
}

/// Whether INPUT `input` is a glob of input files (`glob_inputs`): an
/// absolute path with a `*`, `?` or `[` that names no file.  Else it is one
/// file, as INPUT was before globs: one with none of them is not looked up.
pub fn is_glob(input: &str) -> bool {
    let path = Path::new(input);
    path.is_absolute() && input.contains(['*', '?', '[']) && !path.exists()
}

/// The files `pattern` matches as a glob, no directory among them, in the
/// order of their paths with a run of digits compared as the number it is
/// (`part-2` before `part-10`); none matched, none.
pub fn glob_inputs(pattern: &str) -> Result<Vec<PathBuf>, GlobError> {
    let compiled = Pattern::new(pattern).map_err(|e| GlobError::Pattern(e.msg))?;
    // glob::glob (MatchOptions::new()) reads the names that begin with
    // `.` too, which glob_with drops for require_literal_leading_dot even
    // where the pattern writes the `.`: `compiled` tells them apart
    let matched = glob::glob(pattern).map_err(|e| GlobError::Pattern(e.msg))?;
    let mut paths = Vec::new();
    for path in matched {
        let path = match path {
            Ok(path) => path,
            // one whose name begins with `.`, read for glob::glob
            Err(e) if !enters(pattern, e.path()) => continue,
            Err(e) => {
                let errno = e.error().raw_os_error().unwrap_or(libc::EIO);
                return Err(GlobError::Dir(e.path().to_path_buf(), errno));
            }
        };
        if compiled.matches_path_with(&path, GLOB) && !path.is_dir() {
            paths.push(path);
        }
    }
    paths.sort_by(|a, b| cmp_names(a.as_os_str().as_bytes(), b.as_os_str().as_bytes()));
    Ok(paths)
}

/// Whether the glob `pattern` reads the directory `dir`: its components as
/// far as `dir`'s match `dir`.
fn enters(pattern: &str, dir: &Path) -> bool {
    let prefix: PathBuf = Path::new(pattern)
        .components()
        .take(dir.components().count())
        .collect();
    let prefix = prefix.to_str().and_then(|p| Pattern::new(p).ok());
    prefix.is_none_or(|p| p.matches_path_with(dir, GLOB))
}

/// Whether `pattern`, a valid one, matches `path` as it does in
/// `glob_inputs`.
pub fn glob_matches(pattern: &str, path: &str) -> bool {
    Pattern::new(pattern).is_ok_and(|p| p.matches_with(path, GLOB))
}

/// `a` to `b` a byte at a time, but a run of digits in both at once, as the
/// number it is; of the same numbers, a byte at a time whole.
fn cmp_names(a: &[u8], b: &[u8]) -> Ordering {
    /// A run of digits as a number: its length past its leading zeros, then
    /// those digits.
    fn number(run: &[u8]) -> (usize, &[u8]) {
        let zeros = run.iter().take_while(|&&c| c == b'0').count();
        (run.len() - zeros, &run[zeros..])
    }
    let digits = |s: &[u8]| s.iter().take_while(|c| c.is_ascii_digit()).count();
    let (mut x, mut y) = (a, b);
    while let (Some(c), Some(d)) = (x.first(), y.first()) {
        let (m, n) = (digits(x), digits(y));
        let (order, m, n) = if m > 0 && n > 0 {
            (number(&x[..m]).cmp(&number(&y[..n])), m, n)
        } else {
            (c.cmp(d), 1, 1)
        };
        if order.is_ne() {
            return order;
        }
        (x, y) = (&x[m..], &y[n..]);
    }
    x.len().cmp(&y.len()).then_with(|| a.cmp(b))
}

/// Whether the files are dbgen's .tbl (INPUT ends with .tbl.seek.zst): all
/// of them or none, else the first file named otherwise than the first.
pub fn tbl_suffix(paths: &[PathBuf]) -> Result<bool, usize> {
    let tbl = |p: &PathBuf| p.as_os_str().as_bytes().ends_with(b".tbl.seek.zst");
    let first = paths.first().is_some_and(tbl);
    let other = paths.iter().position(|p| tbl(p) != first);
    other.map_or(Ok(first), Err)
}

/// The counts of one input file, as the leader opened it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileCounts {
    pub frames: usize,
    /// frame 0's records
    pub first: u64,
    /// the last frame's records
    pub last: u64,
    /// the bytes after the last whole fixed-length record
    pub tail_bytes: u64,
    /// a frame of no bytes
    pub empty_frame: Option<usize>,
    /// fixed-length, the first middle frame off frame 0's records, its size
    /// telling, and its records
    pub middle: Option<(usize, u64)>,
    /// the decompressed bytes: no fewer than the records, whatever the
    /// middle frames hold
    pub bytes: u64,
}

/// The first input file off the record counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mismatch {
    Count {
        file: usize,
        frame: usize,
        actual: u64,
    },
    Tail {
        file: usize,
        bytes: u64,
    },
    Empty {
        file: usize,
        frame: usize,
    },
}

/// P, the records of every frame but the last of the whole input: frame 0's
/// of the first file.  Every file's frame 0 holds P (but a last file of one
/// frame), its middle frames P where their size tells (fixed-length), every
/// file's last frame P (the last file's P or fewer), no file
/// but the last ends with a tail and no frame is empty; else the first file
/// off that, in their order.
pub fn check_uniform(files: &[FileCounts]) -> Result<u64, Mismatch> {
    let p = files[0].first;
    for (file, c) in files.iter().enumerate() {
        let at_end = file + 1 == files.len();
        let count = |frame, actual| {
            Err(Mismatch::Count {
                file,
                frame,
                actual,
            })
        };
        if c.first != p && !(at_end && c.frames == 1) {
            return count(0, c.first);
        }
        if let Some((frame, actual)) = c.middle {
            return count(frame, actual);
        }
        if c.last > p || (!at_end && c.last < p) {
            return count(c.frames - 1, c.last);
        }
        if !at_end && c.tail_bytes != 0 {
            return Err(Mismatch::Tail {
                file,
                bytes: c.tail_bytes,
            });
        }
        if let Some(frame) = c.empty_frame {
            return Err(Mismatch::Empty { file, frame });
        }
    }
    Ok(p)
}

impl Mismatch {
    /// The ERROR and HINT of the mismatch of `files` at `paths`, whose
    /// records are `stride` bytes each if fixed.
    pub fn describe(
        &self,
        paths: &[PathBuf],
        files: &[FileCounts],
        stride: Option<u32>,
    ) -> (String, Option<String>) {
        let per_frame = files[0].first;
        let name = |k: usize| paths[k].display();
        let finder = stride.map_or(String::new(), |s| {
            format!(" --finder fixed --finder-arg {s}")
        });
        let rewrite =
            |k: usize| rewrite_hint(&paths[k], per_frame, files[k].bytes, &finder, &finder);
        match *self {
            Mismatch::Count {
                file,
                frame,
                actual,
            } => {
                let error = if paths.len() == 1 {
                    // a single input's, as a CSV one's middle frame read off P
                    format!(
                        "input file \"{}\" frame {frame} holds {actual} records, not \
                         {per_frame}: every frame but the last holds the records of frame 0",
                        name(0)
                    )
                } else {
                    format!(
                        "{} frame {frame} holds {actual} records, not {per_frame}: every frame \
                         but the last of the whole input holds the records of frame 0 of \"{}\"",
                        input_file(&paths[file], file, paths.len()),
                        name(0)
                    )
                };
                let next = file + 1;
                // joined to the next file, a short end is whole frames again
                let hint = if frame + 1 == files[file].frames && actual < per_frame {
                    format!(
                        "End every file but the last at a whole frame, e.g. join the next \
                         file onto this one: seekzstdsep cat{finder} --from 0 --cnt {} {} | \
                         seekzstdsep append{finder} --copy --records-per-frame {per_frame} \
                         {}, and drop {} from the files INPUT matches.",
                        files[next].bytes,
                        quoted(&paths[next]),
                        quoted(&paths[file]),
                        name(next)
                    )
                } else {
                    rewrite(file)
                };
                (error, Some(hint))
            }
            Mismatch::Tail { file, bytes } => (
                format!(
                    "input file \"{}\" ends with {bytes} bytes that are no whole record",
                    name(file)
                ),
                // its whole records' bytes, read a byte a record
                Some(rewrite_hint(
                    &paths[file],
                    per_frame,
                    files[file].bytes - bytes,
                    " --finder fixed --finder-arg 1",
                    &finder,
                )),
            ),
            Mismatch::Empty { file, frame } => (
                format!("input file \"{}\" frame {frame} is empty", name(file)),
                Some(rewrite(file)),
            ),
        }
    }
}

/// Input file `k` (from 0) of `n` at `path`, as an ERROR names it.
pub fn input_file(path: &Path, k: usize, n: usize) -> String {
    format!("input file \"{}\" (file {} of {n})", path.display(), k + 1)
}

/// The HINT to write the file at `path` again with `per_frame` records a
/// frame: `cnt`, the records `cat` reads by `cat_finder`, is all of them if
/// they are no more.
pub(crate) fn rewrite_hint(
    path: &Path,
    per_frame: u64,
    cnt: u64,
    cat_finder: &str,
    finder: &str,
) -> String {
    format!(
        "Write the file again with {per_frame} records a frame: seekzstdsep cat{cat_finder} \
         --from 0 --cnt {cnt} {} | seekzstdsep convert{finder} -c {per_frame} -k > <new>",
        quoted(path)
    )
}

/// `path` as one word of a shell command: single-quoted, each quote in it
/// ended, escaped and begun again.
fn quoted(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', r"'\''"))
}

/// What the leader learns opening the input, before the load starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputSummary {
    pub frames: usize,
    /// P: the records of every frame but the last
    pub per_frame: u64,
    pub total_records: u64,
    /// the decompressed bytes
    pub total_bytes: u64,
    pub max_frame_bytes: u32,
    /// the bytes after the last whole fixed-length record
    pub tail_bytes: u64,
}

/// Why the input files cannot be read as one: file `file` (from 0) did not
/// open, or their counts, given with the first mismatch, do not line up
/// (`check_uniform`).
#[derive(Debug)]
pub enum InputError {
    Open { file: usize, error: FrameError },
    Mismatch(Mismatch, Vec<FileCounts>),
}

/// A file's part of a walk (`InputReader::next_span`): the file, its first
/// frame of all of them, and the frames and the skip counted in the file.
type FileSpan = (usize, usize, Range<usize>, u64);

/// The frames of the input files, numbered across them, read with one file
/// open at a time.  A clone shares the open file's reader, as a
/// `FrameReader` clone does.
#[derive(Clone)]
pub struct InputReader {
    inputs: Arc<Inputs>,
    stride: Option<u32>,
    /// the file open now and its reader
    open: Option<(usize, FrameReader)>,
    /// the frames the closed readers read
    stats: FrameStats,
}

impl InputReader {
    /// The leader's reader of the files at `paths` (one or more) and what
    /// they hold.  One file is opened and counted as a single input always
    /// was, a fixed-length one's middle frames checked; each of several is
    /// opened, counted and closed, and their counts must line up
    /// (`check_uniform`).
    pub fn open(
        paths: &[PathBuf],
        stride: Option<u32>,
    ) -> Result<(InputReader, InputSummary), InputError> {
        let opening = |file| move |error| InputError::Open { file, error };
        let mut files = Vec::with_capacity(paths.len());
        let (mut stats, mut total_records, mut max_frame_bytes) = (FrameStats::default(), 0, 0);
        for (k, path) in paths.iter().enumerate() {
            let mut reader = FrameReader::open_with(path, stride).map_err(opening(k))?;
            let s = summarize(&mut reader, stride).map_err(opening(k))?;
            let table = reader.table();
            // fixed-length, a frame's size tells its records, decompressing
            // nothing: one off frame 0's is refused, as one file too
            let middle = stride.and_then(|n| {
                (1..s.frames.saturating_sub(1))
                    .map(|i| (i, u64::from(table.frame(i).size) / u64::from(n)))
                    .find(|&(_, records)| records != s.per_frame)
            });
            if paths.len() == 1 && middle.is_none() {
                return Ok((InputReader::from_reader(reader), s));
            }
            let last = match stride {
                // the size tells, decompressing nothing
                Some(n) => u64::from(table.frame(s.frames - 1).size) / u64::from(n),
                None => s.total_records - s.per_frame * (s.frames as u64 - 1),
            };
            files.push(FileCounts {
                frames: s.frames,
                first: s.per_frame,
                last,
                tail_bytes: s.tail_bytes,
                empty_frame: (0..s.frames).find(|&i| table.frame(i).size == 0),
                middle,
                bytes: s.total_bytes,
            });
            stats = add(stats, reader.stats());
            total_records += s.total_records;
            max_frame_bytes = max_frame_bytes.max(s.max_frame_bytes);
        }
        let per_frame = match check_uniform(&files) {
            Ok(p) => p,
            Err(mismatch) => return Err(InputError::Mismatch(mismatch, files)),
        };
        let inputs = Inputs::new(paths.to_vec(), &files);
        let summary = InputSummary {
            frames: inputs.frames(),
            per_frame,
            total_records,
            total_bytes: inputs.total_bytes(),
            max_frame_bytes,
            tail_bytes: files[files.len() - 1].tail_bytes,
        };
        let mut reader = InputReader::attach(inputs, stride);
        reader.stats = stats;
        Ok((reader, summary))
    }

    /// The reader of a single input, `reader` opened.
    pub fn from_reader(reader: FrameReader) -> InputReader {
        let inputs = Inputs {
            paths: vec![reader.path.clone()],
            starts: vec![0, reader.table.len()],
            total_bytes: reader.table.total_bytes(),
        };
        let mut input = InputReader::attach(inputs, reader.stride);
        input.open = Some((0, reader));
        input
    }

    /// A worker's reader of the files of `inputs`, opening none before its
    /// first read.
    pub fn attach(inputs: Inputs, stride: Option<u32>) -> InputReader {
        InputReader {
            inputs: Arc::new(inputs),
            stride,
            open: None,
            stats: FrameStats::default(),
        }
    }

    pub fn frames(&self) -> usize {
        self.inputs.frames()
    }

    pub fn total_bytes(&self) -> u64 {
        self.inputs.total_bytes()
    }

    pub fn inputs(&self) -> &Inputs {
        &self.inputs
    }

    /// The frames read, by the readers closed too.
    pub fn stats(&self) -> FrameStats {
        match &self.open {
            Some((_, reader)) => add(self.stats, reader.stats()),
            None => self.stats,
        }
    }

    /// `FrameReader::first` of `frames` of all the files, opening the file
    /// of the frame.  A file that does not open names its first frame.
    pub fn first(
        &mut self,
        frames: Range<usize>,
        per_frame: u64,
        skip: u64,
    ) -> Result<Option<FirstFrame>, (usize, FrameError)> {
        let Some((file, start, frames, skip)) = self.next_span(0, &frames, per_frame, skip)? else {
            return Ok(None);
        };
        let reader = self.reader_for(file).map_err(|e| (start, e))?;
        let mut first = reader
            .first(frames, per_frame, skip)
            .map_err(|(i, e)| (start + i, e))?;
        first.iter_mut().for_each(|first| first.frame += start);
        Ok(first)
    }

    /// `FrameReader::walk_records_first` of `frames` of all the files, one
    /// file after another; a file all skipped, or after `stop`, is not
    /// opened, and one that does not open names its first frame.  A single
    /// file counted is walked by its reader as it always was.
    #[allow(clippy::too_many_arguments)]
    pub fn walk_records_first(
        &mut self,
        frames: Range<usize>,
        per_frame: u64,
        skip: u64,
        stop: impl Fn() -> bool,
        buf: &mut Vec<u8>,
        mut first: Option<FirstFrame>,
        mut f: impl FnMut(usize, u64, &mut Vec<u8>, &[usize]),
    ) -> Result<(), (usize, FrameError)> {
        if self.inputs.files() == 1 && self.inputs.starts.len() == 2 {
            let reader = self.reader_for(0).map_err(|e| (0, e))?;
            return reader.walk_records_first(frames, per_frame, skip, stop, buf, first, f);
        }
        let mut next = 0;
        while !stop() {
            let Some((file, start, in_file, skip)) =
                self.next_span(next, &frames, per_frame, skip)?
            else {
                break;
            };
            let mut first = first.take();
            first.iter_mut().for_each(|first| first.frame -= start);
            let reader = self.reader_for(file).map_err(|e| (start, e))?;
            reader
                .walk_records_first(in_file, per_frame, skip, &stop, buf, first, |i, _, b, e| {
                    f(start + i, first_record(start + i, per_frame), b, e)
                })
                .map_err(|(i, e)| (start + i, e))?;
            next = file + 1;
        }
        Ok(())
    }

    /// The frames of all the files, counting those not counted yet, each
    /// opened.
    pub fn count_frames(&mut self) -> Result<usize, (usize, FrameError)> {
        for file in self.inputs.starts.len() - 1..self.inputs.files() {
            self.count(file)?;
        }
        Ok(self.inputs.frames())
    }

    /// The first file from `file` on holding a frame of `frames` past the
    /// first `skip` records (Inputs::span), and that file: a file whose
    /// frames are not counted yet is opened to count them, and names its
    /// first frame when it does not open.
    fn next_span(
        &mut self,
        mut file: usize,
        frames: &Range<usize>,
        per_frame: u64,
        skip: u64,
    ) -> Result<Option<FileSpan>, (usize, FrameError)> {
        // the last frame skipped, all are: no file to open
        if frames.is_empty() || skipped(frames.end - 1, per_frame, skip) {
            return Ok(None);
        }
        while file < self.inputs.files() && self.inputs.starts[file] < frames.end {
            if self.inputs.starts.len() == file + 1 {
                self.count(file)?;
            }
            if let Some((start, in_file, skip)) = self.inputs.span(file, frames, per_frame, skip) {
                return Ok(Some((file, start, in_file, skip)));
            }
            file += 1;
        }
        Ok(None)
    }

    /// Count the frames of file `file`, the first not counted, opening it.
    fn count(&mut self, file: usize) -> Result<(), (usize, FrameError)> {
        let start = self.inputs.starts[file];
        let frames = self.reader_for(file).map_err(|e| (start, e))?.table().len();
        Arc::make_mut(&mut self.inputs).starts.push(start + frames);
        Ok(())
    }

    /// `FrameReader::read_into` of frame `i` of all the files.
    pub fn read_into(&mut self, i: usize, out: &mut Vec<u8>) -> Result<(), FrameError> {
        let (file, frame) = self.inputs.locate(i);
        self.reader_for(file)?.read_into(frame, out)
    }

    /// `FrameReader::read_records_into` of frame `i` of all the files.
    pub fn read_records_into(
        &mut self,
        i: usize,
        bytes: &mut Vec<u8>,
        ends: &mut Vec<usize>,
    ) -> Result<(), FrameError> {
        let (file, frame) = self.inputs.locate(i);
        self.reader_for(file)?.read_records_into(frame, bytes, ends)
    }

    /// The reader of file `file`: the one open, or the file opened in its
    /// place, what the closed one read added to `stats`.
    fn reader_for(&mut self, file: usize) -> Result<&mut FrameReader, FrameError> {
        if let Some((_, closed)) = self.open.take_if(|(open, _)| *open != file) {
            self.stats = add(self.stats, closed.stats());
        }
        match &mut self.open {
            Some((_, reader)) => Ok(reader),
            none => {
                let mut reader = FrameReader::open_with(self.inputs.path(file), self.stride)?;
                let n = self.inputs.files();
                reader.of_list = (n > 1).then_some((file, n));
                Ok(&mut none.insert((file, reader)).1)
            }
        }
    }
}

/// What a single input's open always asked its reader, in that order.
fn summarize(reader: &mut FrameReader, stride: Option<u32>) -> Result<InputSummary, FrameError> {
    let per_frame = reader.records_per_frame(b"\n", stride)?;
    let total_records = reader.total_records()?;
    let table = reader.table();
    Ok(InputSummary {
        frames: table.len(),
        per_frame,
        total_records,
        total_bytes: table.total_bytes(),
        max_frame_bytes: table.max_frame_bytes(),
        tail_bytes: reader.tail_bytes(),
    })
}

fn add(a: FrameStats, b: FrameStats) -> FrameStats {
    FrameStats {
        frames: a.frames + b.frames,
        read_ns: a.read_ns + b.read_ns,
        decompress_ns: a.decompress_ns + b.decompress_ns,
    }
}
