mod pg_mock;

#[test]
fn hex_nullif_checks_the_declared_end_after_an_embedded_nul() {
    let _dir = pg_mock::file::DataDir::new();
    pg_mock::rel::set_table(pg_mock::numbers::table(0));
    // Four-byte records 31002200 and 31002223. Both start with the C string
    // "1", but only the first has a NUL at the declared NULLIF length (3).
    let input = concat!(
        "INPUT=",
        env!("CARGO_MANIFEST_DIR"),
        "/tests/data/binary-char-nullif.dat.seek.zst"
    );

    for column in ["CHAR(4)", "VARCHAR(4)"] {
        let column = format!("COL={column} NULLIF 310058");
        let options = [
            "OUTPUT=public.numbers",
            input,
            "TYPE=BINARY",
            &column,
            "WRITER=BUFFERED",
            "PARALLEL_WORKERS=1",
        ];
        pg_mock::call::ppbl_load(&options).unwrap_or_else(|error| panic!("{}", error.message));
        assert_eq!(pg_mock::heap::inserted(), 2);
        assert_eq!(pg_mock::heap::inserted_values(), vec![1]);
    }
}
