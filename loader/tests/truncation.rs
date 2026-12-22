//! A DIRECT load's guard against crash recovery replaying an earlier
//! truncation over its pages: the heap pages it appended to the table and to
//! its TOAST table are logged in full, read back from the file, when they are
//! no more bytes than the WAL since the last checkpoint's redo point, and
//! otherwise only for a relation whose main fork that WAL cuts; none when the
//! table needs no WAL (RelationNeedsWAL).  A checkpoint that completes under
//! the read of that WAL makes it start over from the new redo point
//! (pg_mock/xlog.rs gives the WAL, pg_mock/smgr.rs the file).

mod pg_mock;

use pg_mock::numbers::{load, table};
use pg_mock::rel::Table;
use pg_mock::texts::table as texts;
use pg_mock::xlog::{
    logged_blocks, logged_pages, set_wal_level, set_wal_since_redo, unread_records, Record,
};
use pgrx::pg_sys;

/// table(0)'s relfilenumber.
const NUMBERS: u32 = 16384;

/// A record of resource manager `rmid` with xl_info `info`, its main data
/// read as an xl_smgr_truncate of `relfilenumber` with `flags`.
fn record(rmid: u32, info: u32, relfilenumber: u32, flags: u32, past_end: bool) -> Record {
    Record::Truncate {
        rmid: rmid as pg_sys::RmgrId,
        info: info as u8,
        locator: pg_sys::RelFileLocator {
            spcOid: pg_sys::DEFAULTTABLESPACE_OID,
            dbOid: pg_sys::Oid::from(pg_mock::rel::DATABASE),
            relNumber: pg_sys::Oid::from(relfilenumber),
        },
        flags,
        past_end,
    }
}

/// An `XLOG_SMGR_TRUNCATE` as storage.c's RelationTruncate logs it.
fn truncate(relfilenumber: u32, flags: u32, past_end: bool) -> Record {
    let (smgr, info) = (
        pg_sys::RmgrIds::RM_SMGR_ID,
        pg_sys::XLOG_SMGR_TRUNCATE | pg_sys::XLR_SPECIAL_REL_UPDATE,
    );
    record(smgr, info, relfilenumber, flags, past_end)
}

type Logged = Vec<(pg_sys::BlockNumber, Vec<u8>)>;

/// A load into `t` at `wal_level` after `bytes` of WAL holding `records`:
/// the pages of the table's file, and the pages logged.
fn load_after(
    t: Table,
    wal_level: pg_sys::WalLevel::Type,
    bytes: u64,
    records: Vec<Record>,
) -> (Vec<Vec<u8>>, Logged) {
    let dir = pg_mock::file::DataDir::new();
    pg_mock::rel::set_table(t);
    set_wal_level(wal_level);
    set_wal_since_redo(bytes, records);
    if let Err(error) = load(&[]) {
        panic!("the load failed: {}", error.message);
    }
    (dir.heap_pages(), logged_pages())
}

fn lsn(page: &[u8]) -> u64 {
    let h = pg_mock::page::header(page);
    if cfg!(target_endian = "little") {
        h.pd_lsn.lsn.rotate_left(32)
    } else {
        h.pd_lsn.lsn
    }
}

#[test]
fn appended_pages_are_logged_when_replay_could_cut_them() {
    let heap = pg_sys::SMGR_TRUNCATE_HEAP;
    let vm = pg_sys::SMGR_TRUNCATE_VM;
    let replica = pg_sys::WalLevel::WAL_LEVEL_REPLICA;
    let minimal = pg_sys::WalLevel::WAL_LEVEL_MINIMAL;

    // more WAL than pages: all of them logged, the WAL not read
    let (pages, logged) = load_after(
        table(0),
        replica,
        8 << 20,
        vec![truncate(NUMBERS, heap, false)],
    );
    assert!(pages.len() > 1, "the rows take more than one page");
    let blocks: Vec<_> = logged.iter().map(|&(b, _)| b).collect();
    assert_eq!(blocks, (0..pages.len() as u32).collect::<Vec<_>>());
    for ((_, image), page) in logged.iter().zip(&pages) {
        assert_eq!(image, page, "the file's page as it is");
    }
    assert!(
        pages[1..].iter().all(|p| lsn(p) == 0),
        "the file's pages keep LSN 0"
    );
    assert_eq!(unread_records(), 1, "the WAL is not read");

    // fewer bytes of WAL than pages: read, and the table's heap cut logs them
    let (pages, logged) = load_after(
        table(0),
        replica,
        0x100,
        vec![
            truncate(NUMBERS + 1, heap, false),
            truncate(NUMBERS, vm, false),
            truncate(NUMBERS, heap, false),
        ],
    );
    assert_eq!(logged.len(), pages.len());
    assert_eq!(unread_records(), 0);

    // another table's cut, the visibility map's, records that are no
    // truncation though their main data reads as one of the table's heap (a
    // heap update, its info XLOG_SMGR_TRUNCATE's bits, and an
    // XLOG_SMGR_CREATE), and a cut past the flushed end log nothing
    let update = pg_sys::XLOG_HEAP_UPDATE;
    let create = pg_sys::XLOG_SMGR_CREATE | pg_sys::XLR_SPECIAL_REL_UPDATE;
    let (_, logged) = load_after(
        table(0),
        replica,
        0x100,
        vec![
            truncate(NUMBERS + 1, heap, false),
            truncate(NUMBERS, vm, false),
            record(pg_sys::RmgrIds::RM_HEAP_ID, update, NUMBERS, heap, false),
            record(pg_sys::RmgrIds::RM_SMGR_ID, create, NUMBERS, heap, false),
            truncate(NUMBERS, heap, true),
        ],
    );
    assert_eq!(logged, Logged::new());
    assert_eq!(unread_records(), 0);

    // wal_level=minimal: a table whose storage is not new needs WAL, one
    // created in this transaction does not
    let (pages, logged) = load_after(
        table(0),
        minimal,
        8 << 20,
        vec![truncate(NUMBERS, heap, false)],
    );
    assert_eq!(logged.len(), pages.len());
    let (_, logged) = load_after(
        table(pg_mock::xact::SUBXID),
        minimal,
        8 << 20,
        vec![truncate(NUMBERS, heap, false)],
    );
    assert_eq!(logged, Logged::new());

    // a table's TOAST table (pg_mock/toast.rs): its pages appended are logged
    // after its first page, as the table's, and when the WAL is read, by the
    // TOAST table's own cut
    let toast = pg_mock::toast::TOAST;
    let toast_logged = |bytes, records| {
        let _dir = pg_mock::file::DataDir::new();
        pg_mock::rel::set_table(texts(0));
        set_wal_since_redo(bytes, records);
        logged_blocks();
        if let Err(error) = pg_mock::texts::load(&[]) {
            panic!("the load failed: {}", error.message);
        }
        let blocks = pg_mock::toast::pages().len() as u32;
        let logged = logged_blocks();
        let of = |relfilenumber| -> Vec<_> {
            logged
                .iter()
                .filter(|&&(r, _)| r == relfilenumber)
                .map(|&(_, b)| b)
                .collect()
        };
        (blocks, of(NUMBERS), of(toast))
    };
    let (blocks, _, logged) = toast_logged(8 << 20, vec![]);
    assert!(blocks > 1, "the chunks take more than one page");
    assert_eq!(logged, [0].into_iter().chain(0..blocks).collect::<Vec<_>>());
    let (blocks, heap_logged, logged) = toast_logged(0x100, vec![truncate(toast, heap, false)]);
    assert_eq!(heap_logged, [0], "the table's first page alone");
    assert_eq!(logged, [0].into_iter().chain(0..blocks).collect::<Vec<_>>());

    // a checkpoint completing under the read moves the redo point and removes
    // the WAL being read: its ERROR is flushed, and the read from the new
    // redo point finds the table's cut
    let (pages, logged) = load_after(
        table(0),
        replica,
        0x100,
        vec![Record::Checkpoint, truncate(NUMBERS, heap, false)],
    );
    assert_eq!(logged.len(), pages.len());
    assert_eq!(unread_records(), 0);
    let thrown = pg_mock::elog::take_thrown();
    assert!(thrown.is_none(), "the ERROR is flushed: {thrown:?}");

    // WAL that cannot be read fails the load
    let _dir = pg_mock::file::DataDir::new();
    pg_mock::rel::set_table(table(0));
    set_wal_since_redo(0x100, vec![Record::Invalid(c"invalid record length")]);
    let error = load(&[]).expect_err("the load fails");
    assert_eq!(error.message, "could not read WAL: invalid record length");
}
