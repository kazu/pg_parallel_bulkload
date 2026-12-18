//! The range sample's positions inside a frame (`csv::record_start_after`):
//! a random offset lands anywhere, the sample starts at the next record.

use ppbl_ring::csv::record_start_after;

#[test]
fn a_sample_starts_at_the_record_after_its_offset() {
    let data = b"1,a\n2,b\n3,c\n";
    assert_eq!(record_start_after(data, 0), Some(0));
    assert_eq!(record_start_after(data, 1), Some(4));
    assert_eq!(record_start_after(data, 3), Some(4));
    assert_eq!(record_start_after(data, 4), Some(8));
    // the last record's bytes: nothing starts after them
    assert_eq!(record_start_after(data, 9), None);
    assert_eq!(record_start_after(data, 11), None);
}

#[test]
fn an_offset_inside_quotes_skips_to_the_record_end() {
    let data = b"1,\"a,b\"\n2,c\n";
    // inside a quoted field too: the line end ends the record (the seek.zst premise)
    assert_eq!(record_start_after(data, 3), Some(8));
    assert_eq!(record_start_after(data, 5), Some(8));
}

#[test]
fn a_sample_decompresses_a_frame_once_for_its_positions() {
    use ppbl_ring::frames::sample_plan;
    // more positions than frames: every frame, the positions spread
    assert_eq!(sample_plan(256, 16), (16, 16));
    assert_eq!(sample_plan(17, 16), (16, 2));
    assert_eq!(sample_plan(16, 16), (16, 1));
    // fewer positions than frames: one position per frame read
    assert_eq!(sample_plan(256, 4096), (256, 1));
    assert_eq!(sample_plan(0, 16), (0, 0));
    assert_eq!(sample_plan(16, 0), (0, 0));
}
