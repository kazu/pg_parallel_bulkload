//! An input whose middle frame holds fewer records than frame 0's stops the
//! load with an ERROR at that frame (frames.rs `read_to`), rather than
//! loading the next frame's first record twice.  How to write the file again
//! is its DETAIL, which a pool of workers hands the leader too.
//! tests/data/numbers_short_third.csv.seek.zst is the rows 1 to 14 in frames
//! of 4, 4, 3 and 3 records (nushell's zstdsep plugin: `1..8 | each {|i|
//! $"($i)"} | zstdsep save --records-per-frame 4 <file>`, then 9..11 the
//! same with `--append`, and 12..14 with `--append --records-per-frame 3
//! --trust-records-per-frame`).

mod pg_mock;

use pg_mock::file::DataDir;
use pg_mock::numbers::table;
use pgrx::PgSqlErrorCode;

#[test]
fn a_middle_frame_of_fewer_records_stops_the_load() {
    let input = format!(
        "{}/tests/data/numbers_short_third.csv.seek.zst",
        env!("CARGO_MANIFEST_DIR")
    );
    let error = format!(
        "input file \"{input}\" frame 2 holds 3 records, not 4: every frame but the last \
         holds the records of frame 0"
    );
    let detail = format!(
        "Write the file again with 4 records a frame: seekzstdsep cat --from 0 --cnt 33 \
         '{input}' | seekzstdsep convert -c 4 -k > <new>"
    );
    let input_option = format!("INPUT={input}");
    let load = |workers: &str| {
        let _dir = DataDir::new();
        pg_mock::rel::set_table(table(0));
        let loaded = pg_mock::call::ppbl_load(&[
            "OUTPUT=public.numbers",
            &input_option,
            "TYPE=CSV",
            "WRITER=BUFFERED",
            workers,
        ]);
        let rows = pg_mock::heap::inserted_values();
        let Err(e) = loaded else {
            panic!("{workers}: the load took {rows:?}");
        };
        (e.code, e.message, e.detail, e.hint)
    };
    // one process, then a pool of two workers, the second one reading frame 2
    let got = [load("PARALLEL_WORKERS=1"), load("PARALLEL_WORKERS=2")];
    pg_mock::parallel::remove_segments();
    let code = PgSqlErrorCode::ERRCODE_DATA_EXCEPTION as i32;
    let expected = (code, error, Some(detail), None::<String>);
    assert_eq!(got, [expected.clone(), expected]);
}
