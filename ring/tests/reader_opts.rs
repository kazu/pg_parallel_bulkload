use seekzstdsep::{RecordChainExt, RecordReader, RecordReaderOpenOptions};
use std::io::Write;

#[test]
fn frame_readers_reuse_the_file_without_reading_frame_zero() {
    let path = std::env::temp_dir().join(format!("ppbl-open-opts-{}.zst", std::process::id()));
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let expected = std::fs::read(fixture.join("small.csv")).unwrap();
    std::fs::copy(fixture.join("small.csv.seek.zst"), &path).unwrap();
    let mut opts = RecordReaderOpenOptions::new();
    opts.path = Some(path.clone());
    opts.boundary = Some(seekzstdsep::find::Boundary::Separator(b"\n".to_vec()));
    let mut opened = RecordReader::open_with_opts(opts).unwrap();
    let count = opened.records_per_frame();
    assert!(opened.frame_count() > 1);
    let mut actual = Vec::new();
    opened
        .records_from(0)
        .take(count)
        .write_to(&mut actual)
        .unwrap();

    // Neither reopening the path nor decoding frame zero can now succeed.
    let mut file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.write_all(&[0; 4]).unwrap();
    drop(file);
    std::fs::remove_file(&path).unwrap();

    let readers: Vec<_> = (1..opened.frame_count())
        .map(|frame| {
            RecordReader::open_with_opts(RecordReaderOpenOptions {
                path: None,
                boundary: None,
                reuse: Some(&opened),
                start_frame: frame,
            })
            .unwrap()
        })
        .collect();
    let threads: Vec<_> = readers
        .into_iter()
        .map(|mut reader| {
            std::thread::spawn(move || {
                let mut bytes = Vec::with_capacity(8192);
                reader
                    .records_from(0)
                    .take(count)
                    .write_to(&mut bytes)
                    .unwrap();
                bytes
            })
        })
        .collect();
    for thread in threads {
        actual.extend_from_slice(&thread.join().unwrap());
    }
    assert_eq!(actual, expected);
}

#[test]
fn processing_workers_open_once_and_read_their_assigned_frames() {
    use ppbl_ring::frames::FrameReader;
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    for (name, stride) in [("small.csv", None), ("small.fixed", Some(35))] {
        let path = fixture.join(format!("{name}.seek.zst"));
        let parent = FrameReader::open_with(&path, stride).unwrap();
        let nframes = parent.table().len();
        let mut expected = std::fs::read(fixture.join(name)).unwrap();
        if let Some(stride) = stride {
            expected.truncate(expected.len() / stride as usize * stride as usize);
        }
        let mut actual = Vec::new();
        for worker in 0..4 {
            let mut reader = FrameReader::open_with(&path, stride).unwrap();
            let mut bytes = Vec::new();
            let mut ends = Vec::new();
            for frame in nframes * worker / 4..nframes * (worker + 1) / 4 {
                reader
                    .read_records_into(frame, &mut bytes, &mut ends)
                    .unwrap();
                assert_eq!(ends.last().copied().unwrap_or(0), bytes.len());
                actual.extend_from_slice(&bytes);
            }
        }
        assert_eq!(actual, expected);
    }
}
