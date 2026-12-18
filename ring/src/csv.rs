//! CSV record rules, the same as pg_bulkload's `ReadCSVFieldsInternal`:
//! a record ends at LF, CR or CR LF outside quotes; inside quotes the escape
//! character followed by the quote or the escape character stands for that
//! character; a quote character toggles quoting anywhere in a field; a field
//! is SQL NULL when its raw text (quotes included) equals the NULL string.

use memchr::{memchr, memchr2, memchr3};

/// Delimiter, quote, escape and NULL string of one input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Format {
    pub delim: u8,
    pub quote: u8,
    pub escape: u8,
    pub null: Vec<u8>,
    /// dbgen's .tbl: the delimiter right before a record's end closes the
    /// record (no empty last field), so "1|a|\n" is two fields
    pub tbl: bool,
}

/// What one byte inside a quoted field means: pg_bulkload's
/// ReadCSVFieldsInternal rule, shared by the boundary scan and the split.
pub enum Quoted {
    /// An escape followed by a quote or an escape: two bytes consumed, the
    /// second one is field text.
    Escaped(u8),
    /// The closing quote.
    Close,
    /// Field text.
    Literal,
}

#[inline]
pub fn quoted_byte(fmt: &Format, c: u8, next: Option<u8>) -> Quoted {
    if c == fmt.escape {
        if let Some(n) = next {
            if n == fmt.quote || n == fmt.escape {
                return Quoted::Escaped(n);
            }
        }
    }
    if c == fmt.quote {
        Quoted::Close
    } else {
        Quoted::Literal
    }
}

/// Length of the record terminator at `data[i]` outside quotes: LF, CR LF
/// or a lone CR.  `None` when the byte ends no record, including a CR at the
/// end of the buffer before EOF, whose LF may still follow.
#[inline]
pub fn terminator_len(data: &[u8], i: usize, at_eof: bool) -> Option<usize> {
    match data[i] {
        b'\n' => Some(1),
        b'\r' if i + 1 < data.len() => Some(if data[i + 1] == b'\n' { 2 } else { 1 }),
        b'\r' if at_eof => Some(1),
        _ => None,
    }
}

/// Where the records of `data` start for a sample taken at `offset`: the
/// start itself when it is 0 (a frame starts at a record), else past the
/// next line end, which always ends a record in a seek.zst input (no line
/// end inside quotes); `None` when no record starts after it.
pub fn record_start_after(data: &[u8], offset: usize) -> Option<usize> {
    if offset == 0 {
        return Some(0);
    }
    memchr(b'\n', &data[offset..])
        .map(|i| offset + i + 1)
        .filter(|&start| start < data.len())
}
#[derive(Debug, PartialEq, Eq)]
pub enum SplitError {
    UnterminatedQuote,
}

/// A field of a record: `None` is SQL NULL, `Some(offset)` points at the
/// NUL-terminated field text inside the buffer.
pub type Field = Option<usize>;

/// Iterates the records of a buffer of complete records and splits each one
/// into NUL-terminated fields in place.  Unquoting shrinks a field, so the
/// output never grows past the input; the buffer must have one spare byte
/// after the records for the terminator of a last record without newline.
pub struct Cursor<'a> {
    data: &'a mut [u8],
    len: usize,
    /// Byte offset of the next unread record.
    pub pos: usize,
    fmt: &'a Format,
}

impl<'a> Cursor<'a> {
    /// A terminated record supplies its own NUL space. An unterminated final
    /// record needs a spare byte; a streaming batch must not borrow the next record.
    #[inline]
    pub fn new(buf: &'a mut [u8], len: usize, fmt: &'a Format) -> Self {
        assert!(
            buf.len() > len
                || (buf.len() == len && len > 0 && matches!(buf[len - 1], b'\n' | b'\r')),
            "cursor needs one spare byte after the records"
        );
        Cursor {
            data: buf,
            len,
            pos: 0,
            fmt,
        }
    }

    /// Split the next record in place, calling `on_field(index, field)` for
    /// each field in order.  Returns the number of fields, or `None` when the
    /// buffer is exhausted.  A line end always ends the record (the seek.zst
    /// input's premise: no line end inside quotes), so the record is found
    /// first, by its terminator, and the fields are split inside it; a quote
    /// still open at the record's end is the record's error.
    pub fn next_record(
        &mut self,
        on_field: impl FnMut(usize, Field),
    ) -> Result<Option<usize>, SplitError> {
        if self.pos >= self.len {
            return Ok(None);
        }
        let next = match memchr2(b'\n', b'\r', &self.data[self.pos..self.len]) {
            Some(i) => {
                let end = self.pos + i;
                end + terminator_len(&self.data[..self.len], end, true).unwrap_or(1)
            }
            None => self.len,
        };
        self.split_record_to(next, on_field)
    }

    /// Split fields up to the record end supplied by the input iterator.
    pub fn split_record_to(
        &mut self,
        mut next: usize,
        mut on_field: impl FnMut(usize, Field),
    ) -> Result<Option<usize>, SplitError> {
        if self.pos >= self.len {
            return Ok(None);
        }
        assert!(self.pos < next && next <= self.len);
        let fmt = self.fmt;
        let buf = &mut *self.data;
        let start = self.pos;
        let mut end = next;
        if end > start && buf[end - 1] == b'\n' {
            end -= 1;
        }
        if end > start && buf[end - 1] == b'\r' {
            end -= 1;
        }
        // .tbl: the delimiter right before the line end closes the record
        if fmt.tbl && end > start && buf[end - 1] == fmt.delim {
            end -= 1;
        }
        let (mut read, mut write) = (start, start);
        let (mut field_start, mut raw_start) = (start, start);
        let mut nfields = 0usize;
        loop {
            // outside quotes: literal bytes up to the next delimiter or quote
            let run = memchr3(fmt.delim, fmt.quote, b'\r', &buf[read..end]).unwrap_or(end - read);
            if run > 0 {
                if write != read {
                    buf.copy_within(read..read + run, write);
                }
                write += run;
                read += run;
            }
            if read < end && buf[read] == b'\r' {
                end = read;
                next = read + 1;
                if fmt.tbl && nfields > 0 && read == raw_start {
                    break;
                }
            }
            if read >= end {
                // `write <= read <= end < buf.len()`, so the field's NUL fits
                finish_field(
                    buf,
                    fmt,
                    &mut nfields,
                    &mut on_field,
                    field_start,
                    write,
                    read - raw_start,
                );
                break;
            }
            if buf[read] == fmt.delim {
                finish_field(
                    buf,
                    fmt,
                    &mut nfields,
                    &mut on_field,
                    field_start,
                    write,
                    read - raw_start,
                );
                read += 1;
                write = read;
                field_start = write;
                raw_start = read;
                continue;
            }
            // a quote: the quoted bytes up to its close, inside the record
            read += 1;
            loop {
                if read < end && buf[read] == b'\r' {
                    self.pos = read + 1;
                    return Err(SplitError::UnterminatedQuote);
                }
                if read >= end {
                    self.pos = next; // the record's error: the next record is read
                    return Err(SplitError::UnterminatedQuote);
                }
                match quoted_byte(fmt, buf[read], buf[..end].get(read + 1).copied()) {
                    Quoted::Escaped(b) => {
                        buf[write] = b;
                        write += 1;
                        read += 2;
                    }
                    Quoted::Close => {
                        read += 1;
                        break;
                    }
                    Quoted::Literal => {
                        // this byte and everything up to the next quote or
                        // escape are literal: move them as one block
                        let run = 1 + memchr3(fmt.quote, fmt.escape, b'\r', &buf[read + 1..end])
                            .unwrap_or(end - read - 1);
                        if write != read {
                            buf.copy_within(read..read + run, write);
                        }
                        write += run;
                        read += run;
                    }
                }
            }
        }
        self.pos = next;
        Ok(Some(nfields))
    }
}

fn finish_field(
    buf: &mut [u8],
    fmt: &Format,
    nfields: &mut usize,
    on_field: &mut impl FnMut(usize, Field),
    start: usize,
    end: usize,
    raw_len: usize,
) {
    let is_null = raw_len == fmt.null.len() && &buf[start..end] == fmt.null.as_slice();
    // The terminator byte position `end` is free: either it held the
    // delimiter/newline that we have already read, or unquoting left room.
    buf[end] = 0;
    on_field(*nfields, if is_null { None } else { Some(start) });
    *nfields += 1;
}
