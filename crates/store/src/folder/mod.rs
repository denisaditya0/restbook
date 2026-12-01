//! A Git-friendly workspace on disk: one `collection.json` per collection under
//! `collections/<slug>/`, one file per request under `requests/` beside it,
//! environments under `environments/`, gitignored local state in
//! `restbook.local.json`, and history in the gitignored `.restbook/`.
//!
//! Saves are VCS-stable: keys are sorted, secrets become placeholders (real
//! values stay local), and every write is temp-file plus rename. Editing one
//! request diffs one file rather than the whole collection.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use restbook_core::secrets;
use restbook_core::store::Draft;
use restbook_core::{
    Collection, Environment, Error, HistoryEntry, HistoryFilter, HistoryHit, HistoryStats, Kv,
    Origin, Result, Store,
};

use crate::crypto::Cipher;
use crate::MemoryStore;

mod layout;
mod local;
#[cfg(test)]
mod tests;

use layout::{
    collection_id, has_inline_requests, join_collection, read_requests, slug, write_collection,
    write_gitignore, write_json, write_marker, StoredCollection, COLLECTIONS_DIR, COLLECTION_FILE,
    ENVIRONMENTS_DIR, FORMAT_VERSION, LOCAL_FILE, REQUESTS_DIR,
};
pub use layout::{MARKER_FILE, STATE_DIR};
use local::{default_local_key, read_local, redact_into, restore_from, workspace_key, Local};

pub struct FolderStore {
    root: PathBuf,
    state: PathBuf,
    local: Mutex<Local>,
    /// History is not part of the repository: it holds every response body,
    /// which is exactly the data nobody wants in a shared checkout. The caller
    /// chooses the store (see [`FolderStore::with_history`]); the workspace
    /// only forwards to it.
    history: Arc<dyn Store>,
    /// Seals the values kept in `restbook.local.json`. `None` only when this
    /// build or this machine has no key; the file then stays plain text and the
    /// reason is reported.
    local_cipher: Option<Cipher>,
    /// Seals a tracked secret *in* the tracked file, so a teammate given the key
    /// out of band can read it and a clone without it cannot. `None` keeps the
    /// original behaviour: the value moves to `restbook.local.json`.
    workspace_cipher: Option<Cipher>,
    /// What could not be opened at load time, for the caller to surface.
    warnings: Mutex<Vec<String>>,
    /// Serializes the read-modify-write of `restbook.local.json`.
    local_lock: Mutex<()>,
}

impl FolderStore {
    /// Open (or create) a workspace at `root`, with an in-memory history.
    /// The desktop app uses [`with_history`] instead, since it decides how
    /// history is protected.
    ///
    /// [`with_history`]: FolderStore::with_history
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        Self::with_history(root, Arc::new(MemoryStore::new()))
    }

    /// Open (or create) a workspace at `root`, serving history from `history`.
    /// The local-state key comes from the OS keyring when this build can reach
    /// it, and the shared-value key (if any) from `RESTBOOK_WORKSPACE_KEY`.
    pub fn with_history(root: impl AsRef<Path>, history: Arc<dyn Store>) -> Result<Self> {
        Self::with_keys(root, history, default_local_key(), workspace_key())
    }

    /// Open with explicit keys. The tests and the app's test harness use this so
    /// a run does not depend on a machine's credential store.
    pub fn with_keys(
        root: impl AsRef<Path>,
        history: Arc<dyn Store>,
        local_key: Option<[u8; 32]>,
        workspace_key: Option<[u8; 32]>,
    ) -> Result<Self> {
        let root = root.as_ref().to_path_buf();
        crate::secure::create_dir(&root)?;
        crate::secure::create_dir(&root.join(COLLECTIONS_DIR))?;
        crate::secure::create_dir(&root.join(ENVIRONMENTS_DIR))?;

        let state = root.join(STATE_DIR);
        crate::secure::create_dir(&state)?;

        let local_cipher = local_key.map(Cipher::new);
        let local_path = root.join(LOCAL_FILE);
        let (local, warnings) = read_local(&local_path, local_cipher.as_ref())?;
        for warning in &warnings {
            log::warn!("{warning}");
        }
        if local_cipher.is_none() && local.holds_sensitive_values() {
            log::error!(
                "workspace secrets have no encryption key; {} is stored in plain text",
                LOCAL_FILE
            );
        }

        let store = Self {
            root,
            state,
            local: Mutex::new(local),
            history,
            local_cipher,
            workspace_cipher: workspace_key.map(Cipher::new),
            warnings: Mutex::new(warnings),
            local_lock: Mutex::new(()),
        };
        // Before the marker names the new layout, so a migration that fails
        // leaves the workspace marked the way it was found.
        store.migrate_layout()?;
        write_marker(store.root(), FORMAT_VERSION)?;
        write_gitignore(store.root())?;
        Ok(store)
    }

    /// Values that could not be opened when this workspace was loaded, named so
    /// a caller can report them. Nothing here is ever overwritten: the ciphertext
    /// is written back verbatim.
    pub fn local_warnings(&self) -> Vec<String> {
        self.warnings
            .lock()
            .map(|warnings| warnings.clone())
            .unwrap_or_default()
    }

    /// The directory that holds the workspace.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Where collections are read from and written to.
    pub fn collections_dir(&self) -> PathBuf {
        self.root.join(COLLECTIONS_DIR)
    }

    /// Whether `dir` (or any ancestor up to the filesystem root) is a
    /// workspace. This is what makes "open this folder" work from a nested
    /// directory, the way `.git` does.
    pub fn find_root(start: impl AsRef<Path>) -> Option<PathBuf> {
        let start = start.as_ref();
        let mut dir = if start.is_file() {
            start.parent()?.to_path_buf()
        } else {
            start.to_path_buf()
        };
        loop {
            if dir.join(MARKER_FILE).is_file() {
                return Some(dir);
            }
            if !dir.pop() {
                return None;
            }
        }
    }

    fn collection_dir(&self, collection: &Collection) -> PathBuf {
        self.collections_dir()
            .join(slug(&collection.name, &collection.id))
    }

    /// The slug a collection already has on disk, if it has one.
    ///
    /// A rename must not lose the directory, so the directory is found by the
    /// id recorded inside each `collection.json` rather than by re-deriving the
    /// slug from the name. Deriving it would orphan the old directory whenever
    /// a name changed, and two renames would leave two directories.
    fn existing_collection_dir(&self, id: &str) -> Result<Option<PathBuf>> {
        for dir in self.collection_dirs()? {
            if collection_id(&dir.join(COLLECTION_FILE)).as_deref() == Some(id) {
                return Ok(Some(dir));
            }
        }
        Ok(None)
    }

    fn collection_dirs(&self) -> Result<Vec<PathBuf>> {
        let dir = self.collections_dir();
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let mut dirs: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.path().is_dir())
            .map(|entry| entry.path())
            .collect();
        dirs.sort();
        Ok(dirs)
    }

    fn environment_path(&self, name: &str) -> PathBuf {
        self.root
            .join(ENVIRONMENTS_DIR)
            .join(format!("{}.json", slug(name, name)))
    }

    fn edit_local<T>(&self, edit: impl FnOnce(&mut Local) -> T) -> Result<T> {
        let _guard = self
            .local_lock
            .lock()
            .map_err(|_| Error::Store("local workspace lock poisoned".to_owned()))?;
        let mut local = self
            .local
            .lock()
            .map_err(|_| Error::Store("local workspace lock poisoned".to_owned()))?;
        let outcome = edit(&mut local);
        local.normalize();
        self.write_local(&local)?;
        Ok(outcome)
    }

    /// Serialize the local state, sealing it when a key is available, and write
    /// it atomically. Called with `local_lock` held.
    fn write_local(&self, local: &Local) -> Result<()> {
        if self.local_cipher.is_none() && local.holds_sensitive_values() {
            log::error!(
                "workspace secrets have no encryption key; {} is written in plain text",
                LOCAL_FILE
            );
        }
        let file = local.to_file(self.local_cipher.as_ref())?;
        write_json(&self.root.join(LOCAL_FILE), &file, true)
    }

    /// Rewrite a workspace that kept its requests inside `collection.json` into
    /// the one-file-per-request layout. Idempotent: a collection with no inline
    /// request is left untouched, so an interrupted migration is finished by the
    /// next open.
    fn migrate_layout(&self) -> Result<()> {
        for dir in self.collection_dirs()? {
            let path = dir.join(COLLECTION_FILE);
            let Ok(bytes) = fs::read(&path) else { continue };
            if !has_inline_requests(&bytes) {
                continue;
            }
            let Ok(collection) = serde_json::from_slice::<Collection>(&bytes) else {
                // A hand edit gone wrong is named and skipped, exactly as the
                // read path does, rather than taking the workspace down.
                log::warn!("leaving unreadable collection {} alone", path.display());
                continue;
            };
            log::info!("rewriting {} with one file per request", collection.name);
            write_collection(&dir, &collection)?;
        }
        Ok(())
    }
}

impl Store for FolderStore {
    fn append_history(&self, entry: &HistoryEntry) -> Result<i64> {
        self.history.append_history(entry)
    }

    fn search_history_page(
        &self,
        query: &str,
        filter: &HistoryFilter,
        limit: u32,
        after: Option<restbook_core::HistoryCursor>,
    ) -> Result<Vec<HistoryHit>> {
        self.history
            .search_history_page(query, filter, limit, after)
    }

    fn get_history(&self, id: i64) -> Result<Option<HistoryEntry>> {
        self.history.get_history(id)
    }

    fn history_stats(&self) -> Result<HistoryStats> {
        self.history.history_stats()
    }

    fn trim_history(&self, keep: u32) -> Result<u64> {
        self.history.trim_history(keep)
    }

    fn trim_history_older_than(
        &self,
        cutoff: restbook_core::chrono::DateTime<restbook_core::chrono::Utc>,
    ) -> Result<u64> {
        self.history.trim_history_older_than(cutoff)
    }

    fn history_retention(
        &self,
        keep: u32,
        cutoff: Option<restbook_core::chrono::DateTime<restbook_core::chrono::Utc>>,
    ) -> Result<u64> {
        self.history.history_retention(keep, cutoff)
    }

    fn delete_history(&self, id: i64) -> Result<bool> {
        self.history.delete_history(id)
    }

    fn clear_history(&self) -> Result<u64> {
        self.history.clear_history()
    }

    fn delete_history_for_origin(&self, origin: &Origin) -> Result<u64> {
        self.history.delete_history_for_origin(origin)
    }

    fn history_for_origin(
        &self,
        origin: &Origin,
        filter: &HistoryFilter,
        limit: u32,
    ) -> Result<Option<Vec<HistoryHit>>> {
        self.history.history_for_origin(origin, filter, limit)
    }

    fn reassign_history_origin(&self, from: &Origin, to: &Origin) -> Result<u64> {
        self.history.reassign_history_origin(from, to)
    }

    fn collections(&self) -> Result<Vec<Collection>> {
        let mut collections = Vec::new();
        for dir in self.collection_dirs()? {
            let path = dir.join(COLLECTION_FILE);
            // A missing file is a directory that is not a collection (a stray
            // folder a user made); a parse failure is a hand-edit gone wrong.
            // Neither should take the whole workspace down, so both are named
            // and skipped rather than propagated.
            let Ok(bytes) = fs::read(&path) else { continue };
            let parsed = if has_inline_requests(&bytes) {
                // The layout before one file per request. It is migrated on the
                // next open, and readable until then.
                serde_json::from_slice::<Collection>(&bytes).map_err(|error| error.to_string())
            } else {
                match serde_json::from_slice::<StoredCollection>(&bytes) {
                    Ok(stored) => match read_requests(&dir.join(REQUESTS_DIR)) {
                        Ok(mut requests) => Ok(join_collection(stored, &mut requests)),
                        Err(error) => Err(format!("requests/ cannot be read: {error}")),
                    },
                    Err(error) => Err(error.to_string()),
                }
            };
            let mut collection = match parsed {
                Ok(collection) => collection,
                Err(error) => {
                    log::warn!("skipping unreadable collection {}: {error}", path.display());
                    continue;
                }
            };
            // A tracked file holds placeholders where a credential was; splice
            // this machine's real values back before the collection leaves the
            // store.
            let local = self
                .local
                .lock()
                .map_err(|_| Error::Store("local workspace lock poisoned".to_owned()))?;
            secrets::visit_collection_secrets(&mut collection, &mut |slot| {
                restore_from(slot, &local.secrets, self.workspace_cipher.as_ref())
            });
            collections.push(collection);
        }
        // Directory order is the on-disk order, which the filesystem does not
        // promise to keep stable; the name is what a human expects.
        collections.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(collections)
    }

    fn save_collection(&self, collection: &Collection) -> Result<()> {
        // A rename moves the directory so the layout keeps matching the names
        // a person reads in a file browser, and the id inside the file is what
        // makes that safe to do.
        let dir = match self.existing_collection_dir(&collection.id)? {
            Some(existing) => {
                let wanted = self.collection_dir(collection);
                if existing != wanted {
                    crate::secure::create_dir(&wanted)?;
                    fs::rename(&existing, &wanted)?;
                }
                wanted
            }
            None => {
                let wanted = self.collection_dir(collection);
                crate::secure::create_dir(&wanted)?;
                wanted
            }
        };
        // A tracked file is read by everyone who clones the workspace, so the
        // credential is taken out and the placeholder is left in its place. The
        // real value goes to `restbook.local.json`, which `.gitignore` excludes.
        let mut redacted = collection.clone();
        let _guard = self
            .local_lock
            .lock()
            .map_err(|_| Error::Store("local workspace lock poisoned".to_owned()))?;
        {
            let mut local = self
                .local
                .lock()
                .map_err(|_| Error::Store("local workspace lock poisoned".to_owned()))?;
            secrets::visit_collection_secrets(&mut redacted, &mut |slot| {
                redact_into(slot, &mut local.secrets, self.workspace_cipher.as_ref())
            });
            local.normalize();
            self.write_local(&local)?;
        }
        write_collection(&dir, &redacted)
    }

    fn delete_collection(&self, id: &str) -> Result<()> {
        if let Some(dir) = self.existing_collection_dir(id)? {
            // Remove the whole directory: it exists only for this collection.
            match fs::remove_dir_all(&dir) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    fn environments(&self) -> Result<Vec<Environment>> {
        let dir = self.root.join(ENVIRONMENTS_DIR);
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };

        let mut environments = Vec::new();
        for entry in entries.filter_map(|entry| entry.ok()) {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            // A read failure is the workspace's problem (permissions, a
            // vanished file) and is reported; a *parse* failure is one
            // hand-edited file's problem and is skipped, so one bad environment
            // does not hide all the others.
            let bytes = fs::read(&path)?;
            match serde_json::from_slice::<Environment>(&bytes) {
                Ok(mut environment) => {
                    let local = self
                        .local
                        .lock()
                        .map_err(|_| Error::Store("local workspace lock poisoned".to_owned()))?;
                    secrets::visit_environment_secrets(&mut environment, &mut |slot| {
                        restore_from(slot, &local.secrets, self.workspace_cipher.as_ref())
                    });
                    environments.push(environment);
                }
                Err(error) => log::warn!(
                    "skipping unreadable environment {}: {error}",
                    path.display()
                ),
            }
        }
        environments.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(environments)
    }

    fn save_environment(&self, environment: &Environment) -> Result<()> {
        // An environment is keyed by name (`{{var}}` resolves against it), so a
        // rename is a delete plus an add and needs no id lookup. The stale file
        // is removed by matching the `name` *inside* each file, not the
        // filename, for the same reason collections use ids.
        let wanted = self.environment_path(&environment.name);
        for existing in self.environment_files()? {
            if existing == wanted {
                continue;
            }
            let Ok(bytes) = fs::read(&existing) else {
                continue;
            };
            let Ok(stored) = serde_json::from_slice::<Environment>(&bytes) else {
                continue;
            };
            if stored.name == environment.name {
                let _ = fs::remove_file(&existing);
            }
        }
        crate::secure::create_dir(&self.root.join(ENVIRONMENTS_DIR))?;
        // Same rule as a collection: the tracked file keeps the row, so
        // `{{TOKEN}}` still resolves and the variable list still diffs, but a
        // `secret` row ships as a placeholder and the value stays local.
        let mut redacted = environment.clone();
        let _guard = self
            .local_lock
            .lock()
            .map_err(|_| Error::Store("local workspace lock poisoned".to_owned()))?;
        {
            let mut local = self
                .local
                .lock()
                .map_err(|_| Error::Store("local workspace lock poisoned".to_owned()))?;
            secrets::visit_environment_secrets(&mut redacted, &mut |slot| {
                redact_into(slot, &mut local.secrets, self.workspace_cipher.as_ref())
            });
            local.normalize();
            self.write_local(&local)?;
        }
        write_json(&wanted, &redacted, false)
    }

    fn delete_environment(&self, name: &str) -> Result<()> {
        for existing in self.environment_files()? {
            let Ok(bytes) = fs::read(&existing) else {
                continue;
            };
            let Ok(stored) = serde_json::from_slice::<Environment>(&bytes) else {
                continue;
            };
            if stored.name == name {
                match fs::remove_file(&existing) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error.into()),
                }
            }
        }
        Ok(())
    }

    fn active_environment(&self) -> Result<Option<String>> {
        let local = self
            .local
            .lock()
            .map_err(|_| Error::Store("local workspace lock poisoned".to_owned()))?;
        Ok(local.active_environment.clone())
    }

    fn set_active_environment(&self, name: Option<&str>) -> Result<()> {
        self.edit_local(|local| {
            local.active_environment = name.map(str::to_owned);
        })
    }

    fn globals(&self) -> Result<Vec<Kv>> {
        let local = self
            .local
            .lock()
            .map_err(|_| Error::Store("local workspace lock poisoned".to_owned()))?;
        Ok(local.globals.clone())
    }

    fn save_globals(&self, vars: &[Kv]) -> Result<()> {
        self.edit_local(|local| local.globals = vars.to_vec())
    }

    fn drafts(&self) -> Result<Vec<Draft>> {
        let mut drafts = self
            .local
            .lock()
            .map_err(|_| Error::Store("local workspace lock poisoned".to_owned()))?
            .drafts
            .clone();
        drafts.sort_by_key(|draft| std::cmp::Reverse(draft.updated_at));
        Ok(drafts)
    }

    fn save_draft(&self, draft: &Draft) -> Result<i64> {
        self.edit_local(|local| {
            let mut stored = draft.clone();
            if stored.id == 0 {
                stored.id = local.drafts.iter().map(|draft| draft.id).max().unwrap_or(0) + 1;
            }
            let id = stored.id;
            match local.drafts.iter_mut().find(|existing| existing.id == id) {
                Some(existing) => *existing = stored,
                None => local.drafts.push(stored),
            }
            id
        })
    }

    fn delete_draft(&self, id: i64) -> Result<()> {
        self.edit_local(|local| local.drafts.retain(|draft| draft.id != id))
    }
}

impl FolderStore {
    fn environment_files(&self) -> Result<Vec<PathBuf>> {
        let dir = self.root.join(ENVIRONMENTS_DIR);
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let mut files: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
            .collect();
        files.sort();
        Ok(files)
    }

    /// The gitignored state directory, for a caller that wants to show it.
    pub fn state_dir(&self) -> &Path {
        &self.state
    }
}
