use crate::input_path::{self as bench, Header, Report};
use ppbl_ring::{csv::{Cursor, Field, SplitError}, frames::{self, FrameReader}};

pub struct Source { reader: FrameReader, per_frame: u64 }
impl Source {
    pub fn open(path: &str) -> Self {
        let mut reader = FrameReader::open(path).expect("old input open");
        let per_frame = reader.records_per_frame(b"\n", None).expect("frame0 count");
        Self { reader, per_frame }
    }
    pub fn frames(&self) -> usize { self.reader.table().len() }
    pub fn per_frame(&self) -> u64 { self.per_frame }
    pub fn prepare(&mut self, h: &mut Header) -> u64 {
        ppbl_ring::run::read_record_count(h.frames, h.per_frame, || {
            let mut tail = Vec::new();
            self.reader.read_into(h.frames - 1, &mut tail)?;
            Ok::<_, frames::FrameError>(frames::count_records(&tail, b"\n"))
        }).expect("tail count")
    }
    pub fn consume(&mut self, h: &Header) -> Report { consume(&mut self.reader, h, 0) }
}

fn consume(reader: &mut FrameReader, h: &Header, worker: usize) -> Report {
    let _scope = ppbl_ring::input_path_metrics::Scope::new("frame_input");
    let mut result = Report::default();
    let mut fields = Vec::with_capacity(4);
    let fmt = bench::format();
    let mut bytes = Vec::with_capacity(reader.table().max_frame_bytes() as usize + 1);
    reader.walk_first(reader.table().share(worker, h.workers), h.per_frame, 0, || false,
        &mut bytes, None, |_, first_record, bytes| {
            let len = bytes.len();
            bytes.push(0);
            bench::scan(&fmt, first_record, bytes, len, std::iter::empty(), h.verify, &mut result, &mut fields);
            result.frames += 1;
        }).expect("old assigned frames");
    result
}

pub fn worker(h: &Header, worker: usize) -> Report {
    let _scope = ppbl_ring::input_path_metrics::Scope::new("frame_input");
    let path = std::ffi::CStr::from_bytes_until_nul(&h.path).unwrap().to_str().unwrap();
    // Same as the old processing worker: one open, then reuse for its share.
    let mut reader = FrameReader::open(path).expect("old worker input");
    consume(&mut reader, h, worker)
}

pub fn next(cursor: &mut Cursor<'_>, _end: Option<usize>, fields: &mut Vec<Field>)
    -> Result<Option<usize>, SplitError> {
    cursor.next_record(|_, field| fields.push(field))
}
