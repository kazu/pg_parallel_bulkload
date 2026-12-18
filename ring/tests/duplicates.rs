use ppbl_ring::duplicates::input_order;

#[test]
fn interleaved_extent_claims_restore_input_order_without_reordering_each_worker() {
    // These are equal-key entries in physical TID order. Each worker claims
    // successive extents, but the claims from different workers interleave.
    let mut group = [(2, 10), (0, 20), (1, 30), (2, 40), (0, 50), (1, 60)];
    let mut output = vec![999];
    input_order(&mut group, &mut output);
    assert_eq!(output, [20, 50, 30, 60, 10, 40]);
    assert_eq!(output.first(), Some(&20));
    assert_eq!(output.last(), Some(&40));
}

#[test]
fn empty_and_single_worker_groups_reuse_output_without_stale_rows() {
    let mut output = vec![999];
    input_order(&mut [(0, 4), (0, 8), (0, 12)], &mut output);
    assert_eq!(output, [4, 8, 12]);
    input_order(&mut [], &mut output);
    assert!(output.is_empty());
}
