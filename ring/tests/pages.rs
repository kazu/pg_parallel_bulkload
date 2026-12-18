use ppbl_ring::pages::write_runs;

#[derive(Debug, PartialEq)]
enum Call {
    Write(u32, std::ops::Range<usize>),
}

fn calls(blocks: &[u32], segment_blocks: u32) -> Vec<Call> {
    let calls = std::cell::RefCell::new(Vec::new());
    write_runs(
        blocks.len(),
        |k| blocks[k],
        segment_blocks,
        |start, run| calls.borrow_mut().push(Call::Write(start, run)),
    );
    calls.into_inner()
}

#[test]
fn each_run_of_consecutive_blocks_is_written_in_one_call() {
    use Call::*;
    assert_eq!(
        calls(&[3, 4, 5, 9, 10, 20], 1000),
        vec![Write(3, 0..3), Write(9, 3..5), Write(20, 5..6)]
    );
}

#[test]
fn a_run_stops_at_a_segment_file_s_end() {
    use Call::*;
    // blocks 6..10 with segments of 8: 6 and 7 in the first file, 8 and 9 in the next
    assert_eq!(
        calls(&[6, 7, 8, 9], 8),
        vec![Write(6, 0..2), Write(8, 2..4)]
    );
}

#[test]
fn no_blocks_no_writes() {
    assert!(calls(&[], 8).is_empty());
}
