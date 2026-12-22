//! C-free target checks, truncation, and pg_bulkload load-status bytes.

use pgrx::pg_sys;
use pgrx::PgSqlErrorCode;

use crate::pg::error;
use crate::pg::relation::Rel;

/// The fields at the start of pg_bulkload's 512-byte load-status record.
#[repr(C)]
struct StatusFields {
    relid: pg_sys::Oid,
    locator: pg_sys::RelFileLocator,
    exist_cnt: pg_sys::BlockNumber,
    create_cnt: pg_sys::BlockNumber,
}

/// The on-disk load-status record shared with pg_bulkload recovery.
#[repr(C)]
pub struct LoadStatus {
    fields: StatusFields,
    padding: [u8; 512 - std::mem::size_of::<StatusFields>()],
}

const _: () = assert!(std::mem::size_of::<StatusFields>() == 24);
const _: () = assert!(std::mem::size_of::<LoadStatus>() == 512);
const _: () = assert!(std::mem::offset_of!(StatusFields, relid) == 0);
const _: () = assert!(std::mem::offset_of!(StatusFields, locator) == 4);
const _: () = assert!(std::mem::offset_of!(StatusFields, exist_cnt) == 16);
const _: () = assert!(std::mem::offset_of!(StatusFields, create_cnt) == 20);

impl LoadStatus {
    pub fn new(
        relid: pg_sys::Oid,
        locator: pg_sys::RelFileLocator,
        exist_cnt: pg_sys::BlockNumber,
    ) -> LoadStatus {
        LoadStatus {
            fields: StatusFields {
                relid,
                locator,
                exist_cnt,
                create_cnt: 0,
            },
            padding: [0; 512 - std::mem::size_of::<StatusFields>()],
        }
    }

    pub fn set_create_cnt(&mut self, create_cnt: pg_sys::BlockNumber) {
        self.fields.create_cnt = create_cnt;
    }

    pub fn bytes(&self) -> &[u8] {
        // SAFETY: repr(C) fixes the field order and `padding` is initialized.
        unsafe { std::slice::from_raw_parts((self as *const LoadStatus).cast(), 512) }
    }

    pub fn path(&self) -> String {
        format!(
            "{}/{}.{}.loadstatus",
            super::LSF_DIR,
            self.fields.locator.dbOid.to_u32() as i32,
            self.fields.relid.to_u32() as i32
        )
    }
}

/// Check the same target kind, privileges, and table access method as
/// pg_bulkload's `VerifyTarget`.
pub fn verify_target(rel: &Rel, max_dup_errors: i64) {
    // SAFETY: `rel` is open and its relcache pg_class row is live.
    let form = unsafe { &*(*rel.raw()).rd_rel };
    let kind = form.relkind as u8;
    if kind != pg_sys::RELKIND_RELATION {
        let kind_name = match kind {
            pg_sys::RELKIND_PARTITIONED_TABLE => "partitioned table",
            pg_sys::RELKIND_FOREIGN_TABLE => "foreign table",
            pg_sys::RELKIND_VIEW => "view",
            pg_sys::RELKIND_SEQUENCE => "sequence",
            _ => "non-table relation",
        };
        error::raise(
            PgSqlErrorCode::ERRCODE_WRONG_OBJECT_TYPE,
            format!(
                "cannot load to {kind_name} \"{}\"",
                crate::pg::fmgr::rel_name(rel.oid())
            ),
        );
    }

    let required = pg_sys::ACL_INSERT as pg_sys::AclMode
        | if max_dup_errors == 0 {
            0
        } else {
            pg_sys::ACL_DELETE as pg_sys::AclMode
        };
    // SAFETY: the relation is open and generated pg_sys calls guard ERRORs.
    unsafe {
        let actual = pg_sys::pg_class_aclmask(
            rel.oid(),
            pg_sys::GetUserId(),
            required,
            pg_sys::AclMaskHow::ACLMASK_ALL,
        );
        if actual != required {
            pg_sys::aclcheck_error(
                pg_sys::AclResult::ACLCHECK_NO_PRIV,
                pg_sys::get_relkind_objtype(form.relkind),
                pg_sys::get_rel_name(rel.oid()),
            );
        }
    }
    if form.relam != pg_sys::HEAP_TABLE_AM_OID {
        error::raise(
            PgSqlErrorCode::ERRCODE_FEATURE_NOT_SUPPORTED,
            "pg_bulkload only supports tables with \"heap\" access method",
        );
    }
}

/// Execute PostgreSQL's TRUNCATE command for this table and advance the
/// command counter, matching pg_bulkload's `TruncateTable`.
pub fn truncate_table(relid: pg_sys::Oid) {
    // SAFETY: the names are allocated in the current PostgreSQL memory
    // context and remain live through ExecuteTruncate.
    unsafe {
        let namespace = pg_sys::get_namespace_name(pg_sys::get_rel_namespace(relid));
        let relation = pg_sys::get_rel_name(relid);
        let range = pg_sys::makeRangeVar(namespace, relation, -1);
        let mut stmt = pg_sys::TruncateStmt {
            type_: pg_sys::NodeTag::T_TruncateStmt,
            relations: pg_sys::lappend(std::ptr::null_mut(), range.cast()),
            behavior: pg_sys::DropBehavior::DROP_RESTRICT,
            ..Default::default()
        };
        pg_sys::ExecuteTruncate(&mut stmt);
        pg_sys::CommandCounterIncrement();
    }
}
