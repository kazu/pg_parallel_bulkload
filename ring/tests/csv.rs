//! CSV boundary and split rules, checked against pg_bulkload's behaviour
//! (lib/parser_csv.c ReadCSVFieldsInternal).

use ppbl_ring::csv::{Cursor, Field, Format, SplitError};

fn csv() -> Format {
    Format {
        delim: b',',
        quote: b'"',
        escape: b'"',
        null: Vec::new(),
        tbl: false,
    }
}

fn split_all(input: &[u8], fmt: &Format) -> Vec<Vec<Option<String>>> {
    let mut buf = input.to_vec();
    buf.push(0); // spare byte
    let len = input.len();
    let mut offsets: Vec<Vec<Field>> = Vec::new();
    {
        let mut cursor = Cursor::new(&mut buf, len, fmt);
        loop {
            let mut rec = Vec::new();
            match cursor.next_record(|_, f| rec.push(f)).unwrap() {
                Some(_) => offsets.push(rec),
                None => break,
            }
        }
    }
    offsets
        .into_iter()
        .map(|rec| {
            rec.into_iter()
                .map(|f| {
                    f.map(|off| {
                        let end = buf[off..].iter().position(|&b| b == 0).unwrap();
                        String::from_utf8(buf[off..off + end].to_vec()).unwrap()
                    })
                })
                .collect()
        })
        .collect()
}

fn s(x: &str) -> Option<String> {
    Some(x.to_string())
}

#[test]
fn split_plain_fields_and_null_on_empty_unquoted() {
    let recs = split_all(b"1,x,,\"\"\n2,,y\n", &csv());
    assert_eq!(
        recs,
        vec![
            vec![s("1"), s("x"), None, s("")],
            vec![s("2"), None, s("y")]
        ]
    );
}

#[test]
fn split_unquotes_and_unescapes_in_place() {
    let recs = split_all(b"\"a,b\",\"say \"\"hi\"\"\",c\"d\"e\n", &csv());
    assert_eq!(recs, vec![vec![s("a,b"), s("say \"hi\""), s("cde")]]);
}

#[test]
fn a_line_end_inside_quotes_is_the_records_error() {
    // the seek.zst premise: a line end always ends a record, so a quote still
    // open there is that record's error and the split goes on with the next line
    let fmt = csv();
    let mut buf = b"\"line\nbreak\",1\r\n2,3\rlast,row".to_vec();
    let len = buf.len();
    buf.push(0);
    let mut cursor = Cursor::new(&mut buf, len, &fmt);
    assert_eq!(
        cursor.next_record(|_, _| {}),
        Err(SplitError::UnterminatedQuote)
    );
    assert_eq!(
        cursor.next_record(|_, _| {}),
        Err(SplitError::UnterminatedQuote)
    );
    assert_eq!(cursor.next_record(|_, _| {}), Ok(Some(2)));
    assert_eq!(cursor.next_record(|_, _| {}), Ok(Some(2)));
    assert_eq!(cursor.next_record(|_, _| {}), Ok(None));
}

#[test]
fn split_uses_custom_escape_and_null_string() {
    let fmt = Format {
        delim: b';',
        quote: b'\'',
        escape: b'\\',
        null: b"NULL".to_vec(),
        tbl: false,
    };
    let recs = split_all(b"'it\\'s';NULL;'NULL';\n", &fmt);
    assert_eq!(recs, vec![vec![s("it's"), None, s("NULL"), s("")]]);
}

#[test]
fn split_reports_every_field_index_in_order() {
    let fmt = csv();
    let mut buf = b"a,b,c\n".to_vec();
    buf.push(0);
    let mut cursor = Cursor::new(&mut buf, 6, &fmt);
    let mut seen = Vec::new();
    assert_eq!(
        cursor.next_record(|i, f| seen.push((i, f))).unwrap(),
        Some(3)
    );
    assert_eq!(seen, vec![(0, Some(0)), (1, Some(2)), (2, Some(4))]);
    assert_eq!(cursor.next_record(|_, _| {}).unwrap(), None);
}

#[test]
fn split_rejects_unterminated_quote() {
    let fmt = csv();
    let mut buf = b"\"abc".to_vec();
    buf.push(0);
    let mut cursor = Cursor::new(&mut buf, 4, &fmt);
    assert_eq!(
        cursor.next_record(|_, _| {}),
        Err(SplitError::UnterminatedQuote)
    );
    // the record ran to the end of the buffer: nothing follows it
    assert_eq!(cursor.next_record(|_, _| {}), Ok(None));
}

#[test]
fn split_handles_quotes_and_cr_endings() {
    let fmt = csv();
    let input = b"1,\"a,b\"\n2,\"he said \"\"hi\"\"\"\r\n3,plain\r4,\"c,d\"\n5,last";
    let recs = split_all(input, &fmt);
    assert_eq!(recs.len(), 5);
    assert_eq!(recs[0], vec![s("1"), s("a,b")]);
    assert_eq!(recs[1], vec![s("2"), s("he said \"hi\"")]);
    assert_eq!(recs[2], vec![s("3"), s("plain")]);
    assert_eq!(recs[3], vec![s("4"), s("c,d")]);
    assert_eq!(recs[4], vec![s("5"), s("last")]);
}
