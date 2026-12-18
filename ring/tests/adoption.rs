use ppbl_ring::adoption::first_request;

#[test]
fn ordered_requests_start_at_the_first_unskipped_frame() {
    assert_eq!(first_request(0, 100), 0);
    assert_eq!(first_request(99, 100), 0);
    assert_eq!(first_request(100, 100), 100);
    assert_eq!(first_request(237, 100), 200);
    assert_eq!(first_request(0, 0), 0);
}
