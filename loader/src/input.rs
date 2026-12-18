//! Processing-worker-local frame buffers, reused across assigned frames.
pub use ppbl_ring::frames::FirstFrame as First;
use ppbl_ring::frames::{inputs::InputReader, FrameError, FrameStats};
use std::ops::Range;

#[derive(Clone, Copy)]
pub struct Ends<'a>(&'a [usize]);
impl<'a> Ends<'a> {
    pub fn len(self) -> usize {
        self.0.len()
    }

    pub fn iter(self) -> impl Iterator<Item = usize> + 'a {
        self.0.iter().copied()
    }
}
pub struct Batch<'a> {
    pub frame: usize,
    pub first_record: u64,
    pub byte_offset: usize,
    pub bytes: &'a mut [u8],
    pub len: usize,
    pub ends: Ends<'a>,
}
pub struct Reader<'a>(pub &'a mut InputReader);
impl Reader<'_> {
    pub fn first(
        &mut self,
        frames: Range<usize>,
        per_frame: u64,
        skip: u64,
    ) -> Result<Option<First>, (usize, FrameError)> {
        self.0.first(frames, per_frame, skip)
    }
    pub fn stats(&self) -> FrameStats {
        self.0.stats()
    }
    pub fn walk(
        &mut self,
        frames: Range<usize>,
        per_frame: u64,
        skip: u64,
        stop: impl Fn() -> bool,
        first: Option<First>,
        mut f: impl FnMut(Batch<'_>),
    ) -> Result<(), (usize, FrameError)> {
        let mut bytes = Vec::new();
        self.0.walk_records_first(
            frames,
            per_frame,
            skip,
            stop,
            &mut bytes,
            first,
            |frame, record, bytes, ends| {
                let len = bytes.len();
                bytes.push(0);
                f(Batch {
                    frame,
                    first_record: record,
                    byte_offset: 0,
                    bytes,
                    len,
                    ends: Ends(ends),
                });
            },
        )
    }
}
