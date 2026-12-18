mod pg_mock;

use pg_mock::mq::DiagnosticEvent;
use pg_mock::numbers::table;

#[test]
fn completed_worker_detaches_before_later_worker_error_is_replayed() {
    let _dir = pg_mock::file::DataDir::new();
    pg_mock::mq::remote_output();
    pg_mock::index::diagnostic_expression(true);
    pg_mock::index::fail_expression_on_row(501);
    pg_mock::rel::set_table(pg_mock::rel::Table {
        indexed: true,
        ..table(0)
    });

    let result = pg_mock::numbers::load(&["PARALLEL_WORKERS=2"]);
    pg_mock::parallel::remove_segments();

    let error = result.expect_err("the later worker raises PostgreSQL ERROR");
    assert_eq!(error.message, "f: row 501");
    assert_eq!(
        error.context.as_deref(),
        Some("PL/pgSQL function f(integer) line 1 at RAISE")
    );
    let notices = pg_mock::mq::client_notices();
    assert_eq!(notices.len(), 501);
    let message = b"Mf: row 501\0";
    assert!(notices[500]
        .windows(message.len())
        .any(|field| field == message));
    let events = pg_mock::mq::diagnostic_events();
    assert!(
        events.starts_with(&[
            DiagnosticEvent::Detached {
                worker: 0,
                notices: 500,
            },
            DiagnosticEvent::ErrorReplayed,
        ]),
        "{events:?}"
    );
}
