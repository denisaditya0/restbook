//! Collections, environments, and globals, plus the active environment.

use rusqlite::params;

use super::*;

/// `settings` keys for the small scalars that do not deserve their own table.
const SETTING_ACTIVE_ENVIRONMENT: &str = "active_environment";
const SETTING_GLOBALS: &str = "globals";

pub(super) fn collections(store: &SqlcipherStore) -> Result<Vec<Collection>> {
    let conn = store
        .conn
        .lock()
        .map_err(|_| Error::Store("history lock poisoned".to_owned()))?;

    let mut statement = conn
        .prepare("SELECT json FROM collections ORDER BY name")
        .map_err(db_error)?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(db_error)?;

    let mut collections = Vec::new();
    for row in rows {
        let json = row.map_err(db_error)?;
        collections.push(
            serde_json::from_str(&json)
                .map_err(|error| Error::Store(format!("stored collection: {error}")))?,
        );
    }
    Ok(collections)
}

pub(super) fn save_collection(store: &SqlcipherStore, collection: &Collection) -> Result<()> {
    let conn = store
        .conn
        .lock()
        .map_err(|_| Error::Store("history lock poisoned".to_owned()))?;

    conn.execute(
        "INSERT INTO collections (id, name, json, updated_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(id) DO UPDATE SET
             name       = excluded.name,
             json       = excluded.json,
             updated_at = excluded.updated_at",
        params![
            collection.id,
            collection.name,
            serde_json::to_string(collection)?,
            now_ms(),
        ],
    )
    .map_err(db_error)?;
    Ok(())
}

pub(super) fn delete_collection(store: &SqlcipherStore, id: &str) -> Result<()> {
    let conn = store
        .conn
        .lock()
        .map_err(|_| Error::Store("history lock poisoned".to_owned()))?;
    conn.execute("DELETE FROM collections WHERE id = ?1", params![id])
        .map_err(db_error)?;
    Ok(())
}

pub(super) fn environments(store: &SqlcipherStore) -> Result<Vec<Environment>> {
    let conn = store
        .conn
        .lock()
        .map_err(|_| Error::Store("history lock poisoned".to_owned()))?;

    let mut statement = conn
        .prepare("SELECT json FROM environments ORDER BY name")
        .map_err(db_error)?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(db_error)?;

    let mut environments = Vec::new();
    for row in rows {
        let json = row.map_err(db_error)?;
        environments.push(
            serde_json::from_str(&json)
                .map_err(|error| Error::Store(format!("stored environment: {error}")))?,
        );
    }
    Ok(environments)
}

pub(super) fn save_environment(store: &SqlcipherStore, environment: &Environment) -> Result<()> {
    let conn = store
        .conn
        .lock()
        .map_err(|_| Error::Store("history lock poisoned".to_owned()))?;

    conn.execute(
        "INSERT INTO environments (name, json, updated_at)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(name) DO UPDATE SET
             json       = excluded.json,
             updated_at = excluded.updated_at",
        params![
            environment.name,
            serde_json::to_string(environment)?,
            now_ms(),
        ],
    )
    .map_err(db_error)?;
    Ok(())
}

pub(super) fn delete_environment(store: &SqlcipherStore, name: &str) -> Result<()> {
    let conn = store
        .conn
        .lock()
        .map_err(|_| Error::Store("history lock poisoned".to_owned()))?;
    conn.execute("DELETE FROM environments WHERE name = ?1", params![name])
        .map_err(db_error)?;
    Ok(())
}

pub(super) fn active_environment(store: &SqlcipherStore) -> Result<Option<String>> {
    let conn = store
        .conn
        .lock()
        .map_err(|_| Error::Store("history lock poisoned".to_owned()))?;

    match conn.query_row(
        "SELECT value FROM settings WHERE key = ?1",
        params![SETTING_ACTIVE_ENVIRONMENT],
        |row| row.get::<_, String>(0),
    ) {
        Ok(value) => Ok(Some(value)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(error) => Err(db_error(error)),
    }
}

pub(super) fn set_active_environment(store: &SqlcipherStore, name: Option<&str>) -> Result<()> {
    let conn = store
        .conn
        .lock()
        .map_err(|_| Error::Store("history lock poisoned".to_owned()))?;

    match name {
        Some(name) => {
            conn.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![SETTING_ACTIVE_ENVIRONMENT, name],
            )
            .map_err(db_error)?;
        }
        None => {
            conn.execute(
                "DELETE FROM settings WHERE key = ?1",
                params![SETTING_ACTIVE_ENVIRONMENT],
            )
            .map_err(db_error)?;
        }
    }
    Ok(())
}

pub(super) fn globals(store: &SqlcipherStore) -> Result<Vec<Kv>> {
    let conn = store
        .conn
        .lock()
        .map_err(|_| Error::Store("history lock poisoned".to_owned()))?;

    let json = match conn.query_row(
        "SELECT value FROM settings WHERE key = ?1",
        params![SETTING_GLOBALS],
        |row| row.get::<_, String>(0),
    ) {
        Ok(json) => json,
        Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(Vec::new()),
        Err(error) => return Err(db_error(error)),
    };

    serde_json::from_str(&json).map_err(|error| Error::Store(format!("stored globals: {error}")))
}

pub(super) fn save_globals(store: &SqlcipherStore, vars: &[Kv]) -> Result<()> {
    let conn = store
        .conn
        .lock()
        .map_err(|_| Error::Store("history lock poisoned".to_owned()))?;

    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![SETTING_GLOBALS, serde_json::to_string(vars)?],
    )
    .map_err(db_error)?;
    Ok(())
}
