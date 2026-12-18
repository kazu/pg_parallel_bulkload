use crate::input_path::{self as bench, Header, Report};
use ppbl_ring::{csv::{Cursor, Field, SplitError}, frames::FrameReader};

pub struct Source { reader: FrameReader, per_frame: u64, total: u64 }
impl Source {
    pub fn open(path: &str) -> Self {
        let mut reader = FrameReader::open(path).expect("seekzstdsep input open");
        let per_frame = reader.records_per_frame(b"\n", None).expect("frame0 count");
        let total = reader.total_records().expect("library total count");
        Self { reader, per_frame, total }
    }
    pub fn frames(&self) -> usize { self.reader.table().len() }
    pub fn per_frame(&self) -> u64 { self.per_frame }
    pub fn prepare(&mut self, _h: &mut Header) -> u64 { self.total }
    pub fn consume(&mut self, h: &Header) -> Report { consume(&mut self.reader, h, 0) }
}
fn consume(reader: &mut FrameReader, h: &Header, worker: usize) -> Report {
    let _scope = ppbl_ring::input_path_metrics::Scope::new("frame_input");
    let frames = reader.table().share(worker, h.workers);
    let mut result = Report::default();
    let mut fields = Vec::with_capacity(4);
    let fmt = bench::format();
    let mut reader = crate::input::Reader(reader);
    reader.walk(frames, h.per_frame, 0, || false, None, |batch| {
        bench::scan(&fmt, batch.first_record, batch.bytes, batch.len, batch.ends.iter(),
            h.verify, &mut result, &mut fields);
        result.frames += 1;
    }).expect("seekzstdsep assigned frames");
    result
}
pub fn worker(h: &Header, worker: usize) -> Report {
    let _scope = ppbl_ring::input_path_metrics::Scope::new("frame_input");
    let path = std::ffi::CStr::from_bytes_until_nul(&h.path).unwrap().to_str().unwrap();
    let mut reader = FrameReader::open(path).expect("seekzstdsep worker input");
    consume(&mut reader, h, worker)
}
pub fn next(cursor: &mut Cursor<'_>, end: Option<usize>, fields: &mut Vec<Field>)
    -> Result<Option<usize>, SplitError> {
    cursor.split_record_to(end.expect("record boundary"), |_, field| fields.push(field))
}
