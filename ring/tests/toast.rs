use ppbl_ring::toast::{
    externalize, place_row, spool, spool_with, Moved, Place, Spool, TOASTCOL_IGNORE,
    TOASTCOL_NEEDS_FREE, TOAST_NEEDS_CHANGE, TOAST_NEEDS_FREE,
};

#[derive(Debug, PartialEq)]
enum Call {
    Write(u32),
    Spool(u32),
    Toast(u32),
    Free(u32),
    FreeRow(u32),
    Store(u32),
    /// the values read, up to this attribute
    Values(usize),
    /// the row and the slot's values its entries are formed over
    FormEntries(u32, Vec<u32>),
}

/// Records the calls.  A toasted row is the row + 1000 (the row itself when
/// `unchanged`); toasting moves the attributes of `moving` (each with its
/// flags) out of the row's `values`, leaving 900 + the attribute (a TOAST
/// pointer) in their places.  The slot holds the stored row's values.
#[derive(Default)]
struct Mock {
    calls: Vec<Call>,
    values: Vec<u32>,
    moving: Vec<(usize, u8)>,
    moved: Moved<u32>,
    slot: Vec<u32>,
    unchanged: bool,
}

impl Place for Mock {
    type Row = u32;
    type Value = u32;
    fn write(&mut self, row: u32) {
        self.calls.push(Call::Write(row));
    }
    fn spool(&mut self, row: u32) {
        self.calls.push(Call::Spool(row));
    }
    fn toast(&mut self, row: u32) -> u32 {
        self.calls.push(Call::Toast(row));
        let mut ttc_flags = 0;
        for (attribute, mut colflags) in self.moving.clone() {
            externalize(
                attribute,
                &mut self.values[attribute],
                &mut colflags,
                &mut ttc_flags,
                |_| 900 + attribute as u32,
                &mut self.moved,
            );
        }
        if self.unchanged {
            row
        } else {
            row + 1000
        }
    }
    fn moved(&mut self) -> &mut Moved<u32> {
        &mut self.moved
    }
    fn spool_over(&mut self, row: u32) {
        let moved = self.moved.clone();
        spool_with(self, row, &moved);
    }
    fn free(&mut self, value: u32) {
        self.calls.push(Call::Free(value));
    }
    fn free_row(&mut self, row: u32) {
        self.calls.push(Call::FreeRow(row));
    }
}

impl Spool for Mock {
    type Row = u32;
    type Value = u32;
    fn store(&mut self, row: u32) {
        self.calls.push(Call::Store(row));
        self.slot = self.values.clone();
    }
    fn values(&mut self, upto: usize) -> &mut [u32] {
        self.calls.push(Call::Values(upto));
        &mut self.slot[..upto]
    }
    fn form_entries(&mut self, row: u32) {
        let values = self.slot.clone();
        self.calls.push(Call::FormEntries(row, values));
    }
}

fn mock(moving: &[(usize, u8)]) -> Mock {
    Mock {
        values: vec![10, 11, 12, 13],
        moving: moving.to_vec(),
        ..Mock::default()
    }
}

fn calls(size: usize) -> Vec<Call> {
    let mut mock = mock(&[]);
    place_row(&mut mock, 7, size, 2032);
    mock.calls
}

#[test]
fn a_row_within_the_threshold_is_written_and_spooled_as_it_is() {
    use Call::*;
    assert_eq!(calls(2032), vec![Write(7), Spool(7)]);
    assert_eq!(calls(0), vec![Write(7), Spool(7)]);
}

#[test]
fn a_wider_row_is_toasted_then_written_and_spooled_toasted_then_freed() {
    use Call::*;
    // nothing moved: the entries over the row as it is, no value read
    assert_eq!(
        calls(2033),
        vec![
            Toast(7),
            Write(1007),
            Store(1007),
            Values(0),
            FormEntries(1007, vec![10, 11, 12, 13]),
            FreeRow(1007)
        ]
    );
}

#[test]
fn a_wider_row_the_toaster_leaves_as_it_is_is_not_freed() {
    use Call::*;
    let mut mock = Mock {
        unchanged: true,
        ..mock(&[])
    };
    place_row(&mut mock, 7, 2033, 2032);
    assert_eq!(
        mock.calls,
        vec![
            Toast(7),
            Write(7),
            Store(7),
            Values(0),
            FormEntries(7, vec![10, 11, 12, 13])
        ]
    );
}

#[test]
fn moved_values_are_put_back_for_the_entries_then_the_toaster_s_own_freed() {
    use Call::*;
    // the toaster moves the biggest first: read up to the last attribute,
    // not the last moved
    let mut mock = mock(&[(3, 0), (1, TOASTCOL_NEEDS_FREE)]);
    place_row(&mut mock, 7, 2033, 2032);
    assert_eq!(mock.values, [10, 901, 12, 903], "the written row's");
    assert_eq!(
        mock.calls,
        vec![
            Toast(7),
            Write(1007),
            Store(1007),
            Values(4),
            FormEntries(1007, vec![10, 11, 12, 13]),
            Free(11),
            FreeRow(1007)
        ]
    );
    // nothing is left for the next row: none read, none put back or freed
    mock.calls.clear();
    mock.moving.clear();
    place_row(&mut mock, 8, 2033, 2032);
    assert_eq!(
        mock.calls,
        vec![
            Toast(8),
            Write(1008),
            Store(1008),
            Values(0),
            FormEntries(1008, vec![10, 901, 12, 903]),
            FreeRow(1008)
        ]
    );
}

#[test]
fn an_externalized_value_is_replaced_by_what_save_made_of_it_and_kept() {
    let (mut value, mut colflags, mut ttc_flags) = (5, 0, 0x04);
    let mut saved = Vec::new();
    let mut moved = Moved::default();
    externalize(
        1,
        &mut value,
        &mut colflags,
        &mut ttc_flags,
        |old| {
            saved.push(old);
            90
        },
        &mut moved,
    );
    assert_eq!(value, 90);
    assert_eq!(colflags, TOASTCOL_IGNORE | TOASTCOL_NEEDS_FREE);
    assert_eq!(ttc_flags, 0x04 | TOAST_NEEDS_CHANGE | TOAST_NEEDS_FREE);
    assert_eq!(saved, [5]);
    assert_eq!(moved, [(1, 5, false)], "not the toaster's own");
}

#[test]
fn a_row_is_kept_for_its_entries_then_they_are_formed() {
    use Call::*;
    let mut mock = mock(&[]);
    spool(&mut mock, 7);
    assert_eq!(
        mock.calls,
        vec![Store(7), FormEntries(7, vec![10, 11, 12, 13])]
    );
}

#[test]
fn entries_are_formed_over_the_moved_values_put_back_after_the_row_is_kept_and_read() {
    use Call::*;
    let mut mock = mock(&[]);
    spool_with(&mut mock, 7, &vec![(2, 99, false)]);
    assert_eq!(
        mock.calls,
        vec![Store(7), Values(3), FormEntries(7, vec![10, 11, 99, 13])]
    );
}
