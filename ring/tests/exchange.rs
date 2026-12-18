//! The request/response area's entries (`exchange`): the bytes a worker
//! writes and the leader reads back, with no shared memory involved.

use ppbl_ring::exchange::{
    body_in_area, entry_size, maxalign, next_entry, put_entry, Entry, ENTRY_HEADER, NO_SEGMENT,
    RAW_INLINE,
};

fn run(rec_off: u32, count: u32) -> Entry {
    Entry {
        len: 0,
        rec_off,
        field: -1,
        count,
        raw_off: 0,
        raw_len: 0,
        segment: NO_SEGMENT,
    }
}

fn rejected(rec_off: u32, message: &[u8], raw: Option<&[u8]>) -> Entry {
    Entry {
        len: (message.len() + raw.map_or(0, <[u8]>::len)) as u32,
        rec_off,
        field: 2,
        count: 1,
        raw_off: if raw.is_some() { RAW_INLINE } else { 4096 },
        raw_len: raw.map_or(17, |r| r.len() as u32),
        segment: NO_SEGMENT,
    }
}

#[test]
fn maxalign_rounds_up_to_eight() {
    assert_eq!(maxalign(0), 0);
    assert_eq!(maxalign(1), 8);
    assert_eq!(maxalign(8), 8);
    assert_eq!(maxalign(9), 16);
    assert_eq!(ENTRY_HEADER % 8, 0);
}

#[test]
fn an_entry_header_round_trips_through_its_bytes() {
    let e = rejected(7, b"bad id", None);
    assert_eq!(Entry::from_bytes(&e.to_bytes()), e);
    assert_eq!(entry_size(0), ENTRY_HEADER);
    assert_eq!(entry_size(6), ENTRY_HEADER + 8);
    assert_eq!(e.size_in_area(), ENTRY_HEADER + 8);
    // a body in a segment leaves only its header in the area
    let seg = Entry { segment: 3, ..e };
    assert_eq!(seg.size_in_area(), ENTRY_HEADER);
    assert!(rejected(0, &[0u8; 100], None).needs_segment(ENTRY_HEADER + 64));
    assert!(!rejected(0, &[0u8; 64], None).needs_segment(ENTRY_HEADER + 64));
}

#[test]
fn entries_are_read_back_in_order_with_their_bodies() {
    let mut area = Vec::new();
    put_entry(&mut area, &run(0, 5), &[], None);
    put_entry(&mut area, &rejected(5, b"bad id", None), b"bad id", None);
    put_entry(
        &mut area,
        &rejected(6, b"short", Some(b"6,x\n")),
        b"short",
        Some(b"6,x\n"),
    );
    put_entry(&mut area, &run(7, 3), &[], None);
    assert_eq!(area.len() % 8, 0);

    let mut cursor = 0;
    let first = next_entry(&area, &mut cursor);
    assert_eq!(first, run(0, 5));
    let at = cursor;
    let second = next_entry(&area, &mut cursor);
    assert_eq!(second.rec_off, 5);
    assert_eq!(body_in_area(&area, at, &second), b"bad id");
    let at = cursor;
    let third = next_entry(&area, &mut cursor);
    assert_eq!(third.raw_off, RAW_INLINE);
    // the message, then the row's own bytes
    assert_eq!(body_in_area(&area, at, &third), b"short6,x\n");
    assert_eq!(next_entry(&area, &mut cursor), run(7, 3));
    assert_eq!(cursor, area.len());
}

#[test]
fn a_body_in_a_segment_takes_only_its_header() {
    let mut area = Vec::new();
    let e = Entry {
        segment: 9,
        ..rejected(1, &[0u8; 100_000], None)
    };
    put_entry(&mut area, &e, &[], None);
    assert_eq!(area.len(), ENTRY_HEADER);
    let mut cursor = 0;
    assert_eq!(next_entry(&area, &mut cursor), e);
    assert_eq!(cursor, ENTRY_HEADER);
}

#[test]
fn a_request_closes_when_the_area_is_full_or_a_second_segment_comes() {
    use ppbl_ring::exchange::area_bytes;
    let area = ENTRY_HEADER * 4;
    // room for this entry: it joins the request; none: the request goes first
    assert!(!run(0, 1).starts_new_request(ENTRY_HEADER * 3, area, 0));
    assert!(run(0, 1).starts_new_request(ENTRY_HEADER * 3 + 1, area, 0));
    // a body longer than the whole area takes only its header's room, once per request
    let long = rejected(0, &[0u8; 1000], None);
    assert!(long.needs_segment(area));
    assert!(!long.starts_new_request(0, area, 0));
    assert!(long.starts_new_request(0, area, 1));
    // the area of an input: a header per record of a frame and twice its bytes
    assert_eq!(
        area_bytes(302, 8525) as usize,
        302 * ENTRY_HEADER + 2 * 8525
    );
    assert_eq!(area_bytes(0, 0), 0);
}
