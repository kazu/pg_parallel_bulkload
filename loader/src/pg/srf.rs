//! V1 function calls: arguments, and set-returning functions that
//! materialise their rows (`InitMaterializedSRF`, `tuplestore_putvalues`).

use pgrx::datum::FromDatum;
use pgrx::pg_sys;

pub use pg_sys::Datum;

/// The call PostgreSQL made to a V1 function: its `fcinfo`.
#[derive(Clone, Copy)]
pub struct Call(pg_sys::FunctionCallInfo);

impl Call {
    /// The exported function's `fcinfo`, as PostgreSQL passed it.
    pub fn from_raw(fcinfo: pg_sys::FunctionCallInfo) -> Call {
        Call(fcinfo)
    }

    pub fn raw(self) -> pg_sys::FunctionCallInfo {
        self.0
    }

    /// `PG_GET_COLLATION()`.
    pub fn collation(self) -> pg_sys::Oid {
        // SAFETY: the call PostgreSQL made.
        unsafe { (*self.0).fncollation }
    }

    /// `PG_GETARG_DATUM(n)`.
    pub fn arg_datum(self, n: usize) -> Datum {
        // SAFETY: the call PostgreSQL made; `n` is below its nargs.
        unsafe {
            assert!(n < (*self.0).nargs as usize);
            (*self.0).args.as_slice((*self.0).nargs as usize)[n].value
        }
    }

    /// `PG_GETARG_*(n)`; `None` for a NULL argument.
    pub fn arg<T: FromDatum>(self, n: usize) -> Option<T> {
        // SAFETY: the call PostgreSQL made; `n` is below its nargs (pg_getarg checks).
        unsafe { pgrx::fcinfo::pg_getarg::<T>(self.0, n) }
    }

    /// `InitMaterializedSRF(fcinfo, 0)`.
    pub fn init_materialized(self) {
        // SAFETY: a set-returning call's fcinfo.
        unsafe { pg_sys::InitMaterializedSRF(self.0, 0) }
    }

    /// `tuplestore_putvalues(rsinfo->setResult, rsinfo->setDesc, values, nulls)`.
    pub fn put_values(self, values: &[Datum], nulls: &[bool]) {
        assert_eq!(values.len(), nulls.len());
        // SAFETY: after init_materialized, resultinfo is a ReturnSetInfo with a
        // tuplestore and a descriptor of as many columns as the SQL declaration.
        unsafe {
            let rsinfo = &*((*self.0).resultinfo as *const pg_sys::ReturnSetInfo);
            assert_eq!((*rsinfo.setDesc).natts as usize, values.len());
            pg_sys::tuplestore_putvalues(
                rsinfo.setResult,
                rsinfo.setDesc,
                values.as_ptr() as *mut Datum,
                nulls.as_ptr() as *mut bool,
            )
        }
    }
}

/// A bytea of the bytes (the same varlena as a text).
pub fn bytea_datum(b: &[u8]) -> Datum {
    // SAFETY: the bytes and their length; palloc'd in the current context.
    unsafe {
        Datum::from(pg_sys::cstring_to_text_with_len(
            b.as_ptr().cast(),
            b.len() as i32,
        ))
    }
}

/// `CStringGetTextDatum`.
pub fn text_datum(s: &str) -> Datum {
    // SAFETY: the bytes and their length; the text is palloc'd in the current context.
    unsafe {
        Datum::from(pg_sys::cstring_to_text_with_len(
            s.as_ptr().cast(),
            s.len() as i32,
        ))
    }
}
