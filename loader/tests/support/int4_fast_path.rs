use super::*;

unsafe extern "C-unwind" fn replacement_input(_: pg_sys::FunctionCallInfo) -> Datum {
    Datum::from(777usize)
}

#[test]
fn int4_hook_receives_the_original_input() {
    let oid = pg_sys::INT4OID;
    let fmgr = pg_sys::FmgrInfo {
        fn_oid: pg_sys::Oid::from(pg_sys::F_INT4IN),
        fn_addr: Some(replacement_input),
        ..Default::default()
    };
    let mut input = TypeInput {
        oid,
        io_param: oid,
        typmod: -1,
        standard_int4in: uses_standard_int4in(oid, &fmgr),
        fmgr,
    };
    assert_eq!(input.value(c"42"), Datum::from(777usize));
}

#[test]
fn only_the_actual_standard_input_entry_is_eligible() {
    let mut fmgr = pg_sys::FmgrInfo {
        fn_oid: pg_sys::Oid::from(pg_sys::F_INT4IN),
        fn_addr: Some(type_input_int4in),
        ..Default::default()
    };
    assert!(uses_standard_int4in(pg_sys::INT4OID, &fmgr));
    assert!(!uses_standard_int4in(pg_sys::TEXTOID, &fmgr));

    fmgr.fn_oid = pg_sys::Oid::from(pg_sys::F_INT4IN + 1);
    assert!(!uses_standard_int4in(pg_sys::INT4OID, &fmgr));
}

#[test]
fn only_unsigned_decimal_in_range_skips_postgres_input() {
    assert_eq!(parse_canonical_int4(c"0"), Some(0));
    assert_eq!(parse_canonical_int4(c"42"), Some(42));
    assert_eq!(parse_canonical_int4(c"00042"), Some(42));
    assert_eq!(parse_canonical_int4(c"2147483647"), Some(i32::MAX as u32));
    for input in [
        c"",
        c"+42",
        c"-42",
        c"-2147483648",
        c" 42",
        c"42 ",
        c"1_000",
        c"0x2a",
        c"2147483648",
        c"42x",
    ] {
        assert_eq!(
            parse_canonical_int4(input),
            None,
            "{input:?} must use PostgreSQL input",
        );
    }
}
