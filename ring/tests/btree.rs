use ppbl_ring::btree::MAX_ITEM_SIZE;

#[test]
fn an_entry_may_take_2704_bytes() {
    // BTMaxItemSize, not BTMaxItemSizeNoHeapTid's 2,712
    assert_eq!(MAX_ITEM_SIZE, 2704);
}
