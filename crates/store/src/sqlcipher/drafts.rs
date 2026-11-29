//! Drafts: a sent request that has a row and no collection node.

use rusqlite::params;

use super::*;

pub(super) fn drafts(store: &SqlcipherStore) -> Result<Vec<Draft>> {
    let conn = store
        .conn
        .lock()
        .map_err(|_| Error::Store("history lock poisoned".to_owned()))?;

    let mut statement = conn
        .prepare("SELECT id, request_json, updated_at FROM drafts ORDER BY updated_at DESC")
        .map_err(db_error)?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })
        .map_err(db_error)?;

    let mut drafts = Vec::new();
    for row in rows {
        let (id, request_json, updated_at) = row.map_err(db_error)?;
        drafts.push(Draft {
            id,
            request: serde_json::from_str(&request_json)
                .map_err(|error| Error::Store(format!("stored draft: {error}")))?,
            updated_at: chrono::DateTime::from_timestamp_millis(updated_at).unwrap_or_default(),
        });
    }
    Ok(drafts)
}

pub(super) fn save_draft(store: &SqlcipherStore, draft: &Draft) -> Result<i64> {
    let conn = store
        .conn
        .lock()
        .map_err(|_| Error::Store("history lock poisoned".to_owned()))?;

    let request_json = serde_json::to_string(&draft.request)?;
    let updated_at = draft.updated_at.timestamp_millis();

    // An id of `0` means "not stored yet", exactly as on `HistoryEntry`.
    if draft.id == 0 {
        conn.execute(
            "INSERT INTO drafts (request_json, updated_at) VALUES (?1, ?2)",
            params![request_json, updated_at],
        )
        .map_err(db_error)?;
        return Ok(conn.last_insert_rowid());
    }

    conn.execute(
        "INSERT INTO drafts (id, request_json, updated_at)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(id) DO UPDATE SET
             request_json = excluded.request_json,
             updated_at   = excluded.updated_at",
        params![draft.id, request_json, updated_at],
    )
    .map_err(db_error)?;
    Ok(draft.id)
}

pub(super) fn delete_draft(store: &SqlcipherStore, id: i64) -> Result<()> {
    let conn = store
        .conn
        .lock()
        .map_err(|_| Error::Store("history lock poisoned".to_owned()))?;
    conn.execute("DELETE FROM drafts WHERE id = ?1", params![id])
        .map_err(db_error)?;
    Ok(())
}
