//! Raw SQLite session/changeset primitives.
//!
//! Applying and inverting a changeset is a storage operation: it works on a
//! live connection and knows nothing about elections or peers. Replication
//! calls in, but the primitives live next to the database they act on.

use anyhow::{bail, Result};
use std::ffi::c_void;
use std::os::raw::c_int;

#[derive(Default)]
struct ApplyCtx {
    conflicts: u32,
}

unsafe extern "C" fn abort_on_conflict(
    ctx: *mut c_void,
    _conflict: c_int,
    _iter: *mut libsqlite3_sys::sqlite3_changeset_iter,
) -> c_int {
    // SAFETY: `ctx` points to the live ApplyCtx owned by `apply_raw`.
    let ctx = unsafe { &mut *(ctx as *mut ApplyCtx) };
    ctx.conflicts += 1;
    libsqlite3_sys::SQLITE_CHANGESET_ABORT
}

/// Apply a changeset (or concatenated batch) to the connection behind `db`.
/// The caller holds the connection's lock handle. Any conflict aborts the
/// whole apply, which makes the caller fall back to a snapshot.
///
/// # Safety
/// `db` must be a live sqlite3 handle and the caller must hold its lock.
pub unsafe fn apply_raw(db: *mut libsqlite3_sys::sqlite3, bytes: &[u8]) -> Result<u32> {
    let mut ctx = ApplyCtx::default();
    // SAFETY: valid handle; `bytes` outlives the call; the context is live.
    let rc = unsafe {
        libsqlite3_sys::sqlite3changeset_apply(
            db,
            bytes.len() as c_int,
            bytes.as_ptr() as *mut c_void,
            None,
            Some(abort_on_conflict),
            &mut ctx as *mut ApplyCtx as *mut c_void,
        )
    };
    if rc != libsqlite3_sys::SQLITE_OK {
        bail!(
            "sqlite3changeset_apply failed (rc={rc}, conflicts={})",
            ctx.conflicts
        );
    }
    Ok(ctx.conflicts)
}

/// Reverse a changeset: `INSERT` becomes `DELETE`, `DELETE` becomes `INSERT`,
/// and `UPDATE` keeps its primary key with the old/new images swapped. Applying
/// the result to the database the forward changeset produced restores the rows
/// exactly as they were before it.
pub fn invert_changeset(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut n: c_int = 0;
    let mut ptr: *mut c_void = std::ptr::null_mut();
    // SAFETY: `bytes` is a well-formed changeset; `n`/`ptr` are out pointers.
    let rc = unsafe {
        libsqlite3_sys::sqlite3changeset_invert(
            bytes.len() as c_int,
            bytes.as_ptr() as *const c_void,
            &mut n,
            &mut ptr,
        )
    };
    if rc != libsqlite3_sys::SQLITE_OK || ptr.is_null() {
        bail!("sqlite3changeset_invert failed (rc={rc})");
    }
    // SAFETY: SQLite allocated `n` readable bytes at `ptr`.
    let out = unsafe { std::slice::from_raw_parts(ptr as *const u8, n as usize) }.to_vec();
    // SAFETY: freed exactly once, after the copy.
    unsafe { libsqlite3_sys::sqlite3_free(ptr) };
    Ok(out)
}
