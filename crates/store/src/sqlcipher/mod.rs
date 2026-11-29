//! Encrypted history store (SQLCipher), enabled with `--features sqlcipher`.
//!
//! The master key is generated once (256 random bits) and stored in the OS
//! credential store (Windows Credential Manager, macOS Keychain, or Secret
//! Service). The database is unreadable without it, and no copy of the key is
//! kept on disk.

use std::path::Path;
use std::sync::Mutex;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use rand::RngCore;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use restbook_core::store::{trim_target, Draft};
use restbook_core::{
    Body, Collection, Environment, Error, HistoryEntry, HistoryFilter, HistoryHit, HistoryStats,
    Kv, Method, Origin, RedirectHop, RequestDef, ResponseRecord, Result, Store,
};

mod collections;
mod drafts;
mod history;
mod schema;

#[cfg(test)]
mod tests;

const SERVICE: &str = "restbook";
const ACCOUNT: &str = "master-key";

pub struct SqlcipherStore {
    conn: Mutex<Connection>,
    /// `true` only when `history_fts` exists and was usable at open time. When
    /// it is `false` the store keeps the original `LIKE` scan everywhere, so a
    /// SQLCipher build without FTS5/trigram behaves exactly as before.
    fts: bool,
}

impl SqlcipherStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with_key(path, &load_or_create_key()?)
    }
}

impl Store for SqlcipherStore {
    fn append_history(&self, entry: &HistoryEntry) -> Result<i64> {
        history::append_history(self, entry)
    }

    fn search_history(
        &self,
        query: &str,
        filter: &HistoryFilter,
        limit: u32,
    ) -> Result<Vec<HistoryHit>> {
        history::search_history(self, query, filter, limit)
    }

    fn get_history(&self, id: i64) -> Result<Option<HistoryEntry>> {
        history::get_history(self, id)
    }

    fn history_stats(&self) -> Result<HistoryStats> {
        history::history_stats(self)
    }

    fn history_for_origin(
        &self,
        origin: &Origin,
        filter: &HistoryFilter,
        limit: u32,
    ) -> Result<Option<Vec<HistoryHit>>> {
        history::history_for_origin(self, origin, filter, limit)
    }

    fn reassign_history_origin(&self, from: &Origin, to: &Origin) -> Result<u64> {
        history::reassign_history_origin(self, from, to)
    }

    fn trim_history(&self, keep: u32) -> Result<u64> {
        history::trim_history(self, keep)
    }

    fn delete_history(&self, id: i64) -> Result<bool> {
        history::delete_history(self, id)
    }

    fn clear_history(&self) -> Result<u64> {
        history::clear_history(self)
    }

    fn delete_history_for_origin(&self, origin: &Origin) -> Result<u64> {
        history::delete_history_for_origin(self, origin)
    }

    fn collections(&self) -> Result<Vec<Collection>> {
        collections::collections(self)
    }

    fn save_collection(&self, collection: &Collection) -> Result<()> {
        collections::save_collection(self, collection)
    }

    fn delete_collection(&self, id: &str) -> Result<()> {
        collections::delete_collection(self, id)
    }

    fn environments(&self) -> Result<Vec<Environment>> {
        collections::environments(self)
    }

    fn save_environment(&self, environment: &Environment) -> Result<()> {
        collections::save_environment(self, environment)
    }

    fn delete_environment(&self, name: &str) -> Result<()> {
        collections::delete_environment(self, name)
    }

    fn active_environment(&self) -> Result<Option<String>> {
        collections::active_environment(self)
    }

    fn set_active_environment(&self, name: Option<&str>) -> Result<()> {
        collections::set_active_environment(self, name)
    }

    fn globals(&self) -> Result<Vec<Kv>> {
        collections::globals(self)
    }

    fn save_globals(&self, vars: &[Kv]) -> Result<()> {
        collections::save_globals(self, vars)
    }

    fn drafts(&self) -> Result<Vec<Draft>> {
        drafts::drafts(self)
    }

    fn save_draft(&self, draft: &Draft) -> Result<i64> {
        drafts::save_draft(self, draft)
    }

    fn delete_draft(&self, id: i64) -> Result<()> {
        drafts::delete_draft(self, id)
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
fn db_error(error: rusqlite::Error) -> Error {
    Error::Store(error.to_string())
}
fn load_or_create_key() -> Result<[u8; 32]> {
    let entry = keyring::Entry::new(SERVICE, ACCOUNT)
        .map_err(|error| Error::Store(format!("keyring: {error}")))?;

    match entry.get_password() {
        Ok(encoded) => decode_key(&encoded),
        Err(keyring::Error::NoEntry) => {
            let mut key = [0u8; 32];
            rand::thread_rng().fill_bytes(&mut key);
            let encoded: String = key.iter().map(|byte| format!("{byte:02x}")).collect();
            entry
                .set_password(&encoded)
                .map_err(|error| Error::Store(format!("keyring: {error}")))?;
            Ok(key)
        }
        Err(error) => Err(Error::Store(format!("keyring: {error}"))),
    }
}

fn decode_key(encoded: &str) -> Result<[u8; 32]> {
    let bytes = encoded.trim().as_bytes();
    if bytes.len() != 64 {
        return Err(Error::Store(
            "stored master key has an unexpected length".to_owned(),
        ));
    }

    let mut key = [0u8; 32];
    for (index, byte) in key.iter_mut().enumerate() {
        let pair = std::str::from_utf8(&bytes[index * 2..index * 2 + 2])
            .map_err(|_| Error::Store("stored master key is not hex".to_owned()))?;
        *byte = u8::from_str_radix(pair, 16)
            .map_err(|_| Error::Store("stored master key is not hex".to_owned()))?;
    }
    Ok(key)
}
