//! Small allocations cut in turn from larger blocks, so that whatever gives
//! the blocks is asked once per block.

/// What is left of the current block.
#[derive(Default)]
pub struct Cutter<'a> {
    rest: &'a mut [u8],
}

impl<'a> Cutter<'a> {
    /// The bytes `write` puts at the front of the next `bound` bytes of the
    /// current block (it returns how many), or of a new one of at least
    /// `block` bytes from `source` when fewer are left.
    pub fn cut(
        &mut self,
        bound: usize,
        block: usize,
        source: impl FnOnce(usize) -> &'a mut [u8],
        write: impl FnOnce(&mut [u8]) -> usize,
    ) -> &'a mut [u8] {
        if self.rest.len() < bound {
            self.rest = source(bound.max(block));
        }
        let len = write(&mut self.rest[..bound]);
        let (head, tail) = std::mem::take(&mut self.rest).split_at_mut(len);
        self.rest = tail;
        head
    }

    /// Drop the current block, which its source has freed.
    pub fn clear(&mut self) {
        self.rest = &mut [];
    }
}
