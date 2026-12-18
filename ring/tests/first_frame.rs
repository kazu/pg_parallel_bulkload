use ppbl_ring::frames::{first_record, FrameReader};
use std::cell::Cell;
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::sync::OnceLock;

fn name_fixture() -> PathBuf {
    std::env::temp_dir().join(format!("ppbl-first-{}.seek.zst", std::process::id()))
}

fn reader() -> FrameReader {
    static FIXTURE: OnceLock<std::fs::File> = OnceLock::new();
    let file = FIXTURE.get_or_init(|| {
        let path = name_fixture();
        let mut file = std::fs::File::create(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let data = b"0000001,example\n".repeat(1048576 / 16);
        // Frames are 1 MiB, as in the loader benchmarks. Nine frames exercise
        // both single-frame and multiple-frame shares with eight workers.
        assert_eq!(data.len(), 1048576);
        seekzstdsep::convert_to_seekable_zst_reader(
            &data.repeat(9)[..],
            &mut file,
            data.len(),
            true,
            b"\n",
            None,
        )
        .unwrap();
        file
    });
    FrameReader::open(format!("/proc/self/fd/{}", file.as_raw_fd())).unwrap()
}

#[test]
fn first_frame_survives_sampling_and_is_consumed_without_a_second_read() {
    let mut input = reader();
    let initial = input.stats().frames;
    let n = input.table().len();
    let first = input.first(0..n, 10, 10).unwrap().unwrap();
    assert_eq!(first.frame(), 1);
    assert_eq!(input.stats().frames - initial, 1);
    let ptr = first.bytes().as_ptr();
    let original = first.bytes().to_vec();
    let mut sampling_copy = first.bytes().to_vec();
    sampling_copy.fill(0);
    assert_eq!(first.bytes(), original);
    let mut reference = reader();
    let mut expected = Vec::new();
    let mut buf = Vec::new();
    let mut seen = Vec::new();
    input
        .walk_first(
            0..n,
            10,
            10,
            || false,
            &mut buf,
            Some(first),
            |frame, record, bytes| {
                if frame == 1 {
                    assert_eq!(ptr, bytes.as_ptr(), "reuse the allocation");
                }
                reference.read_into(frame, &mut expected).unwrap();
                assert_eq!(*bytes, expected);
                assert_eq!(record, first_record(frame, 10));
                seen.push(frame);
                bytes.fill(0);
            },
        )
        .unwrap();
    assert_eq!(seen, (1..n).collect::<Vec<_>>());
    assert_eq!(input.stats().frames - initial, (n - 1) as u64);
}

#[test]
fn empty_skipped_and_stopped_shares_do_not_read_more_frames() {
    let mut input = reader();
    let initial = input.stats().frames;
    let n = input.table().len();
    assert!(input.first(0..0, 10, 0).unwrap().is_none());
    assert!(input.first(0..n, 10, n as u64 * 10).unwrap().is_none());
    assert_eq!(input.stats().frames - initial, 0);
    let first = input.first(0..n, 10, 0).unwrap();
    input
        .walk_first(
            0..n,
            10,
            0,
            || true,
            &mut Vec::new(),
            first,
            |_, _, _| panic!("stopped"),
        )
        .unwrap();
    assert_eq!(input.stats().frames - initial, 1);
    let first = input.first(0..n, 10, 0).unwrap();
    let stop = Cell::new(false);
    input
        .walk_first(
            0..n,
            10,
            0,
            || stop.get(),
            &mut Vec::new(),
            first,
            |_, _, _| stop.set(true),
        )
        .unwrap();
    assert_eq!(input.stats().frames - initial, 2);
}

#[test]
fn worker_shares_cover_the_input_and_each_frame_is_read_once() {
    let mut reference = reader();
    let n = reference.table().len();
    let mut expected = Vec::new();
    reference
        .walk(
            0..n,
            1,
            0,
            || false,
            &mut Vec::new(),
            |_, _, bytes| expected.extend_from_slice(bytes),
        )
        .unwrap();
    let actual = std::thread::scope(|scope| {
        (0..8)
            .map(|worker| {
                scope.spawn(move || {
                    let mut input = reader();
                    let initial = input.stats().frames;
                    let share = input.table().share(worker, 8);
                    let first = input.first(share.clone(), 1, 0).unwrap();
                    let mut bytes = Vec::new();
                    input
                        .walk_first(
                            share.clone(),
                            1,
                            0,
                            || false,
                            &mut Vec::new(),
                            first,
                            |_, _, frame| bytes.extend_from_slice(frame),
                        )
                        .unwrap();
                    assert_eq!(input.stats().frames - initial, share.len() as u64);
                    bytes
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .flat_map(|h| h.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(actual, expected);
}

#[test]
fn fixture_is_unlinked_once_opened() {
    let _input = reader();
    assert!(!name_fixture().exists());
}
