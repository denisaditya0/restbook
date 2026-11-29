//! Tables, migrations, and the search index.

use rusqlite::{params, Connection};

use super::*;

const SETTING_FTS_BACKFILLED: &str = "fts_backfilled";

/// Contentless (`content=''`) so the index holds no second copy of the history,
/// keyed by the execution id as its rowid; the trigram tokenizer provides the
/// substring search. Created outside `SCHEMA` so a build without FTS5/trigram
/// still opens the database, and only success marks the store indexed.
pub(super) const CREATE_HISTORY_FTS: &str = "CREATE VIRTUAL TABLE IF NOT EXISTS history_fts \
     USING fts5(url, method, name, content='', tokenize='trigram');";

/// Index for owner-scoped history. Not part of `SCHEMA`: an old database has
/// neither origin column until the `ALTER`s in `open` add them, and the batch
/// would fail on the unknown column.
const CREATE_EXECUTIONS_ORIGIN_INDEX: &str = "CREATE INDEX IF NOT EXISTS executions_origin \
     ON executions(origin_kind, origin_id, received_at DESC);";

const SCHEMA: &str = r#"
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS requests (
    id           INTEGER PRIMARY KEY,
    method       TEXT NOT NULL,
    url          TEXT NOT NULL,
    url_key      TEXT NOT NULL UNIQUE,
    name         TEXT NOT NULL,
    body         TEXT NOT NULL,
    request_json TEXT NOT NULL DEFAULT '',
    updated_at   INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS executions (
    id          INTEGER PRIMARY KEY,
    request_id  INTEGER NOT NULL REFERENCES requests(id),
    status      INTEGER NOT NULL,
    duration_ms INTEGER NOT NULL,
    size_bytes  INTEGER NOT NULL,
    received_at INTEGER NOT NULL,
    response    TEXT NOT NULL,
    -- Who owned the request when it was sent: `standalone`, `saved`, or
    -- `draft`; `origin_id` is the node id or the draft row id. Old databases
    -- gain these columns in `open` (SQLite has no ADD COLUMN IF NOT EXISTS).
    origin_kind TEXT NOT NULL DEFAULT 'standalone',
    origin_id   TEXT NOT NULL DEFAULT '',
    -- The response body as a BLOB, optionally zstd-compressed, so it is not
    -- base64-inflated inside `response`. `body_codec` says how to read it; an
    -- empty value marks an old row whose body is still base64 in `response`.
    body        BLOB,
    body_codec  TEXT NOT NULL DEFAULT ''
);

CREATE INDEX IF NOT EXISTS executions_received_at ON executions(received_at DESC);

CREATE TABLE IF NOT EXISTS collections (
    id         TEXT PRIMARY KEY,
    name       TEXT NOT NULL,
    json       TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS environments (
    name       TEXT PRIMARY KEY,
    json       TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS drafts (
    id           INTEGER PRIMARY KEY,
    request_json TEXT NOT NULL,
    updated_at   INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
"#;

impl SqlcipherStore {
    /// Open with a key the caller already holds. Production code reaches this
    /// through [`open`], which takes the key from the OS keyring; the tests pin
    /// one instead, because a headless machine may have no credential store to
    /// read it back from.
    pub(crate) fn open_with_key(path: impl AsRef<Path>, key: &[u8; 32]) -> Result<Self> {
        let path = path.as_ref();
        let hex: String = key.iter().map(|byte| format!("{byte:02x}")).collect();

        if let Some(parent) = path.parent() {
            crate::secure::create_dir(parent)?;
        }
        let mut conn = Connection::open(path).map_err(db_error)?;
        // SQLCipher creates the database itself, so the platform's umask decides
        // its mode. Tighten it here; a failure is logged rather than taking the
        // store down, because falling back to plaintext JSONL would be worse.
        if let Err(error) = crate::secure::restrict_path(path) {
            log::warn!("could not restrict {} permissions: {error}", path.display());
        }
        // The key pragma must run before anything else touches the database;
        // the blob-literal form avoids quoting issues for arbitrary key bytes.
        // `cipher_memory_security = OFF` is deliberate: it does not weaken the
        // encrypted-at-rest guarantee, but cuts per-statement cost, which
        // matters because search runs synchronously on UI changes.
        conn.execute_batch(&format!(
            "PRAGMA key = \"x'{hex}'\";\n\
             PRAGMA cipher_memory_security = OFF;\n\
             PRAGMA journal_mode = WAL;\n\
             PRAGMA synchronous = NORMAL;\n\
             PRAGMA temp_store = MEMORY;"
        ))
        .map_err(db_error)?;
        conn.execute_batch(SCHEMA).map_err(db_error)?;
        // Databases created before `request_json` existed already have the
        // table, so the `CREATE` above was a no-op. SQLite has no
        // `ADD COLUMN IF NOT EXISTS`; the duplicate-column error is expected.
        let _ = conn.execute(
            "ALTER TABLE requests ADD COLUMN request_json TEXT NOT NULL DEFAULT ''",
            [],
        );
        // Ownership arrived after the first schema, so existing executions are
        // backfilled as `standalone` by the column default — the same meaning
        // `Origin::default()` gives a legacy row on the other backends.
        let _ = conn.execute(
            "ALTER TABLE executions ADD COLUMN origin_kind TEXT NOT NULL DEFAULT 'standalone'",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE executions ADD COLUMN origin_id TEXT NOT NULL DEFAULT ''",
            [],
        );
        // The body moved out of the JSON row after the first schema. Existing
        // rows keep `body_codec = ''`, which reads their base64 body in place;
        // nothing is rewritten until the row is replaced by a new send.
        let _ = conn.execute("ALTER TABLE executions ADD COLUMN body BLOB", []);
        let _ = conn.execute(
            "ALTER TABLE executions ADD COLUMN body_codec TEXT NOT NULL DEFAULT ''",
            [],
        );
        // Only meaningful once both columns exist. A failure (for example a
        // database opened read-only) leaves owner lookup on a table scan rather
        // than taking the store down.
        let _ = conn.execute_batch(CREATE_EXECUTIONS_ORIGIN_INDEX);

        // Capability detection as a fallback, never as a hard error: a failed
        // `CREATE` here just means the history search stays on `LIKE`.
        let fts = ensure_history_fts(&mut conn);

        Ok(Self {
            conn: Mutex::new(conn),
            fts,
        })
    }
}

/// Creates `history_fts` when this build supports it and, in that case, fills it
/// from the already-stored history exactly once. Returns whether the index is
/// usable; any error means "no FTS", which the callers treat as a downgrade.
fn ensure_history_fts(conn: &mut Connection) -> bool {
    if conn.execute_batch(CREATE_HISTORY_FTS).is_err() {
        return false;
    }

    let backfilled = match conn.query_row(
        "SELECT 1 FROM settings WHERE key = ?1",
        params![SETTING_FTS_BACKFILLED],
        |_| Ok(()),
    ) {
        Ok(()) => true,
        Err(rusqlite::Error::QueryReturnedNoRows) => false,
        Err(_) => return false,
    };

    // The marker is the source of truth: present means the index was built from
    // this database before (rows written since then were indexed on insert).
    // Absent means every execution needs indexing, including databases that
    // predate the index. The empty table `CREATE` just made is fine to rebuild.
    if backfilled {
        return true;
    }

    backfill_history_fts(conn).is_ok()
}

fn backfill_history_fts(conn: &mut Connection) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    // A contentless FTS5 table cannot `DELETE` from or `rebuild`, so a fresh
    // backfill is a drop and re-create. Inside the transaction a partially
    // written index is never visible, and the marker commits with the rows.
    rebuild_history_fts(&tx)?;
    tx.execute(
        "INSERT INTO settings (key, value) VALUES (?1, '1')
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![SETTING_FTS_BACKFILLED],
    )?;
    tx.commit()
}

/// Rebuild the contentless `history_fts` from the executions still in the table.
/// It cannot `DELETE` individual rows, so every mutation that removes history —
/// retention, a single-send delete, a clear — drops and re-creates it inside the
/// caller's transaction so the index can never outlive its rows.
pub(super) fn rebuild_history_fts(tx: &rusqlite::Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch("DROP TABLE IF EXISTS history_fts;")?;
    tx.execute_batch(CREATE_HISTORY_FTS)?;
    tx.execute(
        "INSERT INTO history_fts(rowid, url, method, name)
         SELECT e.id, r.url, r.method, r.name
         FROM executions e
         JOIN requests r ON r.id = e.request_id",
        [],
    )?;
    Ok(())
}
