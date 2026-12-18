mod pg_mock;

use pg_mock::file::DataDir;
use pg_mock::mq::DiagnosticEvent;
use pg_mock::numbers::table;

fn field(body: &[u8], wanted: u8) -> String {
    let mut pos = 0;
    while pos < body.len() && body[pos] != 0 {
        let code = body[pos];
        pos += 1;
        let end = body[pos..].iter().position(|b| *b == 0).unwrap() + pos;
        if code == wanted {
            return String::from_utf8(body[pos..end].to_vec()).unwrap();
        }
        pos = end + 1;
    }
    panic!("wire field {} missing", wanted as char);
}

#[test]
fn expression_notices_and_warnings_reach_client_once_in_input_order() {
    let _dir = DataDir::new();
    pg_mock::mq::remote_output();
    pg_mock::index::diagnostic_expression(true);
    pg_mock::rel::set_table(pg_mock::rel::Table {
        indexed: true,
        ..table(0)
    });
    pg_mock::mq::client_notices();
    let result = pg_mock::numbers::load(&["PARALLEL_WORKERS=2"]);
    pg_mock::parallel::remove_segments();
    result.expect("the expression only raises NOTICE and WARNING");
    let notices = pg_mock::mq::client_notices();
    assert_eq!(notices.len(), 1000, "one diagnostic per input row");
    for (index, body) in notices.iter().enumerate() {
        let row = index + 1;
        assert_eq!(field(body, b'M'), format!("f: row {row}"));
        assert_eq!(
            field(body, b'S'),
            if row % 2 == 0 { "WARNING" } else { "NOTICE" }
        );
        assert_eq!(
            field(body, b'W'),
            "PL/pgSQL function f(integer) line 1 at RAISE"
        );
    }
    assert_eq!(
        pg_mock::mq::diagnostic_events(),
        [
            DiagnosticEvent::Detached {
                worker: 0,
                notices: 500,
            },
            DiagnosticEvent::Detached {
                worker: 1,
                notices: 1000,
            },
        ]
    );
}
