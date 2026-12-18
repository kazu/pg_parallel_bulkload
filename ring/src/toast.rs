//! How a load worker places a row: pg_bulkload's DirectWriterInsert, then
//! the row's index entries.  A row within the TOAST threshold goes as it is;
//! a wider one is toasted first, out of line, so a row within it pays for
//! the comparison alone.  The entries of a row whose values the toaster
//! moved to the TOAST table are formed over those values as that table holds
//! them (raw or compressed), as pg_bulkload's spooler reads them back: the
//! TOAST pointers in the written row cannot be read before the TOAST index is
//! built, at the end of the load.  `Place` is the loader's writers, `Spool`
//! its index spools.

/// What placing a row does to the table and its indexes.
pub trait Place {
    type Row: Copy + PartialEq;
    type Value;
    /// Write `row` into the heap, which gives it its TID.
    fn write(&mut self, row: Self::Row);
    /// Spool the index entries of `row`, written.
    fn spool(&mut self, row: Self::Row);
    /// The row to write in the place of `row`, toasted (`row` itself when
    /// nothing changed); the values it moved to the TOAST table kept in
    /// `moved()`.
    fn toast(&mut self, row: Self::Row) -> Self::Row;
    /// The values the last `toast` moved.
    fn moved(&mut self) -> &mut Moved<Self::Value>;
    /// Spool the index entries of `row`, written, over its values with the
    /// moved ones put back.
    fn spool_over(&mut self, row: Self::Row);
    /// Free a moved value that was the toaster's own.
    fn free(&mut self, value: Self::Value);
    /// Free a row `toast` made, written and spooled.
    fn free_row(&mut self, row: Self::Row);
}

/// Write and spool `row` of `size` bytes, toasted first when it is wider
/// than `threshold`.
#[inline(always)]
pub fn place_row<P: Place>(p: &mut P, row: P::Row, size: usize, threshold: usize) {
    if size > threshold {
        place_toasted(p, row);
    } else {
        p.write(row);
        p.spool(row);
    }
}

#[inline(never)]
fn place_toasted<P: Place>(p: &mut P, row: P::Row) {
    let toasted = p.toast(row);
    p.write(toasted);
    p.spool_over(toasted);
    while let Some((_, value, owned)) = p.moved().pop() {
        if owned {
            p.free(value);
        }
    }
    if toasted != row {
        p.free_row(toasted);
    }
}

/// The values the toaster moved to the TOAST table from the row being
/// placed, each with its attribute and whether it was the toaster's own.
pub type Moved<V> = Vec<(usize, V, bool)>;

/// toast_helper.h's flags of a tuple being toasted (`ttc_flags`) and of
/// its attributes (`tai_colflags`), as far as `externalize` sets them.
pub const TOAST_NEEDS_FREE: u8 = 0x02;
pub const TOAST_NEEDS_CHANGE: u8 = 0x08;
pub const TOASTCOL_NEEDS_FREE: u8 = 0x02;
pub const TOASTCOL_IGNORE: u8 = 0x10;

/// `toast_tuple_externalize`'s bookkeeping of one attribute: its `value`
/// replaced by what `save` makes of it, the attribute left alone by the rest
/// of the toasting and its new value one to free, the tuple one that
/// changed; the old value kept in `moved` for the row's index entries.
pub fn externalize<V: Copy>(
    attribute: usize,
    value: &mut V,
    colflags: &mut u8,
    ttc_flags: &mut u8,
    save: impl FnOnce(V) -> V,
    moved: &mut Moved<V>,
) {
    let old = *value;
    *colflags |= TOASTCOL_IGNORE;
    *value = save(old);
    moved.push((attribute, old, *colflags & TOASTCOL_NEEDS_FREE != 0));
    *colflags |= TOASTCOL_NEEDS_FREE;
    *ttc_flags |= TOAST_NEEDS_CHANGE | TOAST_NEEDS_FREE;
}

/// The steps of spooling a row's index entries.
pub trait Spool {
    type Row: Copy;
    type Value: Copy;
    /// Keep `row` for its entries' expressions and predicates to read.
    fn store(&mut self, row: Self::Row);
    /// The kept row's values before attribute `upto`, read, for its entries
    /// to read in turn.
    fn values(&mut self, upto: usize) -> &mut [Self::Value];
    /// Form the kept row's entries into the buffers of the indexes it
    /// belongs in.
    fn form_entries(&mut self, row: Self::Row);
}

/// Spool the entries of `row`: kept, then formed.
#[inline(always)]
pub fn spool<S: Spool>(s: &mut S, row: S::Row) {
    s.store(row);
    s.form_entries(row);
}

/// Spool the entries of `row` over its values with the `moved` ones put back
/// in their attributes' places: kept (which forgets values read before),
/// read up to the last of them (none when nothing moved), put back, then
/// formed.
pub fn spool_with<S: Spool>(s: &mut S, row: S::Row, moved: &Moved<S::Value>) {
    s.store(row);
    let upto = moved.iter().map(|&(attribute, ..)| attribute + 1).max();
    let values = s.values(upto.unwrap_or(0));
    for &(attribute, value, _) in moved {
        values[attribute] = value;
    }
    s.form_entries(row);
}
