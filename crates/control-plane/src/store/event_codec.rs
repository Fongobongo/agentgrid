//! SQLite functions for event JSON. Running on SQLite's worker keeps zstd
//! off the async executor, including during migrations and HA replay.
use libsqlite3_sys as ffi;
use std::ffi::c_int;

const MIN_BYTES: usize = 1024;
const MAX_BYTES: usize = 16 * 1024 * 1024;

type Callback =
    unsafe extern "C" fn(*mut ffi::sqlite3_context, c_int, *mut *mut ffi::sqlite3_value);

pub(super) async fn register(conn: &mut sqlx::SqliteConnection) -> Result<(), sqlx::Error> {
    let mut handle = conn.lock_handle().await?;
    for (name, callback) in [
        (c"ag_event_json", decode as Callback),
        (c"ag_event_pack", encode as Callback),
    ] {
        // SAFETY: sqlx locks the live connection for registration. Static
        // callbacks and names have no associated state to free.
        let rc = unsafe {
            ffi::sqlite3_create_function_v2(
                handle.as_raw_handle().as_ptr(),
                name.as_ptr(),
                1,
                ffi::SQLITE_UTF8 | ffi::SQLITE_DETERMINISTIC | ffi::SQLITE_INNOCUOUS,
                std::ptr::null_mut(),
                Some(callback),
                None,
                None,
                None,
            )
        };
        if rc != ffi::SQLITE_OK {
            return Err(sqlx::Error::Protocol(format!(
                "event codec registration failed: {rc}"
            )));
        }
    }
    Ok(())
}

unsafe extern "C" fn encode(
    ctx: *mut ffi::sqlite3_context,
    _: c_int,
    args: *mut *mut ffi::sqlite3_value,
) {
    // SAFETY: SQLite passes exactly one protected value. Read its UTF-8 bytes
    // only during this callback and have SQLite copy the result before return.
    unsafe {
        let value = *args;
        let ptr = ffi::sqlite3_value_text(value);
        let len = ffi::sqlite3_value_bytes(value) as usize;
        if ptr.is_null() {
            ffi::sqlite3_result_error_nomem(ctx);
        } else if !(MIN_BYTES..=MAX_BYTES).contains(&len) {
            ffi::sqlite3_result_value(ctx, value);
        } else {
            let input = std::slice::from_raw_parts(ptr, len);
            match zstd::bulk::compress(input, 1) {
                Ok(data) if data.len() < len => ffi::sqlite3_result_blob(
                    ctx,
                    data.as_ptr().cast(),
                    data.len() as c_int,
                    ffi::SQLITE_TRANSIENT(),
                ),
                _ => ffi::sqlite3_result_value(ctx, value),
            }
        }
    }
}

fn decompress(bytes: &[u8]) -> Option<String> {
    let size = zstd::zstd_safe::get_frame_content_size(bytes).ok()??;
    if !(MIN_BYTES as u64..=MAX_BYTES as u64).contains(&size) {
        return None;
    }
    let data = zstd::bulk::decompress(bytes, size as usize).ok()?;
    if data.len() as u64 != size {
        return None;
    }
    String::from_utf8(data).ok()
}

unsafe extern "C" fn decode(
    ctx: *mut ffi::sqlite3_context,
    _: c_int,
    args: *mut *mut ffi::sqlite3_value,
) {
    // SAFETY: SQLite owns the argument for this call. The transient result
    // is copied before the backing Vec drops. Never trust a frame's size.
    unsafe {
        let value = *args;
        if ffi::sqlite3_value_type(value) != ffi::SQLITE_BLOB {
            ffi::sqlite3_result_value(ctx, value);
            return;
        }
        let ptr = ffi::sqlite3_value_blob(value);
        let len = ffi::sqlite3_value_bytes(value) as usize;
        if !ptr.is_null() && len <= MAX_BYTES {
            let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), len);
            if let Some(data) = decompress(bytes) {
                ffi::sqlite3_result_text(
                    ctx,
                    data.as_ptr().cast(),
                    data.len() as c_int,
                    ffi::SQLITE_TRANSIENT(),
                );
                return;
            }
        }
        ffi::sqlite3_result_error(ctx, c"invalid compressed event".as_ptr(), -1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::Connection;

    #[tokio::test]
    async fn compact_existing_event_history() {
        let mut db = sqlx::SqliteConnection::connect("sqlite::memory:")
            .await
            .unwrap();
        register(&mut db).await.unwrap();
        sqlx::query("CREATE TABLE task_events(id,attempt_id,sequence,type,payload TEXT,created_at,ingest_id)").execute(&mut db).await.unwrap();
        let data = serde_json::json!({"text":"history ".repeat(512)}).to_string();
        sqlx::query("INSERT INTO task_events(type,payload,ingest_id) VALUES('stdout',?,17)")
            .bind(&data)
            .execute(&mut db)
            .await
            .unwrap();
        sqlx::raw_sql(include_str!("../../migrations/0063_events_fts.sql"))
            .execute(&mut db)
            .await
            .unwrap();
        sqlx::raw_sql(include_str!("../../migrations/0136_compact_events.sql"))
            .execute(&mut db)
            .await
            .unwrap();
        let row: (String, String, i64) = sqlx::query_as(
            "SELECT typeof(payload),ag_event_json(payload),ingest_id FROM task_events
             JOIN events_fts ON events_fts.rowid=ingest_id WHERE payload_text MATCH 'history'",
        )
        .fetch_one(&mut db)
        .await
        .unwrap();
        assert_eq!(row, ("blob".into(), data, 17));
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM sqlite_schema WHERE name='events_fts_content'",
        )
        .fetch_one(&mut db)
        .await
        .unwrap();
        assert_eq!(n, 0);
        assert!(sqlx::query("SELECT ag_event_json(x'0011')")
            .execute(&mut db)
            .await
            .is_err());
    }
}
