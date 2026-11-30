//! Stored executions: append, search, restore, and prune.

use chrono::{DateTime, Utc};
use rusqlite::types::Value;
use rusqlite::{params, params_from_iter};

use super::schema::CREATE_HISTORY_FTS;
use super::*;

/// `executions.body_codec` values. `legacy` is a row whose body is still the
/// base64 string inside `executions.response`; it is read, never written.
const CODEC_LEGACY: &str = "legacy";
const CODEC_PLAIN: &str = "plain";
const CODEC_ZSTD: &str = "zstd";

/// zstd's default level. Compression is per body and runs on the send path, so
/// a cheap level keeps a large response from stalling the store.
const ZSTD_LEVEL: i32 = 3;

/// Store a body in the compressed column only when compressing actually shrinks
/// it; a small or already-compressed body stays `plain`, so a later read is a
/// copy rather than a decompress that would give back the same bytes.
fn encode_body(bytes: &[u8]) -> (&'static str, Vec<u8>) {
    match zstd::bulk::compress(bytes, ZSTD_LEVEL) {
        Ok(compressed) if compressed.len() < bytes.len() => (CODEC_ZSTD, compressed),
        _ => (CODEC_PLAIN, bytes.to_vec()),
    }
}

/// Rebuild a stored body. `size` is the uncompressed length recorded at append
/// time, which bounds the decompress so a corrupt length cannot allocate a
/// body far larger than the one that was stored. The empty codec is a row that
/// predates the column, and its body is still base64 inside the JSON row.
fn decode_body(
    stored: &StoredResponse,
    body: Option<Vec<u8>>,
    codec: &str,
    size: u64,
) -> Result<Vec<u8>> {
    match codec {
        CODEC_ZSTD => zstd::bulk::decompress(&body.unwrap_or_default(), size as usize)
            .map_err(|error| Error::Store(format!("stored response body: {error}"))),
        CODEC_PLAIN => Ok(body.unwrap_or_default()),
        _ => BASE64
            .decode(&stored.body_b64)
            .map_err(|error| Error::Store(format!("stored response body: {error}"))),
    }
}

/// The searchable text of a body, or `None` when it is not text. Only the first
/// [`MAX_INDEXED_BODY_BYTES`] are considered, ending on a character boundary, so
/// a huge or binary body cannot bloat the index.
fn body_text(bytes: &[u8]) -> Option<String> {
    let cap = restbook_core::store::MAX_INDEXED_BODY_BYTES;
    if bytes.len() <= cap {
        return std::str::from_utf8(bytes).ok().map(str::to_owned);
    }
    let capped = &bytes[..cap];
    let valid = std::str::from_utf8(capped)
        .map(|_| capped.len())
        .unwrap_or_else(|error| error.valid_up_to());
    std::str::from_utf8(&capped[..valid])
        .ok()
        .map(str::to_owned)
}

/// Rebuild the contentless `history_fts` from the executions still in the table,
/// decoding each stored body so its text is searchable. It cannot `DELETE`
/// individual rows, so every mutation that removes history — retention, a
/// single-send delete, a clear — drops and re-creates it inside the caller's
/// transaction so the index can never outlive its rows.
pub(super) fn rebuild_history_fts(tx: &rusqlite::Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch("DROP TABLE IF EXISTS history_fts;")?;
    tx.execute_batch(CREATE_HISTORY_FTS)?;

    let mut statement = tx.prepare(
        "SELECT e.id, r.url, r.method, r.name, e.response, e.body, e.body_codec, e.size_bytes
         FROM executions e
         JOIN requests r ON r.id = e.request_id",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, Option<Vec<u8>>>(5)?,
            row.get::<_, Option<String>>(6)?,
            row.get::<_, i64>(7)?,
        ))
    })?;
    let mut indexed = Vec::new();
    for row in rows {
        let (id, url, method, name, response_json, body, codec, size) = row?;
        let stored: StoredResponse = match serde_json::from_str(&response_json) {
            Ok(stored) => stored,
            Err(_) => continue,
        };
        let text = decode_body(
            &stored,
            body,
            codec.as_deref().unwrap_or(CODEC_LEGACY),
            size.max(0) as u64,
        )
        .ok()
        .and_then(|bytes| body_text(&bytes))
        .unwrap_or_default();
        indexed.push((id, url, method, name, text));
    }
    drop(statement);

    let mut insert = tx.prepare(
        "INSERT INTO history_fts(rowid, url, method, name, body) VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    for (id, url, method, name, text) in indexed {
        insert.execute(params![id, url, method, name, text])?;
    }
    Ok(())
}

pub(super) fn append_history(store: &SqlcipherStore, entry: &HistoryEntry) -> Result<i64> {
    // Cap the body before it is encoded so the store never holds more than the
    // limit for one send, and the entry records that it was cut.
    let capped = restbook_core::store::cap_entry_body(entry);
    let entry = &capped;
    let mut conn = store
        .conn
        .lock()
        .map_err(|_| Error::Store("history lock poisoned".to_owned()))?;

    let url_key = format!("{} {}", entry.request.method, entry.url);
    let received_at = entry.response.received_at.timestamp_millis();
    let (origin_kind, origin_id) = origin_parts(&entry.origin);

    // Metadata keeps its JSON row; the body moves out to a BLOB so it is not
    // base64-inflated before the page is encrypted.
    let (body_codec, stored_body) = encode_body(entry.response.body.as_bytes());
    let stored_response = StoredResponse {
        status: entry.response.status,
        headers: entry.response.headers.clone(),
        body_b64: String::new(),
        duration_ms: entry.response.duration_ms,
        received_at,
        final_url: entry.response.final_url.clone(),
        redirects: entry.response.redirects.clone(),
        truncated: entry.truncated,
    };

    // The history row and its search index row are written together so they
    // cannot drift: either both land or neither does.
    let tx = conn.transaction().map_err(db_error)?;

    tx.execute(
        "INSERT INTO requests (method, url, url_key, name, body, request_json, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(url_key) DO UPDATE SET
             method       = excluded.method,
             name         = excluded.name,
             body         = excluded.body,
             request_json = excluded.request_json,
             updated_at   = excluded.updated_at",
        params![
            entry.request.method.as_str(),
            entry.url,
            url_key,
            entry.request.name,
            serde_json::to_string(&entry.request.body)?,
            serde_json::to_string(&entry.request)?,
            received_at,
        ],
    )
    .map_err(db_error)?;

    let request_id: i64 = tx
        .query_row(
            "SELECT id FROM requests WHERE url_key = ?1",
            params![url_key],
            |row| row.get(0),
        )
        .map_err(db_error)?;

    tx.execute(
        "INSERT INTO executions
             (request_id, status, duration_ms, size_bytes, received_at, response,
              origin_kind, origin_id, body, body_codec)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            request_id,
            entry.response.status,
            entry.response.duration_ms as i64,
            entry.response.body.len() as i64,
            received_at,
            serde_json::to_string(&stored_response)?,
            origin_kind,
            origin_id,
            stored_body,
            body_codec,
        ],
    )
    .map_err(db_error)?;

    let execution_id = tx.last_insert_rowid();

    if store.fts {
        // The execution id is the rowid, which is the only identity a
        // contentless FTS5 table keeps. It is fresh from the insert above,
        // so this can never hit an existing rowid. The body's text joins the
        // url, method, and name in the index; a binary body indexes as empty.
        let text = body_text(entry.response.body.as_bytes()).unwrap_or_default();
        tx.execute(
            "INSERT INTO history_fts(rowid, url, method, name, body) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                execution_id,
                entry.url,
                entry.request.method.as_str(),
                entry.request.name,
                text,
            ],
        )
        .map_err(db_error)?;
    }

    tx.commit().map_err(db_error)?;
    Ok(execution_id)
}

pub(super) fn search_history_page(
    store: &SqlcipherStore,
    query: &str,
    filter: &HistoryFilter,
    limit: u32,
    after: Option<HistoryCursor>,
) -> Result<Vec<HistoryHit>> {
    let conn = store
        .conn
        .lock()
        .map_err(|_| Error::Store("history lock poisoned".to_owned()))?;

    let trimmed = query.trim();
    // The trigram tokenizer indexes three-character windows, so anything
    // shorter cannot be answered by the index and keeps the scan.
    if store.fts && trimmed.chars().count() >= 3 {
        // A corrupt or half-written index must not break search, so any FTS
        // error falls through to the `LIKE` scan below.
        if let Ok(hits) = search_history_fts(&conn, trimmed, filter, limit, after) {
            return Ok(hits);
        }
    }

    search_history_like(&conn, trimmed, filter, limit, after)
}

pub(super) fn get_history(store: &SqlcipherStore, id: i64) -> Result<Option<HistoryEntry>> {
    let conn = store
        .conn
        .lock()
        .map_err(|_| Error::Store("history lock poisoned".to_owned()))?;

    let row = conn.query_row(
        "SELECT r.method, r.url, r.name, r.body, r.request_json, e.response,
                e.origin_kind, e.origin_id, e.body, e.body_codec, e.size_bytes
         FROM executions e
         JOIN requests r ON r.id = e.request_id
         WHERE e.id = ?1",
        params![id],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, Option<Vec<u8>>>(8)?,
                row.get::<_, Option<String>>(9)?,
                row.get::<_, i64>(10)?,
            ))
        },
    );

    let (
        method,
        url,
        name,
        body,
        request_json,
        response_json,
        origin_kind,
        origin_id,
        stored_body,
        body_codec,
        size_bytes,
    ) = match row {
        Ok(row) => row,
        Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(None),
        Err(error) => return Err(db_error(error)),
    };

    // Rows written before `request_json` existed can still restore the
    // method, URL, and body; the other tabs did not survive in that schema.
    let request = if request_json.is_empty() {
        let mut request =
            RequestDef::new(Method::parse(&method).unwrap_or(Method::Get), url.clone());
        request.name = name;
        request.body = serde_json::from_str::<Body>(&body).unwrap_or_default();
        request
    } else {
        serde_json::from_str(&request_json)
            .map_err(|error| Error::Store(format!("stored request: {error}")))?
    };

    let stored: StoredResponse = serde_json::from_str(&response_json)
        .map_err(|error| Error::Store(format!("stored response: {error}")))?;
    let body = decode_body(
        &stored,
        stored_body,
        body_codec.as_deref().unwrap_or(CODEC_LEGACY),
        size_bytes.max(0) as u64,
    )?;
    let received_at =
        chrono::DateTime::from_timestamp_millis(stored.received_at).unwrap_or_default();

    Ok(Some(HistoryEntry {
        id,
        request,
        url,
        origin: origin_from_parts(&origin_kind, &origin_id),
        truncated: stored.truncated,
        response: ResponseRecord {
            status: stored.status,
            headers: stored.headers,
            body: body.into(),
            duration_ms: stored.duration_ms,
            received_at,
            final_url: stored.final_url,
            redirects: stored.redirects,
        },
    }))
}

pub(super) fn history_for_origin(
    store: &SqlcipherStore,
    origin: &Origin,
    filter: &HistoryFilter,
    limit: u32,
) -> Result<Option<Vec<HistoryHit>>> {
    let conn = store
        .conn
        .lock()
        .map_err(|_| Error::Store("history lock poisoned".to_owned()))?;

    let (kind, id) = origin_parts(origin);
    let mut sql = String::from(
        "SELECT e.id, r.method, r.url, e.status, e.received_at, e.size_bytes
         FROM executions e
         JOIN requests r ON r.id = e.request_id
         WHERE e.origin_kind = ?1 AND e.origin_id = ?2",
    );
    let mut values = vec![Value::Text(kind.to_owned()), Value::Text(id)];
    let mut next = 2;
    push_filter(&mut sql, &mut values, filter, &mut next);
    next += 1;
    sql.push_str(&format!(
        " ORDER BY e.received_at DESC, e.id DESC LIMIT ?{next}"
    ));
    values.push(Value::Integer(limit as i64));

    let mut statement = conn.prepare(&sql).map_err(db_error)?;
    let rows = statement
        .query_map(params_from_iter(values), history_hit)
        .map_err(db_error)?;

    let mut hits = Vec::new();
    for row in rows {
        hits.push(row.map_err(db_error)?);
    }
    Ok(Some(hits))
}

pub(super) fn reassign_history_origin(
    store: &SqlcipherStore,
    from: &Origin,
    to: &Origin,
) -> Result<u64> {
    let conn = store
        .conn
        .lock()
        .map_err(|_| Error::Store("history lock poisoned".to_owned()))?;

    let (from_kind, from_id) = origin_parts(from);
    let (to_kind, to_id) = origin_parts(to);
    // One statement, so a crash cannot leave half a draft's sends under the
    // old owner. The FTS index does not carry ownership, so it is untouched.
    let updated = conn
        .execute(
            "UPDATE executions SET origin_kind = ?1, origin_id = ?2
             WHERE origin_kind = ?3 AND origin_id = ?4",
            params![to_kind, to_id, from_kind, from_id],
        )
        .map_err(db_error)?;
    Ok(updated as u64)
}

pub(super) fn trim_history(store: &SqlcipherStore, keep: u32) -> Result<u64> {
    let mut conn = store
        .conn
        .lock()
        .map_err(|_| Error::Store("history lock poisoned".to_owned()))?;
    let tx = conn.transaction().map_err(db_error)?;

    // Retention is by age, not id: `received_at` is indexed, and an imported
    // execution can carry an older timestamp than the one before it.
    let removed = tx
        .execute(
            "DELETE FROM executions WHERE id NOT IN (
                 SELECT id FROM executions
                 ORDER BY received_at DESC, id DESC
                 LIMIT ?1
             )",
            params![trim_target(keep) as i64],
        )
        .map_err(db_error)?;

    if removed == 0 {
        tx.commit().map_err(db_error)?;
        return Ok(0);
    }

    // `history_fts` is contentless, so it cannot `DELETE` the pruned rows.
    // Rebuild it from what is left in the same transaction, exactly as the
    // open-time backfill does, so the index tracks the trimmed history.
    if store.fts {
        tx.execute_batch("DROP TABLE IF EXISTS history_fts;")
            .map_err(db_error)?;
        tx.execute_batch(CREATE_HISTORY_FTS).map_err(db_error)?;
        tx.execute(
            "INSERT INTO history_fts(rowid, url, method, name)
             SELECT e.id, r.url, r.method, r.name
             FROM executions e
             JOIN requests r ON r.id = e.request_id",
            [],
        )
        .map_err(db_error)?;
    }

    // A request row only exists to be joined by its executions. Once the
    // last execution for one is gone, its `request_json` is dead weight too.
    tx.execute(
        "DELETE FROM requests WHERE id NOT IN (SELECT DISTINCT request_id FROM executions)",
        [],
    )
    .map_err(db_error)?;

    tx.commit().map_err(db_error)?;
    Ok(removed as u64)
}

pub(super) fn trim_history_older_than(
    store: &SqlcipherStore,
    cutoff: DateTime<Utc>,
) -> Result<u64> {
    let mut conn = store
        .conn
        .lock()
        .map_err(|_| Error::Store("history lock poisoned".to_owned()))?;
    let tx = conn.transaction().map_err(db_error)?;

    // Retention is by age, not id: `received_at` is indexed, and an imported
    // execution can carry a timestamp older than the one stored before it.
    let removed = tx
        .execute(
            "DELETE FROM executions WHERE received_at < ?1",
            params![cutoff.timestamp_millis()],
        )
        .map_err(db_error)?;

    if removed == 0 {
        tx.commit().map_err(db_error)?;
        return Ok(0);
    }

    // `history_fts` is contentless, so it cannot `DELETE` the pruned rows.
    // Rebuild it from what is left in the same transaction so the index tracks
    // the trimmed history.
    if store.fts {
        rebuild_history_fts(&tx).map_err(db_error)?;
    }

    // A request row only exists to be joined by its executions. Once the last
    // execution for one is gone, its `request_json` is dead weight too.
    tx.execute(
        "DELETE FROM requests WHERE id NOT IN (SELECT DISTINCT request_id FROM executions)",
        [],
    )
    .map_err(db_error)?;

    tx.commit().map_err(db_error)?;
    Ok(removed as u64)
}

pub(super) fn history_retention(
    store: &SqlcipherStore,
    keep: u32,
    cutoff: Option<DateTime<Utc>>,
) -> Result<u64> {
    let conn = store
        .conn
        .lock()
        .map_err(|_| Error::Store("history lock poisoned".to_owned()))?;

    let removed: i64 = match cutoff {
        Some(cutoff) => conn
            .query_row(
                "SELECT COUNT(*) FROM executions
                 WHERE id NOT IN (
                     SELECT id FROM executions ORDER BY received_at DESC, id DESC LIMIT ?1
                 ) OR received_at < ?2",
                params![keep as i64, cutoff.timestamp_millis()],
                |row| row.get(0),
            )
            .map_err(db_error)?,
        None => conn
            .query_row(
                "SELECT COUNT(*) FROM executions
                 WHERE id NOT IN (
                     SELECT id FROM executions ORDER BY received_at DESC, id DESC LIMIT ?1
                 )",
                params![keep as i64],
                |row| row.get(0),
            )
            .map_err(db_error)?,
    };
    Ok(removed as u64)
}

pub(super) fn delete_history(store: &SqlcipherStore, id: i64) -> Result<bool> {
    let mut conn = store
        .conn
        .lock()
        .map_err(|_| Error::Store("history lock poisoned".to_owned()))?;
    let tx = conn.transaction().map_err(db_error)?;

    let removed = tx
        .execute("DELETE FROM executions WHERE id = ?1", params![id])
        .map_err(db_error)?;
    if removed == 0 {
        tx.commit().map_err(db_error)?;
        return Ok(false);
    }

    // The request row only exists to be joined by its executions; the last
    // one going away orphans it.
    tx.execute(
        "DELETE FROM requests WHERE id NOT IN (SELECT DISTINCT request_id FROM executions)",
        [],
    )
    .map_err(db_error)?;
    if store.fts {
        rebuild_history_fts(&tx).map_err(db_error)?;
    }

    tx.commit().map_err(db_error)?;
    Ok(true)
}

pub(super) fn clear_history(store: &SqlcipherStore) -> Result<u64> {
    let mut conn = store
        .conn
        .lock()
        .map_err(|_| Error::Store("history lock poisoned".to_owned()))?;
    let tx = conn.transaction().map_err(db_error)?;

    let removed = tx.execute("DELETE FROM executions", []).map_err(db_error)?;
    if removed == 0 {
        tx.commit().map_err(db_error)?;
        return Ok(0);
    }

    tx.execute("DELETE FROM requests", []).map_err(db_error)?;
    if store.fts {
        rebuild_history_fts(&tx).map_err(db_error)?;
    }

    tx.commit().map_err(db_error)?;
    Ok(removed as u64)
}

pub(super) fn delete_history_for_origin(store: &SqlcipherStore, origin: &Origin) -> Result<u64> {
    let mut conn = store
        .conn
        .lock()
        .map_err(|_| Error::Store("history lock poisoned".to_owned()))?;
    let (kind, id) = origin_parts(origin);
    let tx = conn.transaction().map_err(db_error)?;

    let removed = tx
        .execute(
            "DELETE FROM executions WHERE origin_kind = ?1 AND origin_id = ?2",
            params![kind, id],
        )
        .map_err(db_error)?;
    if removed == 0 {
        tx.commit().map_err(db_error)?;
        return Ok(0);
    }

    tx.execute(
        "DELETE FROM requests WHERE id NOT IN (SELECT DISTINCT request_id FROM executions)",
        [],
    )
    .map_err(db_error)?;
    if store.fts {
        rebuild_history_fts(&tx).map_err(db_error)?;
    }

    tx.commit().map_err(db_error)?;
    Ok(removed as u64)
}

/// The `LIKE` scan, kept verbatim: it is the fallback when the FTS index is
/// unavailable or cannot be trusted for the query (fewer than 3 characters).
/// An empty query becomes `%%`, which matches everything: most recent first.
fn search_history_like(
    conn: &Connection,
    query: &str,
    filter: &HistoryFilter,
    limit: u32,
    after: Option<HistoryCursor>,
) -> Result<Vec<HistoryHit>> {
    let pattern = format!("%{}%", query.to_ascii_lowercase());

    let mut sql = String::from(
        "SELECT e.id, r.method, r.url, e.status, e.received_at, e.size_bytes
         FROM executions e
         JOIN requests r ON r.id = e.request_id
         WHERE (lower(r.url) LIKE ?1
            OR lower(r.method) LIKE ?1
            OR lower(r.name) LIKE ?1)",
    );
    let mut values = vec![Value::Text(pattern)];
    let mut next = 1;
    push_filter(&mut sql, &mut values, filter, &mut next);
    push_cursor(&mut sql, &mut values, after, &mut next);
    next += 1;
    sql.push_str(&format!(
        " ORDER BY e.received_at DESC, e.id DESC LIMIT ?{next}"
    ));
    values.push(Value::Integer(limit as i64));

    let mut statement = conn.prepare(&sql).map_err(db_error)?;
    let rows = statement
        .query_map(params_from_iter(values), history_hit)
        .map_err(db_error)?;

    let mut hits = Vec::new();
    for row in rows {
        hits.push(row.map_err(db_error)?);
    }
    Ok(hits)
}

/// Indexed substring search. The query is escaped into a single FTS5 phrase, so
/// any FTS operator the user typed (`"`, `*`, `-`, `NEAR`) is taken literally
/// and can never turn into a syntax error or broaden the match.
fn search_history_fts(
    conn: &Connection,
    query: &str,
    filter: &HistoryFilter,
    limit: u32,
    after: Option<HistoryCursor>,
) -> Result<Vec<HistoryHit>> {
    let phrase = format!("\"{}\"", query.replace('"', "\"\""));

    let mut sql = String::from(
        "SELECT e.id, r.method, r.url, e.status, e.received_at, e.size_bytes
         FROM history_fts
         JOIN executions e ON e.id = history_fts.rowid
         JOIN requests r ON r.id = e.request_id
         WHERE history_fts MATCH ?1",
    );
    let mut values = vec![Value::Text(phrase)];
    let mut next = 1;
    push_filter(&mut sql, &mut values, filter, &mut next);
    push_cursor(&mut sql, &mut values, after, &mut next);
    next += 1;
    sql.push_str(&format!(
        " ORDER BY e.received_at DESC, e.id DESC LIMIT ?{next}"
    ));
    values.push(Value::Integer(limit as i64));

    let mut statement = conn.prepare(&sql).map_err(db_error)?;
    let rows = statement
        .query_map(params_from_iter(values), history_hit)
        .map_err(db_error)?;

    let mut hits = Vec::new();
    for row in rows {
        hits.push(row.map_err(db_error)?);
    }
    Ok(hits)
}

/// Append the filter's conditions to `sql`, continuing the `?N` numbering from
/// `next`. Values are bound, never interpolated.
fn push_filter(
    sql: &mut String,
    values: &mut Vec<Value>,
    filter: &HistoryFilter,
    next: &mut usize,
) {
    if !filter.methods.is_empty() {
        sql.push_str(" AND upper(r.method) IN (");
        for (index, method) in filter.methods.iter().enumerate() {
            if index > 0 {
                sql.push_str(", ");
            }
            *next += 1;
            sql.push_str(&format!("?{next}"));
            values.push(Value::Text(method.to_ascii_uppercase()));
        }
        sql.push(')');
    }

    if !filter.status_classes.is_empty() {
        sql.push_str(" AND (e.status / 100) IN (");
        for (index, class) in filter.status_classes.iter().enumerate() {
            if index > 0 {
                sql.push_str(", ");
            }
            *next += 1;
            sql.push_str(&format!("?{next}"));
            values.push(Value::Integer(i64::from(*class)));
        }
        sql.push(')');
    }

    if let Some(since) = filter.since {
        *next += 1;
        sql.push_str(&format!(" AND e.received_at >= ?{next}"));
        values.push(Value::Integer(since.timestamp_millis()));
    }

    if let Some(until) = filter.until {
        *next += 1;
        sql.push_str(&format!(" AND e.received_at <= ?{next}"));
        values.push(Value::Integer(until.timestamp_millis()));
    }
}

/// Append the keyset predicate for `after`: strictly older than the cursor under
/// the `received_at DESC, id DESC` order, so a next page never repeats or skips
/// a row even if a new send lands between pages.
fn push_cursor(
    sql: &mut String,
    values: &mut Vec<Value>,
    after: Option<HistoryCursor>,
    next: &mut usize,
) {
    let Some(cursor) = after else {
        return;
    };
    let at = *next + 1;
    let id = *next + 2;
    *next += 2;
    sql.push_str(&format!(
        " AND (e.received_at < ?{at} OR (e.received_at = ?{at} AND e.id < ?{id}))"
    ));
    values.push(Value::Integer(cursor.at_millis));
    values.push(Value::Integer(cursor.id));
}

fn history_hit(row: &rusqlite::Row<'_>) -> rusqlite::Result<HistoryHit> {
    let received_at: i64 = row.get(4)?;
    let size_bytes: i64 = row.get(5)?;
    Ok(HistoryHit {
        id: row.get(0)?,
        method: row.get(1)?,
        url: row.get(2)?,
        status: row.get(3)?,
        at: chrono::DateTime::from_timestamp_millis(received_at)
            .map(|at| at.to_rfc3339())
            .unwrap_or_default(),
        size_bytes: Some(size_bytes.max(0) as u64),
    })
}

/// Read-only totals for the storage readout. `page_count * page_size` is the
/// main database file; the WAL beside it is not counted, because checkpointing
/// it to measure would write on what is otherwise a read.
pub(super) fn history_stats(store: &SqlcipherStore) -> Result<HistoryStats> {
    let conn = store
        .conn
        .lock()
        .map_err(|_| Error::Store("history lock poisoned".to_owned()))?;

    let executions: i64 = conn
        .query_row("SELECT COUNT(*) FROM executions", [], |row| row.get(0))
        .map_err(db_error)?;
    let largest: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(size_bytes), 0) FROM executions",
            [],
            |row| row.get(0),
        )
        .map_err(db_error)?;
    let page_count = pragma_i64(&conn, "page_count")?;
    let page_size = pragma_i64(&conn, "page_size")?;

    Ok(HistoryStats {
        database_bytes: Some((page_count.max(0) as u64).saturating_mul(page_size.max(0) as u64)),
        executions: executions.max(0) as u64,
        largest_response_bytes: largest.max(0) as u64,
    })
}

/// Read a `PRAGMA` that returns one number. SQLCipher reports some pages as
/// text (`cipher_page_size`) while SQLite reports the same pragma as an
/// integer, so the value is read as a `Value` and coerced rather than typed.
fn pragma_i64(conn: &Connection, name: &str) -> Result<i64> {
    let value = conn
        .query_row(&format!("PRAGMA {name}"), [], |row| {
            row.get::<_, rusqlite::types::Value>(0)
        })
        .map_err(db_error)?;
    Ok(match value {
        rusqlite::types::Value::Integer(number) => number,
        rusqlite::types::Value::Real(number) => number as i64,
        rusqlite::types::Value::Text(text) => text.parse().unwrap_or(0),
        _ => 0,
    })
}

/// The `(kind, id)` pair an execution stores for its owner. `Standalone` keeps
/// an empty id so the pair is a stable, indexable key.
fn origin_parts(origin: &Origin) -> (&'static str, String) {
    match origin {
        Origin::Standalone => ("standalone", String::new()),
        Origin::Saved { node } => ("saved", node.clone()),
        Origin::Draft { draft } => ("draft", draft.to_string()),
    }
}

/// The inverse of [`origin_parts`]. An unknown kind (a hand-edited database, or
/// one written by a newer build) reads as `Standalone`, which changes nothing
/// except falling back to a URL search.
fn origin_from_parts(kind: &str, id: &str) -> Origin {
    match kind {
        "saved" if !id.is_empty() => Origin::Saved {
            node: id.to_owned(),
        },
        "draft" => id
            .parse::<i64>()
            .map(|draft| Origin::Draft { draft })
            .unwrap_or_default(),
        _ => Origin::Standalone,
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredResponse {
    status: u16,
    headers: Vec<(String, String)>,
    // Only rows written before the body moved to its own BLOB carry this; a new
    // row leaves it empty and reads its bytes from the `body` column instead.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    body_b64: String,
    duration_ms: u64,
    received_at: i64,
    // Added with the redirect record. Responses stored before it load with
    // `None`/empty, which is exactly what an un-redirected response means.
    #[serde(default)]
    final_url: Option<String>,
    #[serde(default)]
    redirects: Vec<RedirectHop>,
    // Added with the body cap: a row stored before it loads as untruncated,
    // which is right because nothing ever capped those bodies.
    #[serde(default)]
    truncated: bool,
}
