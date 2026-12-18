//! Input position of the first ordered request after SKIP.

pub fn first_request(skip: u64, per_frame: u64) -> u64 {
    let per_frame = per_frame.max(1);
    skip / per_frame * per_frame
}
