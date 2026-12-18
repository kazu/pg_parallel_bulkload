//! dbgen's .tbl record rule (`Format::tbl`): the delimiter right before a
//! record's end closes the record instead of opening an empty field.

use ppbl_ring::csv::{Cursor, Field, Format};

fn tbl() -> Format {
    Format {
        delim: b'|',
        quote: b'"',
        escape: b'"',
        null: Vec::new(),
        tbl: true,
    }
}

fn split_all(input: &[u8], fmt: &Format) -> Vec<Vec<Option<String>>> {
    split_all_with_end(input, fmt, false)
}

fn split_all_with_end(input: &[u8], fmt: &Format, supplied_end: bool) -> Vec<Vec<Option<String>>> {
    let mut buf = input.to_vec();
    buf.push(0); // spare byte
    let len = input.len();
    let mut offsets: Vec<Vec<Field>> = Vec::new();
    {
        let mut cursor = Cursor::new(&mut buf, len, fmt);
        loop {
            let mut rec = Vec::new();
            let result = if supplied_end {
                cursor.split_record_to(len, |_, f| rec.push(f))
            } else {
                cursor.next_record(|_, f| rec.push(f))
            };
            match result.unwrap() {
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

#[test]
fn supplied_lf_end_preserves_tbl_records_terminated_by_cr() {
    for input in [&b"1|a|\r2|b|\n"[..], &b"1||\r2|\"\"|\n"[..]] {
        assert_eq!(
            split_all_with_end(input, &tbl(), true),
            split_all(input, &tbl())
        );
    }
}

#[test]
fn tbl_closes_the_record_at_the_delimiter_before_the_newline() {
    let fmt = tbl();
    let recs = split_all(b"1|a|b|\n2|c||\r\n3|d|\n|\n", &fmt);
    assert_eq!(
        recs,
        vec![
            vec![Some("1".into()), Some("a".into()), Some("b".into())],
            vec![Some("2".into()), Some("c".into()), None],
            vec![Some("3".into()), Some("d".into())],
            vec![None],
        ]
    );
    // the last record may end at the buffer, delimiter and all
    assert_eq!(
        split_all(b"4|e|", &fmt),
        vec![vec![Some("4".into()), Some("e".into())]]
    );
    // the same bytes as plain CSV: the '|' opens an empty last field
    let plain = Format {
        tbl: false,
        ..tbl()
    };
    assert_eq!(split_all(b"1|a|\n", &plain)[0].len(), 3);
}
