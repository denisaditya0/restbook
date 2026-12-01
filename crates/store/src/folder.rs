//! A Git-friendly workspace on disk: one `collection.json` per collection under
//! `collections/<slug>/`, one file per request under `requests/` beside it,
//! environments under `environments/`, gitignored local state in
//! `restbook.local.json`, and history in the gitignored `.restbook/`.
//!
//! Saves are VCS-stable: keys are sorted, secrets become placeholders (real
//! values stay local), and every write is temp-file plus rename. Editing one
//! request diffs one file rather than the whole collection.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use restbook_core::secrets::{self, SecretSlot, REDACTED};
use restbook_core::store::Draft;
use restbook_core::{
    Auth, Collection, CollectionItem, Environment, Error, Folder, HistoryEntry, HistoryFilter,
    HistoryHit, HistoryStats, Kv, Origin, Result, SavedRequest, Store,
};
use serde::{Deserialize, Serialize};

use crate::crypto::{self, Cipher};
use crate::MemoryStore;

/// The marker file at a workspace root. Its presence is what makes a directory
/// a workspace rather than just a directory.
pub const MARKER_FILE: &str = "restbook.json";

/// Where collections and environments live, relative to the root.
const COLLECTIONS_DIR: &str = "collections";
const ENVIRONMENTS_DIR: &str = "environments";

/// One file per request, inside a collection's directory.
const REQUESTS_DIR: &str = "requests";

/// Local-only state, expected to be gitignored.
const LOCAL_FILE: &str = "restbook.local.json";

/// The per-workspace, gitignored state directory. Public because whoever opens
/// the workspace scopes its history to this directory.
pub const STATE_DIR: &str = ".restbook";

/// The file name every collection is stored under, inside its own directory. It
/// holds the collection's settings and the item tree; a request's definition
/// lives in `requests/`, so editing one request rewrites one file.
const COLLECTION_FILE: &str = "collection.json";

/// 2 is one file per request; 1 kept the request inside `collection.json`. The
/// marker names it so a build that only understands 1 can refuse the layout,
/// and a collection still in the older shape is migrated when it is opened.
const FORMAT_VERSION: u32 = 2;

/// The tracked view of a collection: its settings and its item tree, with every
/// request reduced to an id. The [`SavedRequest`] itself lives in `requests/`,
/// so an edit diffs one file instead of the whole collection.
#[derive(Debug, Serialize, Deserialize)]
struct StoredCollection {
    id: String,
    name: String,
    #[serde(default)]
    variables: Vec<Kv>,
    #[serde(default)]
    auth: Auth,
    #[serde(default)]
    headers: Vec<Kv>,
    #[serde(default)]
    items: Vec<StoredItem>,
}

/// An entry in a collection's tree, tagged the way [`CollectionItem`] is so the
/// tree reads the same across the two layouts and a folder entry diffs to
/// nothing when a collection is migrated.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum StoredItem {
    Folder(StoredFolder),
    Request(StoredRequest),
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredFolder {
    id: String,
    name: String,
    #[serde(default)]
    items: Vec<StoredItem>,
}

/// A request's place in the tree. Only the id: the [`SavedRequest`] itself is a
/// file under `requests/`, and it is found by this id rather than by its file
/// name, so renaming a request moves a file and edits nothing else.
#[derive(Debug, Serialize, Deserialize)]
struct StoredRequest {
    id: String,
}

/// The gitignored half of a workspace: things that are true for *this* machine
/// or *this* person, not for everyone who clones it.
///
/// Every value in it is sensitive, so it is sealed on disk under the machine
/// key. This type is the decrypted, in-memory view; [`LocalFile`] is the wire
/// shape. A value the current key cannot open stays sealed here rather than
/// being replaced by an empty one.
#[derive(Debug, Default)]
struct Local {
    active_environment: Option<String>,
    globals: Vec<Kv>,
    drafts: Vec<Draft>,
    /// Values behind secrets in tracked files: a tracked file keeps the row (so
    /// `{{TOKEN}}` still resolves and the shape is diffable) but writes a
    /// placeholder, and the real value lives here and is spliced back in when
    /// the file is read. Keys are `"<kind>:<owner>:<row>"`, e.g.
    /// `env:dev:TOKEN`. See `secret_key`.
    secrets: BTreeMap<String, String>,
    /// Secret rows that could not be opened with the current key. Their
    /// ciphertext is written back unchanged, so a save cannot destroy a value
    /// another machine can still read.
    sealed_secrets: BTreeMap<String, String>,
    /// Global rows whose value is a ciphertext this key cannot open. The value
    /// stays in `globals` as an envelope and is not re-sealed on write.
    sealed_globals: BTreeSet<String>,
    /// The drafts blob as read, kept when it cannot be opened.
    drafts_enc: Option<String>,
    drafts_locked: bool,
}

/// The JSON shape of `restbook.local.json`. The plaintext fields are what an
/// older build wrote and what a build without a key still writes; a sealed
/// field is what this build writes, and the two are never written together for
/// the same value.
#[derive(Debug, Default, Serialize, Deserialize)]
struct LocalFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    active_environment: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    globals: Vec<Kv>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    drafts: Vec<Draft>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    secrets: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    drafts_enc: Option<String>,
}

impl Local {
    /// Sort the variable rows by key so a re-save is byte-identical. Only the
    /// order changes; duplicates are left alone, because the resolve rules
    /// already decide which one wins and reordering must not change that.
    fn normalize(&mut self) {
        self.globals.sort_by(|a, b| a.key.cmp(&b.key));
    }

    /// Decode the on-disk file. Values that are not envelopes are from a build
    /// before this one and are taken as plain text; they are sealed again on the
    /// next write. Every value that cannot be opened is named in the returned
    /// warnings and kept verbatim.
    fn open(file: LocalFile, cipher: Option<&Cipher>) -> (Self, Vec<String>) {
        let mut warnings = Vec::new();
        let mut local = Local {
            active_environment: file.active_environment,
            ..Self::default()
        };

        for (key, value) in file.secrets {
            if value.is_empty() || !crypto::is_envelope(&value) {
                local.secrets.insert(key, value);
                continue;
            }
            match cipher.and_then(|cipher| cipher.open(&value, &crypto::local_secret_aad(&key))) {
                Some(plain) => {
                    local.secrets.insert(key, plain);
                }
                None => {
                    warnings.push(format!("local secret `{key}` could not be decrypted"));
                    local.sealed_secrets.insert(key, value);
                }
            }
        }

        for mut kv in file.globals {
            if crypto::is_envelope(&kv.value) {
                match cipher
                    .and_then(|cipher| cipher.open(&kv.value, &crypto::local_global_aad(&kv.key)))
                {
                    Some(plain) => kv.value = plain,
                    None => {
                        warnings.push(format!(
                            "local variable `{}` could not be decrypted",
                            kv.key
                        ));
                        local.sealed_globals.insert(kv.key.clone());
                    }
                }
            }
            local.globals.push(kv);
        }

        match file.drafts_enc {
            Some(envelope) => match cipher
                .and_then(|cipher| cipher.open(&envelope, crypto::LOCAL_DRAFTS_AAD))
                .and_then(|json| serde_json::from_str::<Vec<Draft>>(&json).ok())
            {
                Some(drafts) => local.drafts = drafts,
                None => {
                    warnings.push("local drafts could not be decrypted".to_owned());
                    local.drafts_enc = Some(envelope);
                    local.drafts_locked = true;
                }
            },
            None => local.drafts = file.drafts,
        }

        (local, warnings)
    }

    /// Encode for disk. With a key, every value is sealed and drafts are one
    /// sealed blob; without one, values are written in the clear because there
    /// is nowhere else to put them, and the caller reports that.
    fn to_file(&self, cipher: Option<&Cipher>) -> Result<LocalFile> {
        let mut file = LocalFile {
            active_environment: self.active_environment.clone(),
            ..LocalFile::default()
        };

        for (key, value) in &self.secrets {
            let stored = match cipher {
                Some(cipher) if !value.is_empty() => {
                    cipher.seal(value, &crypto::local_secret_aad(key))?
                }
                _ => value.clone(),
            };
            file.secrets.insert(key.clone(), stored);
        }
        for (key, value) in &self.sealed_secrets {
            file.secrets.insert(key.clone(), value.clone());
        }

        for kv in &self.globals {
            let mut row = kv.clone();
            if let Some(cipher) = cipher {
                if !row.value.is_empty() && !self.sealed_globals.contains(&row.key) {
                    row.value = cipher.seal(&row.value, &crypto::local_global_aad(&row.key))?;
                }
            }
            file.globals.push(row);
        }

        if self.drafts_locked {
            file.drafts_enc = self.drafts_enc.clone();
        } else if let Some(cipher) = cipher {
            let json = serde_json::to_string(&self.drafts)?;
            file.drafts_enc = Some(cipher.seal(&json, crypto::LOCAL_DRAFTS_AAD)?);
        } else {
            file.drafts = self.drafts.clone();
        }

        Ok(file)
    }

    /// Whether anything in this file would be readable if written without a key.
    fn holds_sensitive_values(&self) -> bool {
        self.secrets.values().any(|value| !value.is_empty())
            || !self.sealed_secrets.is_empty()
            || self.globals.iter().any(|kv| !kv.value.is_empty())
            || !self.drafts.is_empty()
            || self.drafts_locked
    }
}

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

/// Whether a collection file still keeps any request inline, which is the layout
/// before one file per request. This is decided on the shape of the file rather
/// than on a version number, so a workspace that lost its marker, or a collection
/// copied in from an old checkout, is still recognized and migrated.
fn has_inline_requests(bytes: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return false;
    };
    value
        .get("items")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|items| items.iter().any(inline_request))
}

fn inline_request(value: &serde_json::Value) -> bool {
    match value.get("type").and_then(serde_json::Value::as_str) {
        Some("request") => value.get("request").is_some(),
        Some("folder") => value
            .get("items")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|items| items.iter().any(inline_request)),
        _ => false,
    }
}

/// Write one collection: the settings and the tree into `collection.json`, each
/// request into its own file, and then remove the files of requests that are no
/// longer in the tree.
///
/// The tree is written last, so a crash leaves it naming files that exist rather
/// than missing ones. A request is found again by the id inside it, not by its
/// file name, so renaming one moves its file and edits nothing else.
fn write_collection(dir: &Path, collection: &Collection) -> Result<()> {
    let (stored, requests) = split_collection(collection);
    let requests_dir = dir.join(REQUESTS_DIR);
    let mut written = BTreeSet::new();
    for request in &requests {
        let path = requests_dir.join(format!("{}.json", slug(&request.name, &request.id)));
        write_json_unless_changed(&path, request, false)?;
        written.insert(path);
    }
    write_json_unless_changed(&dir.join(COLLECTION_FILE), &stored, false)?;
    prune_requests(&requests_dir, &written)
}

/// Remove request files the tree no longer names, which is how a deleted or
/// renamed request leaves no stale file behind.
///
/// A file this build cannot parse is kept and named: it may be a hand edit, and
/// a save must never be what destroys one.
fn prune_requests(dir: &Path, written: &BTreeSet<PathBuf>) -> Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for path in entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
    {
        if written.contains(&path) || path.extension().and_then(|ext| ext.to_str()) != Some("json")
        {
            continue;
        }
        let readable = fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<SavedRequest>(&bytes).ok());
        match readable {
            Some(_) => {
                if let Err(error) = fs::remove_file(&path) {
                    log::warn!("could not remove {}: {error}", path.display());
                }
            }
            None => log::warn!(
                "leaving {} alone; this build cannot read it",
                path.display()
            ),
        }
    }
    Ok(())
}

/// Every request file under `dir`, grouped by id and in path order, so a tree
/// that names the same id twice still gets a definition for each entry.
fn read_requests(dir: &Path) -> Result<BTreeMap<String, VecDeque<SavedRequest>>> {
    let mut by_id: BTreeMap<String, VecDeque<SavedRequest>> = BTreeMap::new();
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(by_id),
        Err(error) => return Err(error.into()),
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .collect();
    paths.sort();
    for path in paths {
        let Ok(bytes) = fs::read(&path) else { continue };
        match serde_json::from_slice::<SavedRequest>(&bytes) {
            Ok(request) => by_id
                .entry(request.id.clone())
                .or_default()
                .push_back(request),
            Err(error) => log::warn!(
                "ignoring unreadable request file {}: {error}",
                path.display()
            ),
        }
    }
    Ok(by_id)
}

/// The id inside a `collection.json`, whichever layout wrote it. This is what a
/// rename matches on, so it has to read a file the migration has not reached yet.
fn collection_id(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    if let Ok(stored) = serde_json::from_slice::<StoredCollection>(&bytes) {
        return Some(stored.id);
    }
    serde_json::from_slice::<Collection>(&bytes)
        .ok()
        .map(|collection| collection.id)
}

fn split_collection(collection: &Collection) -> (StoredCollection, Vec<SavedRequest>) {
    let mut requests = Vec::new();
    let items = collection
        .items
        .iter()
        .map(|item| split_item(item, &mut requests))
        .collect();
    let stored = StoredCollection {
        id: collection.id.clone(),
        name: collection.name.clone(),
        variables: collection.variables.clone(),
        auth: collection.auth.clone(),
        headers: collection.headers.clone(),
        items,
    };
    (stored, requests)
}

fn split_item(item: &CollectionItem, requests: &mut Vec<SavedRequest>) -> StoredItem {
    match item {
        CollectionItem::Folder(folder) => StoredItem::Folder(StoredFolder {
            id: folder.id.clone(),
            name: folder.name.clone(),
            items: folder
                .items
                .iter()
                .map(|item| split_item(item, requests))
                .collect(),
        }),
        CollectionItem::Request(request) => {
            requests.push(request.clone());
            StoredItem::Request(StoredRequest {
                id: request.id.clone(),
            })
        }
    }
}

fn join_collection(
    stored: StoredCollection,
    requests: &mut BTreeMap<String, VecDeque<SavedRequest>>,
) -> Collection {
    Collection {
        id: stored.id,
        name: stored.name,
        variables: stored.variables,
        auth: stored.auth,
        headers: stored.headers,
        items: stored
            .items
            .into_iter()
            .filter_map(|item| join_item(item, requests))
            .collect(),
    }
}

/// Rebuild one tree entry. A request whose file is missing or unreadable is
/// named and left out: the tree keeps the rest, and the orphaned file stays on
/// disk for the person who can fix it.
fn join_item(
    item: StoredItem,
    requests: &mut BTreeMap<String, VecDeque<SavedRequest>>,
) -> Option<CollectionItem> {
    match item {
        StoredItem::Folder(folder) => Some(CollectionItem::Folder(Folder {
            id: folder.id,
            name: folder.name,
            items: folder
                .items
                .into_iter()
                .filter_map(|item| join_item(item, requests))
                .collect(),
        })),
        StoredItem::Request(stub) => {
            match requests.get_mut(&stub.id).and_then(VecDeque::pop_front) {
                Some(request) => Some(CollectionItem::Request(request)),
                None => {
                    log::warn!(
                        "no file under {REQUESTS_DIR}/ for request {}; it is left out of the tree",
                        stub.id
                    );
                    None
                }
            }
        }
    }
}

/// A filename-safe form of `name`, with the first 8 characters of `id` appended
/// so two collections sharing a name get distinct directories.
///
/// The suffix is always present, even for a unique name: that is the price of
/// never having to move a directory when a different collection is renamed in.
fn slug(name: &str, id: &str) -> String {
    let mut out = String::new();
    let mut last_dash = true; // start true so a leading separator is dropped
    for ch in name.chars() {
        // Every character is lowercased, including non-ASCII: Windows and macOS
        // compare filenames case-insensitively, so keeping `Ünïcode` distinct
        // from `ünïcode` would let two collections collide on those systems and
        // not on Linux.
        let mapped = if ch.is_ascii_alphanumeric() {
            Some(ch.to_ascii_lowercase())
        } else if ch.is_alphanumeric() {
            // Keep non-ASCII letters and digits; the filesystem takes them and
            // a reader recognises them.
            ch.to_lowercase().next()
        } else if !last_dash {
            Some('-')
        } else {
            None
        };
        match mapped {
            Some(ch) => {
                last_dash = ch == '-';
                out.push(ch);
            }
            None => last_dash = true,
        }
    }
    let trimmed = out.trim_matches('-');
    let stem = if trimmed.is_empty() {
        "untitled"
    } else {
        trimmed
    };
    let suffix: String = id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect();
    if suffix.is_empty() {
        stem.to_owned()
    } else {
        format!("{stem}-{suffix}")
    }
}

fn read_local(path: &Path, cipher: Option<&Cipher>) -> Result<(Local, Vec<String>)> {
    match fs::read(path) {
        Ok(bytes) => {
            let file: LocalFile = serde_json::from_slice(&bytes)
                .map_err(|error| Error::Store(format!("local workspace file: {error}")))?;
            Ok(Local::open(file, cipher))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok((Local::default(), Vec::new()))
        }
        Err(error) => Err(error.into()),
    }
}

/// The `Local::secrets` key for one secret value.
///
/// The tuple is only used to look a value back up, so it must stay stable
/// across a rename of the workspace path — hence a collection id, an
/// environment name, or a row's key rather than a path.
fn slot_key(kind: &str, owner: &str, row: &str) -> String {
    format!("{kind}:{owner}:{row}")
}

/// Take one credential out of the tracked file.
///
/// With a workspace key the value is sealed in place, so a teammate given the
/// key out of band can read it and a clone without it cannot. Otherwise the
/// value moves to `restbook.local.json` (itself sealed) and a placeholder is
/// left behind. A value that is already a placeholder or a ciphertext is left
/// alone, so re-saving a collection whose secret this machine cannot open does
/// not destroy it.
fn redact_into(
    slot: SecretSlot<'_>,
    secrets: &mut BTreeMap<String, String>,
    workspace: Option<&Cipher>,
) {
    if *slot.value == REDACTED || crypto::is_envelope(slot.value) {
        return;
    }
    let key = slot_key(slot.kind, slot.owner, slot.row);
    if let Some(cipher) = workspace {
        match cipher.seal(
            slot.value,
            &crypto::tracked_aad(slot.kind, slot.owner, slot.row),
        ) {
            Ok(envelope) => {
                *slot.value = envelope;
                return;
            }
            Err(error) => log::warn!("could not encrypt a tracked secret: {error}"),
        }
    }
    let value = std::mem::take(slot.value);
    secrets.insert(key, value);
    *slot.value = REDACTED.to_owned();
}

/// The inverse of [`redact_into`]: put back any value this machine knows for a
/// slot the tracked file left as a placeholder, or open a ciphertext with the
/// workspace key. A value that cannot be opened is left as it is and named, so
/// the next save writes the same bytes back.
fn restore_from(
    slot: SecretSlot<'_>,
    secrets: &BTreeMap<String, String>,
    workspace: Option<&Cipher>,
) {
    let key = slot_key(slot.kind, slot.owner, slot.row);
    if *slot.value == REDACTED {
        if let Some(value) = secrets.get(&key) {
            *slot.value = value.clone();
        }
        return;
    }
    if !crypto::is_envelope(slot.value) {
        return;
    }
    match workspace.and_then(|cipher| {
        cipher.open(
            slot.value,
            &crypto::tracked_aad(slot.kind, slot.owner, slot.row),
        )
    }) {
        Some(plain) => *slot.value = plain,
        None => log::warn!("a tracked secret needs the workspace key to decrypt"),
    }
}

/// The machine key for `restbook.local.json`. A build without SQLCipher has no
/// credential store, so the file stays plain text and the reason is reported.
#[cfg(feature = "sqlcipher")]
fn default_local_key() -> Option<[u8; 32]> {
    match crate::keyring::load_or_create("workspace-local-key") {
        Ok(key) => Some(key),
        Err(error) => {
            log::error!(
                "workspace secrets cannot be encrypted ({error}); they are stored in plain text"
            );
            None
        }
    }
}

#[cfg(not(feature = "sqlcipher"))]
fn default_local_key() -> Option<[u8; 32]> {
    None
}

/// The out-of-band key that makes a tracked secret readable to a teammate who
/// clones the workspace. It is never read from the repository.
fn workspace_key() -> Option<[u8; 32]> {
    let Ok(text) = std::env::var("RESTBOOK_WORKSPACE_KEY") else {
        return None;
    };
    if text.trim().is_empty() {
        return None;
    }
    match crypto::parse_key(&text) {
        Some(key) => Some(key),
        None => {
            log::error!(
                "RESTBOOK_WORKSPACE_KEY is not a 32-byte hex or base64 key; tracked secrets stay redacted"
            );
            None
        }
    }
}

/// Write the layout version into the marker, creating the file when absent.
///
/// Every other key is kept: a marker may carry settings this build does not own,
/// and a hand-edited one is never rewritten. A workspace written by a newer build
/// is refused rather than read in the wrong shape.
fn write_marker(root: &Path, version: u32) -> Result<()> {
    let path = root.join(MARKER_FILE);
    let (mut marker, existed) = match fs::read(&path) {
        Ok(bytes) => match serde_json::from_slice::<serde_json::Value>(&bytes) {
            Ok(serde_json::Value::Object(map)) => (map, true),
            _ => {
                log::warn!("{} is not a JSON object; leaving it alone", path.display());
                return Ok(());
            }
        },
        // A workspace made from the UI writes the marker itself, so an absent
        // file here is a fresh workspace either way.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            (serde_json::Map::new(), false)
        }
        Err(error) => return Err(error.into()),
    };
    let current = marker
        .get("version")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0) as u32;
    if current == version {
        return Ok(());
    }
    if current > version {
        return Err(Error::Store(format!(
            "{} was written in format {current}; this build reads format {version}",
            path.display()
        )));
    }
    marker.insert("version".to_owned(), serde_json::Value::from(version));
    match write_json(&path, &marker, false) {
        Ok(()) => Ok(()),
        // The version is a hint for a later build, not something reading the
        // collections needs, so a checkout that cannot be written still opens.
        Err(error) if existed => {
            log::error!(
                "could not record format {version} in {}: {error}",
                path.display()
            );
            Ok(())
        }
        Err(error) => Err(error),
    }
}

/// A `.gitignore` that keeps the secrets and the response bodies out of a
/// repository. Written only when absent, so a user who edits it keeps their
/// edit.
fn write_gitignore(root: &Path) -> Result<()> {
    let path = root.join(".gitignore");
    if path.exists() {
        return Ok(());
    }
    let body = "\
# Written by restbook. Everything here is local to this machine.
# The active environment and the global variables can hold secrets.
restbook.local.json
# Every send, with its response body.
.restbook/

# Build output, in case a workspace is its own repository.
target/
";
    let mut file = File::create(&path)?;
    file.write_all(body.as_bytes())?;
    file.flush()?;
    file.sync_all()?;
    Ok(())
}

/// Write JSON the way a person and a VCS want to read it: keys sorted, two-space
/// indent, one trailing newline. Sorting makes even *hand-edited* files stable;
/// a `struct` alone is already deterministic, but going through
/// `serde_json::Value` costs one allocation on a path that runs at most once per
/// save.
fn write_json<T: Serialize>(path: &Path, value: &T, private: bool) -> Result<()> {
    write_bytes(path, &json_bytes(value)?, private)
}

/// Write JSON only when the bytes differ. A collection save holds every request
/// in the collection, and a save that edits one of them must not rewrite the
/// rest: a large collection would pay a sync per file for no change.
fn write_json_unless_changed<T: Serialize>(path: &Path, value: &T, private: bool) -> Result<()> {
    let bytes = json_bytes(value)?;
    if fs::read(path).is_ok_and(|existing| existing == bytes) {
        return Ok(());
    }
    write_bytes(path, &bytes, private)
}

fn json_bytes<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    let value = serde_json::to_value(value)?;
    let sorted = sort_keys(value);
    let mut bytes = serde_json::to_vec_pretty(&sorted)?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn write_bytes(path: &Path, bytes: &[u8], private: bool) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            crate::secure::create_dir(parent)?;
        }
    }

    // Atomic: a crash mid-write leaves the previous file, not a truncated one.
    let temp = temp_path(path);
    let mut file = if private {
        crate::secure::create(&temp)?
    } else {
        File::create(&temp)?
    };
    file.write_all(bytes)?;
    // `flush` only drains this process's buffer; the file is unbuffered, so
    // `sync_all` is what makes "written" true before the caller is told so.
    file.flush()?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temp, path)?;
    Ok(())
}

/// Recursively sort object keys so serialization is deterministic.
fn sort_keys(value: serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let sorted: BTreeMap<String, serde_json::Value> = map
                .into_iter()
                .map(|(key, value)| (key, sort_keys(value)))
                .collect();
            // `serde_json` preserves insertion order only with the
            // `preserve_order` feature; without it a `Map` is already a
            // `BTreeMap`, and building from one makes the order explicit either
            // way. Serializing the map itself (not a `Value`) collects it back
            // into the same type, so this is a sort, not a re-shape.
            serde_json::Value::Object(sorted.into_iter().collect())
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.into_iter().map(sort_keys).collect())
        }
        other => other,
    }
}

fn temp_path(path: &Path) -> PathBuf {
    let mut temp = path.as_os_str().to_owned();
    temp.push(".tmp");
    PathBuf::from(temp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use restbook_core::{Auth, CollectionItem, Folder, Method, RequestDef, SavedRequest};

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("restbook-folder-{name}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Open with encryption explicitly off: a test must not depend on the
    /// machine's credential store, and the plaintext fallback is a real mode.
    fn unkeyed(dir: &Path) -> Result<FolderStore> {
        FolderStore::with_keys(dir, Arc::new(MemoryStore::new()), None, None)
    }

    fn sample_collection(id: &str, name: &str) -> Collection {
        Collection {
            items: vec![CollectionItem::Folder(Folder {
                id: "folder-1".to_owned(),
                name: "Group".to_owned(),
                items: vec![CollectionItem::Request(SavedRequest {
                    id: "req-1".to_owned(),
                    name: "List things".to_owned(),
                    request: RequestDef::new(Method::Get, "https://example.com/things"),
                })],
            })],
            ..Collection::new(id, name)
        }
    }

    /// The directory one collection is written to.
    fn collection_in(root: &Path, slug: &str) -> PathBuf {
        root.join(COLLECTIONS_DIR).join(slug)
    }

    /// Every tracked file of a collection — `collection.json` and each request —
    /// in path order, so a test can assert over the whole diff surface.
    fn tracked_files(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut files = vec![(
            dir.join(COLLECTION_FILE),
            fs::read(dir.join(COLLECTION_FILE)).unwrap_or_default(),
        )];
        if let Ok(entries) = fs::read_dir(dir.join(REQUESTS_DIR)) {
            let mut paths: Vec<PathBuf> = entries
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.path())
                .collect();
            paths.sort();
            for path in paths {
                files.push((path.clone(), fs::read(&path).unwrap_or_default()));
            }
        }
        files
    }

    /// The same files as text, for an assertion about content. Paths are left
    /// out on purpose: a temp directory's name is not part of the workspace.
    fn tracked_text(dir: &Path) -> String {
        tracked_files(dir)
            .into_iter()
            .map(|(_, bytes)| String::from_utf8_lossy(&bytes).into_owned())
            .collect::<Vec<String>>()
            .join("\n")
    }

    #[test]
    fn a_workspace_roundtrips_collections_through_files() {
        let dir = temp_dir("roundtrip");
        {
            let store = unkeyed(&dir).unwrap();
            let mut collection = sample_collection("col-1", "Example");
            collection.variables = vec![Kv::new("BASE", "https://example.com")];
            collection.headers = vec![Kv::new("X-Client", "restbook")];
            let mut token = Kv::new("TOKEN", "s3cret");
            token.secret = true;
            collection.variables.push(token);
            collection.auth = Auth::Bearer {
                token: "{{TOKEN}}".to_owned(),
            };
            store.save_collection(&collection).unwrap();
        }

        // The file is where a human would look for it.
        let file = dir
            .join(COLLECTIONS_DIR)
            .join("example-col1")
            .join(COLLECTION_FILE);
        assert!(file.is_file(), "expected {}", file.display());

        let reopened = unkeyed(&dir).unwrap();
        let collections = reopened.collections().unwrap();
        assert_eq!(collections.len(), 1);
        assert_eq!(collections[0].name, "Example");
        assert_eq!(
            collections[0].variables,
            [Kv::new("BASE", "https://example.com"), {
                let mut token = Kv::new("TOKEN", "s3cret");
                token.secret = true;
                token
            }]
        );
        assert_eq!(collections[0].headers, [Kv::new("X-Client", "restbook")]);
        assert!(matches!(
            collections[0].auth,
            Auth::Bearer { ref token } if token == "{{TOKEN}}"
        ));
        let CollectionItem::Folder(folder) = &collections[0].items[0] else {
            panic!("expected a folder");
        };
        let CollectionItem::Request(request) = &folder.items[0] else {
            panic!("expected a saved request");
        };
        assert_eq!(request.request.url, "https://example.com/things");
    }

    #[test]
    fn a_marker_and_gitignore_are_written_once() {
        let dir = temp_dir("marker");
        let _store = unkeyed(&dir).unwrap();
        assert!(dir.join(MARKER_FILE).is_file());
        let gitignore = fs::read_to_string(dir.join(".gitignore")).unwrap();
        assert!(gitignore.contains(LOCAL_FILE));
        assert!(gitignore.contains(".restbook/"));

        // A user edit to .gitignore survives a reopen.
        fs::write(dir.join(".gitignore"), "custom\n").unwrap();
        let _store = unkeyed(&dir).unwrap();
        assert_eq!(
            fs::read_to_string(dir.join(".gitignore")).unwrap(),
            "custom\n"
        );
    }

    #[test]
    fn saving_twice_produces_identical_bytes() {
        let dir = temp_dir("stable");
        let store = unkeyed(&dir).unwrap();
        let collection = sample_collection("col-1", "Example");
        store.save_collection(&collection).unwrap();
        let collection_dir = collection_in(&dir, "example-col1");
        let first = tracked_files(&collection_dir);

        store.save_collection(&collection).unwrap();
        let second = tracked_files(&collection_dir);

        assert_eq!(first, second, "a no-op save must not change a file");
        for (path, bytes) in &first {
            assert!(
                bytes.ends_with(b"\n"),
                "{} ends in a newline",
                path.display()
            );
        }
    }

    /// A request's own definition is its own file, so editing it cannot touch a
    /// sibling. That is the whole point of the layout: a diff is one request.
    #[test]
    fn each_request_lives_in_its_own_file() {
        let dir = temp_dir("per-request");
        let store = unkeyed(&dir).unwrap();
        store
            .save_collection(&sample_collection("col-1", "Example"))
            .unwrap();

        let collection_dir = collection_in(&dir, "example-col1");
        let request_file = collection_dir
            .join(REQUESTS_DIR)
            .join("list-things-req1.json");
        assert!(
            request_file.is_file(),
            "expected {}",
            request_file.display()
        );
        let request: SavedRequest =
            serde_json::from_slice(&fs::read(&request_file).unwrap()).unwrap();
        assert_eq!(request.request.url, "https://example.com/things");

        // The tree names the request and does not repeat its definition.
        let tree = fs::read_to_string(collection_dir.join(COLLECTION_FILE)).unwrap();
        assert!(tree.contains("req-1"), "the stub is missing:\n{tree}");
        assert!(
            !tree.contains("https://example.com/things"),
            "the request is still inline:\n{tree}"
        );
    }

    #[test]
    fn editing_one_request_leaves_the_other_files_alone() {
        let dir = temp_dir("per-request-diff");
        let store = unkeyed(&dir).unwrap();
        let mut collection = two_requests();
        store.save_collection(&collection).unwrap();
        let collection_dir = collection_in(&dir, "example-col1");
        let before = tracked_files(&collection_dir);

        let CollectionItem::Request(first) = &mut collection.items[0] else {
            unreachable!();
        };
        first.request.url = "https://example.com/a?page=2".to_owned();
        store.save_collection(&collection).unwrap();
        let after = tracked_files(&collection_dir);

        assert_eq!(before.len(), after.len(), "the file set changed");
        for ((path, before), (after_path, after)) in before.iter().zip(&after) {
            assert_eq!(path, after_path);
            let edited = path.ends_with("a-reqa.json");
            assert_eq!(
                before != after,
                edited,
                "{} changed when it should {}",
                path.display(),
                if edited { "" } else { "not" }
            );
        }
    }

    /// Two requests in a collection, side by side, with no folder in between.
    fn two_requests() -> Collection {
        let mut collection = Collection::new("col-1", "Example");
        collection.items = vec![
            CollectionItem::Request(SavedRequest {
                id: "req-a".to_owned(),
                name: "A".to_owned(),
                request: RequestDef::new(Method::Get, "https://example.com/a"),
            }),
            CollectionItem::Request(SavedRequest {
                id: "req-b".to_owned(),
                name: "B".to_owned(),
                request: RequestDef::new(Method::Get, "https://example.com/b"),
            }),
        ];
        collection
    }

    fn request_files(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir.join(REQUESTS_DIR))
            .map(|entries| {
                entries
                    .filter_map(|entry| entry.ok())
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    #[test]
    fn renaming_a_request_moves_its_file_and_removes_the_old_one() {
        let dir = temp_dir("rename-request");
        let store = unkeyed(&dir).unwrap();
        let mut collection = sample_collection("col-1", "Example");
        store.save_collection(&collection).unwrap();

        let CollectionItem::Folder(folder) = &mut collection.items[0] else {
            unreachable!();
        };
        let CollectionItem::Request(request) = &mut folder.items[0] else {
            unreachable!();
        };
        request.name = "Renamed things".to_owned();
        store.save_collection(&collection).unwrap();

        let collection_dir = collection_in(&dir, "example-col1");
        assert_eq!(
            request_files(&collection_dir),
            vec!["renamed-things-req1.json".to_owned()]
        );
        let collections = store.collections().unwrap();
        let CollectionItem::Folder(folder) = &collections[0].items[0] else {
            unreachable!();
        };
        let CollectionItem::Request(request) = &folder.items[0] else {
            unreachable!();
        };
        assert_eq!(request.name, "Renamed things");
        assert_eq!(request.request.url, "https://example.com/things");
    }

    #[test]
    fn deleting_a_request_removes_its_file() {
        let dir = temp_dir("delete-request");
        let store = unkeyed(&dir).unwrap();
        let mut collection = two_requests();
        store.save_collection(&collection).unwrap();
        collection.items.pop();
        store.save_collection(&collection).unwrap();

        let collection_dir = collection_in(&dir, "example-col1");
        assert_eq!(
            request_files(&collection_dir),
            vec!["a-reqa.json".to_owned()]
        );
        assert_eq!(store.collections().unwrap()[0].items.len(), 1);
    }

    /// A workspace written before this layout opens and is rewritten once; the
    /// second open writes nothing, so a failed migration can simply be retried.
    #[test]
    fn an_old_workspace_is_migrated_once_when_it_is_opened() {
        let dir = temp_dir("migrate");
        let collection_dir = collection_in(&dir, "example-col1");
        fs::create_dir_all(&collection_dir).unwrap();
        let legacy = sample_collection("col-1", "Example");
        write_json(&collection_dir.join(COLLECTION_FILE), &legacy, false).unwrap();
        // The marker a workspace made from the UI carries.
        fs::write(dir.join(MARKER_FILE), b"{}\n").unwrap();

        let store = unkeyed(&dir).unwrap();
        assert_eq!(
            request_files(&collection_dir),
            vec!["list-things-req1.json".to_owned()]
        );
        let tree = fs::read_to_string(collection_dir.join(COLLECTION_FILE)).unwrap();
        assert!(
            !tree.contains("https://example.com/things"),
            "the request was not moved out:\n{tree}"
        );
        let collections = store.collections().unwrap();
        let CollectionItem::Folder(folder) = &collections[0].items[0] else {
            unreachable!();
        };
        let CollectionItem::Request(request) = &folder.items[0] else {
            unreachable!();
        };
        assert_eq!(request.name, "List things");
        assert_eq!(request.request.url, "https://example.com/things");

        let marker: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.join(MARKER_FILE)).unwrap()).unwrap();
        assert_eq!(
            marker["version"], 2,
            "the marker still names the old layout"
        );

        // Opening again rewrites nothing.
        let before = tracked_files(&collection_dir);
        drop(store);
        let _again = unkeyed(&dir).unwrap();
        assert_eq!(before, tracked_files(&collection_dir));
    }

    #[test]
    fn the_marker_keeps_keys_it_does_not_own() {
        let dir = temp_dir("marker-keys");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(MARKER_FILE),
            b"{\"name\": \"api\", \"team\": \"core\"}\n",
        )
        .unwrap();

        let _store = unkeyed(&dir).unwrap();
        let marker: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.join(MARKER_FILE)).unwrap()).unwrap();
        assert_eq!(marker["version"], 2);
        assert_eq!(marker["name"], "api");
        assert_eq!(marker["team"], "core");
    }

    #[test]
    fn a_newer_layout_is_refused_rather_than_read() {
        let dir = temp_dir("marker-newer");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(MARKER_FILE), b"{\"version\": 3}\n").unwrap();

        let error = unkeyed(&dir)
            .err()
            .expect("a newer format should not open")
            .to_string();
        assert!(error.contains("format 3"), "{error}");
    }

    /// A file this build cannot parse may be a hand edit: it is named, left out
    /// of the tree, and never deleted by a later save.
    #[test]
    fn an_unreadable_request_file_is_kept_when_the_collection_is_saved() {
        let dir = temp_dir("unreadable-request");
        let store = unkeyed(&dir).unwrap();
        store.save_collection(&two_requests()).unwrap();
        let collection_dir = collection_in(&dir, "example-col1");
        let broken = collection_dir.join(REQUESTS_DIR).join("b-reqb.json");
        fs::write(&broken, b"not json\n").unwrap();

        let read_back = store.collections().unwrap();
        assert_eq!(read_back[0].items.len(), 1, "the readable request survives");
        store.save_collection(&read_back[0]).unwrap();

        assert_eq!(fs::read(&broken).unwrap(), b"not json\n");
        assert_eq!(
            request_files(&collection_dir),
            vec!["a-reqa.json".to_owned(), "b-reqb.json".to_owned()],
            "the unreadable file is kept, not pruned"
        );
    }

    #[test]
    fn a_rename_moves_the_directory_and_keeps_the_id() {
        let dir = temp_dir("rename");
        let store = unkeyed(&dir).unwrap();
        let mut collection = sample_collection("col-1", "Example");
        store.save_collection(&collection).unwrap();

        collection.name = "Renamed".to_owned();
        store.save_collection(&collection).unwrap();

        // One directory, under the new name, and no orphan left behind.
        let dirs: Vec<_> = fs::read_dir(dir.join(COLLECTIONS_DIR))
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.path().is_dir())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(dirs, vec!["renamed-col1".to_owned()]);

        let collections = store.collections().unwrap();
        assert_eq!(collections.len(), 1);
        assert_eq!(collections[0].id, "col-1");
    }

    #[test]
    fn two_collections_may_share_a_name() {
        let dir = temp_dir("collision");
        let store = unkeyed(&dir).unwrap();
        store
            .save_collection(&sample_collection("aaaa1111", "API"))
            .unwrap();
        store
            .save_collection(&sample_collection("bbbb2222", "API"))
            .unwrap();

        let names = store.collections().unwrap();
        assert_eq!(names.len(), 2, "both survive");

        let dirs = fs::read_dir(dir.join(COLLECTIONS_DIR)).unwrap().count();
        assert_eq!(dirs, 2, "and they do not overwrite each other");
    }

    #[test]
    fn deleting_a_collection_removes_its_directory() {
        let dir = temp_dir("delete");
        let store = unkeyed(&dir).unwrap();
        store
            .save_collection(&sample_collection("col-1", "Example"))
            .unwrap();
        store.delete_collection("col-1").unwrap();

        assert!(store.collections().unwrap().is_empty());
        assert_eq!(fs::read_dir(dir.join(COLLECTIONS_DIR)).unwrap().count(), 0);

        // Deleting an unknown id is not an error.
        store.delete_collection("missing").unwrap();
    }

    #[test]
    fn environments_roundtrip_and_rename_without_leaving_a_stale_file() {
        let dir = temp_dir("env");
        let store = unkeyed(&dir).unwrap();
        store
            .save_environment(&Environment {
                name: "dev".to_owned(),
                vars: vec![Kv::new("host", "localhost")],
            })
            .unwrap();

        assert!(dir.join(ENVIRONMENTS_DIR).join("dev-dev.json").is_file());

        // A rename is a delete plus an add: the old file must go.
        store
            .save_environment(&Environment {
                name: "stage".to_owned(),
                vars: vec![Kv::new("host", "staging")],
            })
            .unwrap();
        let files = fs::read_dir(dir.join(ENVIRONMENTS_DIR)).unwrap().count();
        assert_eq!(files, 2, "dev and stage are different environments");

        // Renaming dev to dev replaces in place rather than adding a third.
        store
            .save_environment(&Environment {
                name: "dev".to_owned(),
                vars: vec![Kv::new("host", "127.0.0.1")],
            })
            .unwrap();
        assert_eq!(fs::read_dir(dir.join(ENVIRONMENTS_DIR)).unwrap().count(), 2);

        let environments = store.environments().unwrap();
        let dev = environments.iter().find(|e| e.name == "dev").unwrap();
        assert_eq!(dev.vars[0].value, "127.0.0.1");

        store.delete_environment("dev").unwrap();
        assert_eq!(store.environments().unwrap().len(), 1);
    }

    #[test]
    fn local_state_is_kept_out_of_the_tracked_files() {
        let dir = temp_dir("local");
        {
            let store = unkeyed(&dir).unwrap();
            store.set_active_environment(Some("dev")).unwrap();
            store.save_globals(&[Kv::new("token", "secret")]).unwrap();
        }

        // It lives in restbook.local.json, which .gitignore names.
        let local = fs::read_to_string(dir.join(LOCAL_FILE)).unwrap();
        assert!(local.contains("secret"));

        let reopened = unkeyed(&dir).unwrap();
        assert_eq!(
            reopened.active_environment().unwrap().as_deref(),
            Some("dev")
        );
        assert_eq!(reopened.globals().unwrap()[0].key, "token");

        reopened.set_active_environment(None).unwrap();
        assert_eq!(reopened.active_environment().unwrap(), None);
    }

    fn sample_entry(url: &str) -> HistoryEntry {
        HistoryEntry {
            id: 0,
            request: RequestDef::new(Method::Get, url),
            response: restbook_core::ResponseRecord {
                status: 200,
                headers: Vec::new(),
                body: b"{}".to_vec().into(),
                duration_ms: 1,
                received_at: chrono::Utc::now(),
                final_url: None,
                redirects: Vec::new(),
            },
            url: url.to_owned(),
            origin: Origin::default(),
            truncated: false,
        }
    }

    /// History is the caller's: the workspace forwards every history method to
    /// the store it was handed and creates no history file of its own.
    #[test]
    fn history_is_served_by_the_injected_store() {
        let dir = temp_dir("history");
        let jsonl_path = dir.join(STATE_DIR).join("history.jsonl");
        fs::create_dir_all(dir.join(STATE_DIR)).unwrap();
        let jsonl = crate::JsonlStore::open(&jsonl_path).unwrap();
        let store = FolderStore::with_keys(&dir, Arc::new(jsonl), None, None).unwrap();
        assert_eq!(store.state_dir(), dir.join(STATE_DIR));

        store
            .append_history(&sample_entry("https://example.com"))
            .unwrap();

        let hits = store
            .search_history("", &HistoryFilter::default(), 10)
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert!(jsonl_path.is_file());
        // The history file is not at the root, so it cannot be committed by
        // accident.
        assert!(!dir.join("history.jsonl").exists());
    }

    /// A workspace opened without being handed a history keeps it in memory:
    /// the store crate does not get to pick a file format for someone else's
    /// tree, and a caller that never touches history gets no side effect.
    #[test]
    fn a_workspace_without_an_injected_history_writes_nothing() {
        let dir = temp_dir("history-none");
        let store = unkeyed(&dir).unwrap();
        assert_eq!(
            store
                .append_history(&sample_entry("https://example.com"))
                .unwrap(),
            1
        );
        assert_eq!(fs::read_dir(dir.join(STATE_DIR)).unwrap().count(), 0);
    }

    /// The workspace exists so a shared tree never holds a readable copy of
    /// history: with an encrypted store handed in, no file under `.restbook/`
    /// contains the body that was appended.
    #[cfg(feature = "sqlcipher")]
    #[test]
    fn an_encrypted_workspace_history_leaves_no_readable_body() {
        const SECRET: &str = "super-secret-body-value";

        let dir = temp_dir("encrypted-history");
        let state = dir.join(STATE_DIR);
        fs::create_dir_all(&state).unwrap();
        let sqlcipher =
            crate::sqlcipher::SqlcipherStore::open_with_key(state.join("history.db"), &[7u8; 32])
                .unwrap();
        let store = FolderStore::with_keys(&dir, Arc::new(sqlcipher), None, None).unwrap();

        let mut entry = sample_entry("https://example.com/things");
        entry.response.body = SECRET.as_bytes().to_vec().into();
        store.append_history(&entry).unwrap();

        // Every file the store created, including SQLite's journal, must be
        // unreadable without the key.
        for path in files_under(&state) {
            let bytes = fs::read(&path).unwrap();
            let text = String::from_utf8_lossy(&bytes);
            assert!(
                !text.contains(SECRET),
                "{} contains the body in the clear",
                path.display()
            );
        }
    }

    #[cfg(feature = "sqlcipher")]
    fn files_under(dir: &Path) -> Vec<PathBuf> {
        let mut files = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else {
                    files.push(path);
                }
            }
        }
        files
    }

    #[test]
    fn drafts_live_in_the_local_file_and_roundtrip() {
        let dir = temp_dir("drafts");
        let id = {
            let store = unkeyed(&dir).unwrap();
            let id = store
                .save_draft(&Draft {
                    id: 0,
                    request: RequestDef::new(Method::Post, "https://example.com/drafts"),
                    updated_at: chrono::Utc::now(),
                })
                .unwrap();
            assert!(id > 0);
            id
        };

        // Drafts are local state, so they land in the gitignored file.
        let local = fs::read_to_string(dir.join(LOCAL_FILE)).unwrap();
        assert!(local.contains("https://example.com/drafts"));

        let reopened = unkeyed(&dir).unwrap();
        let drafts = reopened.drafts().unwrap();
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].request.method, Method::Post);

        reopened.delete_draft(id).unwrap();
        assert!(reopened.drafts().unwrap().is_empty());
    }

    const LOCAL_KEY: [u8; 32] = [3; 32];
    const OTHER_KEY: [u8; 32] = [4; 32];
    const WORKSPACE_KEY: [u8; 32] = [5; 32];

    fn keyed(dir: &Path) -> FolderStore {
        FolderStore::with_keys(dir, Arc::new(MemoryStore::new()), Some(LOCAL_KEY), None).unwrap()
    }

    fn local_json(dir: &Path) -> serde_json::Value {
        serde_json::from_slice(&fs::read(dir.join(LOCAL_FILE)).unwrap()).unwrap()
    }

    fn collection_with_bearer(token: &str) -> Collection {
        let mut collection = sample_collection("col-1", "Example");
        let CollectionItem::Folder(folder) = &mut collection.items[0] else {
            unreachable!();
        };
        let CollectionItem::Request(saved) = &mut folder.items[0] else {
            unreachable!();
        };
        saved.request.auth = restbook_core::Auth::Bearer {
            token: token.to_owned(),
        };
        collection
    }

    /// The values a tracked file cannot carry are sealed, not merely moved, so a
    /// `restbook.local.json` that leaks is not a credential leak.
    #[test]
    fn the_local_file_holds_no_readable_secret_when_a_key_is_set() {
        let dir = temp_dir("local-sealed");
        keyed(&dir)
            .save_collection(&collection_with_bearer("super-secret-token"))
            .unwrap();

        let local = fs::read_to_string(dir.join(LOCAL_FILE)).unwrap();
        assert!(
            !local.contains("super-secret-token"),
            "{LOCAL_FILE} leaked the token:\n{local}"
        );
        assert!(local.contains(crypto::PREFIX), "the value is not sealed");
    }

    /// Sealing must not be one-way: the same key reads its own values back.
    #[test]
    fn a_reopen_with_the_same_key_restores_local_values() {
        let dir = temp_dir("local-reopen");
        {
            let store = keyed(&dir);
            store
                .save_collection(&collection_with_bearer("super-secret-token"))
                .unwrap();
            store
                .save_globals(&[Kv::new("token", "global-secret")])
                .unwrap();
        }

        let reopened = keyed(&dir);
        assert!(reopened.local_warnings().is_empty());
        let collections = reopened.collections().unwrap();
        let CollectionItem::Folder(folder) = &collections[0].items[0] else {
            unreachable!();
        };
        let CollectionItem::Request(saved) = &folder.items[0] else {
            unreachable!();
        };
        assert!(matches!(
            &saved.request.auth,
            restbook_core::Auth::Bearer { token } if token == "super-secret-token"
        ));
        assert_eq!(reopened.globals().unwrap()[0].value, "global-secret");
    }

    /// A key that did not write the file cannot read it; the value is named to
    /// the caller and the ciphertext is written back untouched, so the machine
    /// that owns the key still has it.
    #[test]
    fn a_wrong_local_key_is_reported_and_never_overwrites_the_ciphertext() {
        let dir = temp_dir("local-wrong-key");
        {
            let store = keyed(&dir);
            store
                .save_collection(&collection_with_bearer("super-secret-token"))
                .unwrap();
        }
        let sealed_before = local_json(&dir)["secrets"]["req:col-1:auth"].clone();
        let warnings = {
            let store =
                FolderStore::with_keys(&dir, Arc::new(MemoryStore::new()), Some(OTHER_KEY), None)
                    .unwrap();
            let warnings = store.local_warnings();
            // Something unrelated forces a rewrite of the local file.
            store.set_active_environment(Some("dev")).unwrap();
            warnings
        };
        assert!(
            warnings
                .iter()
                .any(|warning| warning.contains("req:col-1:auth")),
            "the unreadable secret is not named: {warnings:?}"
        );
        assert_eq!(
            local_json(&dir)["secrets"]["req:col-1:auth"],
            sealed_before,
            "a re-save from the wrong machine must not replace the ciphertext"
        );
    }

    /// A file from a build before sealing is read as plain text and sealed on the
    /// next write, so an upgrade does not lose the values it already had.
    #[test]
    fn a_legacy_plaintext_local_file_is_sealed_on_the_next_write() {
        let dir = temp_dir("local-legacy");
        fs::create_dir_all(&dir).unwrap();
        let legacy = LocalFile {
            globals: vec![Kv::new("token", "hunter2")],
            secrets: BTreeMap::from([("req:col-1:auth".to_owned(), "legacy-token".to_owned())]),
            ..LocalFile::default()
        };
        fs::write(dir.join(LOCAL_FILE), serde_json::to_vec(&legacy).unwrap()).unwrap();

        let store = keyed(&dir);
        assert_eq!(store.globals().unwrap()[0].value, "hunter2");
        store.set_active_environment(None).unwrap();

        let local = fs::read_to_string(dir.join(LOCAL_FILE)).unwrap();
        assert!(!local.contains("hunter2"), "the legacy value stayed clear");
        assert!(
            !local.contains("legacy-token"),
            "the legacy token stayed clear"
        );
        assert!(local.contains(crypto::PREFIX), "the value was not sealed");
    }

    /// A workspace key seals a credential *in* the tracked file, so a teammate
    /// given the key out of band reads it and a plain clone does not.
    #[test]
    fn a_workspace_key_seals_a_tracked_secret_in_place() {
        let dir = temp_dir("workspace-key");
        let collection = collection_with_bearer("shared-secret");
        {
            let store = FolderStore::with_keys(
                &dir,
                Arc::new(MemoryStore::new()),
                Some(LOCAL_KEY),
                Some(WORKSPACE_KEY),
            )
            .unwrap();
            store.save_collection(&collection).unwrap();
        }

        let collection_dir = collection_in(&dir, "example-col1");
        let tracked = tracked_text(&collection_dir);
        assert!(!tracked.contains("shared-secret"), "leaked:\n{tracked}");
        assert!(tracked.contains(crypto::PREFIX));
        assert!(
            !tracked.contains(REDACTED),
            "a workspace key seals in place, not as a placeholder:\n{tracked}"
        );

        // The same key reads it back.
        let holder = FolderStore::with_keys(
            &dir,
            Arc::new(MemoryStore::new()),
            Some(LOCAL_KEY),
            Some(WORKSPACE_KEY),
        )
        .unwrap();
        let collections = holder.collections().unwrap();
        let CollectionItem::Folder(folder) = &collections[0].items[0] else {
            unreachable!();
        };
        let CollectionItem::Request(saved) = &folder.items[0] else {
            unreachable!();
        };
        assert!(matches!(
            &saved.request.auth,
            restbook_core::Auth::Bearer { token } if token == "shared-secret"
        ));

        // A clone without the key leaves the ciphertext alone on the next save.
        let before = tracked_files(&collection_dir);
        let stranger =
            FolderStore::with_keys(&dir, Arc::new(MemoryStore::new()), Some(LOCAL_KEY), None)
                .unwrap();
        let read_back = stranger.collections().unwrap();
        stranger.save_collection(&read_back[0]).unwrap();
        assert_eq!(
            before,
            tracked_files(&collection_dir),
            "a stranger's save must not rewrite the sealed secret"
        );
    }

    #[test]
    fn find_root_walks_up_from_a_nested_directory() {
        let dir = temp_dir("findroot");
        let store = unkeyed(&dir).unwrap();
        let nested = dir.join("collections").join("example-col1");
        fs::create_dir_all(&nested).unwrap();

        let found = FolderStore::find_root(&nested).unwrap();
        assert_eq!(found.canonicalize().unwrap(), dir.canonicalize().unwrap());

        // A path that does not exist yet still resolves against the workspace
        // above it: `find_root` reads the string, not the filesystem, for the
        // starting point. That is what makes "open this folder" work for a
        // directory the app is about to create.
        let missing = FolderStore::find_root(dir.join("nowhere")).unwrap();
        assert_eq!(missing.canonicalize().unwrap(), dir.canonicalize().unwrap());

        // Above the workspace there is nothing, so a path outside it is not a
        // workspace root.
        let outside = temp_dir("findroot-outside");
        assert!(FolderStore::find_root(&outside).is_none());

        drop(store);
    }

    #[test]
    fn slugs_are_filename_safe_and_never_empty() {
        assert_eq!(slug("Example", "col-1"), "example-col1");
        assert_eq!(slug("My API v2", "id"), "my-api-v2-id");
        assert_eq!(slug("  trailing  ", "abc"), "trailing-abc");
        assert_eq!(slug("///", "abc"), "untitled-abc");
        assert_eq!(slug("Ünïcode", ""), "ünïcode");
        assert_eq!(slug("", ""), "untitled");
    }

    /// The tracked file must never hold a literal credential, and the value must
    /// come back when the same machine reads the workspace.
    #[test]
    fn a_literal_auth_token_is_redacted_in_the_tracked_file() {
        let dir = temp_dir("auth-redact");
        let mut collection = sample_collection("col-1", "Example");
        let CollectionItem::Folder(folder) = &mut collection.items[0] else {
            unreachable!();
        };
        let CollectionItem::Request(saved) = &mut folder.items[0] else {
            unreachable!();
        };
        saved.request.auth = restbook_core::Auth::Bearer {
            token: "super-secret-token".to_owned(),
        };

        {
            let store = unkeyed(&dir).unwrap();
            store.save_collection(&collection).unwrap();
        }

        let collection_dir = collection_in(&dir, "example-col1");
        let on_disk = tracked_text(&collection_dir);
        assert!(
            !on_disk.contains("super-secret-token"),
            "the tracked file leaked the token:\n{on_disk}"
        );
        assert!(on_disk.contains(REDACTED), "the placeholder is missing");
        // The shape is preserved: a reviewer still sees that it is a bearer.
        assert!(on_disk.contains("bearer"));

        // The local file holds it, and it is gitignored.
        let local = fs::read_to_string(dir.join(LOCAL_FILE)).unwrap();
        assert!(local.contains("super-secret-token"));
        let gitignore = fs::read_to_string(dir.join(".gitignore")).unwrap();
        assert!(gitignore.contains(LOCAL_FILE));

        // Reading the workspace back on this machine restores the real value.
        let reopened = unkeyed(&dir).unwrap();
        let collections = reopened.collections().unwrap();
        let CollectionItem::Folder(folder) = &collections[0].items[0] else {
            panic!("expected a folder");
        };
        let CollectionItem::Request(saved) = &folder.items[0] else {
            panic!("expected a request");
        };
        assert!(matches!(
            &saved.request.auth,
            restbook_core::Auth::Bearer { token } if token == "super-secret-token"
        ));
    }

    /// A `{{var}}` is indirection, not a credential, so it must survive as-is.
    #[test]
    fn a_templated_auth_value_is_not_redacted() {
        let dir = temp_dir("auth-template");
        let mut collection = sample_collection("col-1", "Example");
        let CollectionItem::Folder(folder) = &mut collection.items[0] else {
            unreachable!();
        };
        let CollectionItem::Request(saved) = &mut folder.items[0] else {
            unreachable!();
        };
        saved.request.auth = restbook_core::Auth::Bearer {
            token: "{{TOKEN}}".to_owned(),
        };

        let store = unkeyed(&dir).unwrap();
        store.save_collection(&collection).unwrap();

        let on_disk = tracked_text(&collection_in(&dir, "example-col1"));
        assert!(on_disk.contains("{{TOKEN}}"), "templating was clobbered");
    }

    #[test]
    fn a_secret_header_is_redacted_and_restored() {
        let dir = temp_dir("header-secret");
        let mut collection = sample_collection("col-1", "Example");
        let CollectionItem::Folder(folder) = &mut collection.items[0] else {
            unreachable!();
        };
        let CollectionItem::Request(saved) = &mut folder.items[0] else {
            unreachable!();
        };
        saved.request.headers = vec![
            Kv::new("Accept", "application/json"),
            Kv {
                key: "X-Api-Key".to_owned(),
                value: "header-secret".to_owned(),
                enabled: true,
                secret: true,
            },
        ];
        saved.request.params = vec![Kv {
            key: "token".to_owned(),
            value: "param-secret".to_owned(),
            enabled: true,
            secret: true,
        }];
        saved.request.body = restbook_core::Body::Form(vec![Kv {
            key: "password".to_owned(),
            value: "form-secret".to_owned(),
            enabled: true,
            secret: true,
        }]);

        {
            let store = unkeyed(&dir).unwrap();
            store.save_collection(&collection).unwrap();
        }

        let on_disk = tracked_text(&collection_in(&dir, "example-col1"));
        assert!(!on_disk.contains("header-secret"), "leaked:\n{on_disk}");
        assert!(!on_disk.contains("param-secret"), "leaked:\n{on_disk}");
        assert!(!on_disk.contains("form-secret"), "leaked:\n{on_disk}");
        assert!(on_disk.contains("application/json"), "a plain row is kept");

        let reopened = unkeyed(&dir).unwrap();
        let collections = reopened.collections().unwrap();
        let CollectionItem::Folder(folder) = &collections[0].items[0] else {
            unreachable!();
        };
        let CollectionItem::Request(saved) = &folder.items[0] else {
            unreachable!();
        };
        assert_eq!(saved.request.headers[1].value, "header-secret");
        assert_eq!(saved.request.params[0].value, "param-secret");
        let restbook_core::Body::Form(rows) = &saved.request.body else {
            unreachable!();
        };
        assert_eq!(rows[0].value, "form-secret");
    }

    #[test]
    fn a_secret_environment_variable_is_redacted_and_restored() {
        let dir = temp_dir("env-secret");
        let environment = Environment {
            name: "dev".to_owned(),
            vars: vec![
                Kv::new("HOST", "https://example.com"),
                Kv {
                    key: "TOKEN".to_owned(),
                    value: "hunter2".to_owned(),
                    enabled: true,
                    secret: true,
                },
            ],
        };

        {
            let store = unkeyed(&dir).unwrap();
            store.save_environment(&environment).unwrap();
        }

        let tracked = fs::read_to_string(dir.join(ENVIRONMENTS_DIR).join("dev-dev.json"))
            .unwrap_or_else(|_| {
                // The exact slug is incidental; find whatever was written.
                let entry = fs::read_dir(dir.join(ENVIRONMENTS_DIR))
                    .unwrap()
                    .next()
                    .unwrap()
                    .unwrap();
                fs::read_to_string(entry.path()).unwrap()
            });
        assert!(
            !tracked.contains("hunter2"),
            "the tracked environment leaked the secret:\n{tracked}"
        );
        assert!(tracked.contains("HOST"), "non-secret rows are kept");
        assert!(tracked.contains(REDACTED));

        let reopened = unkeyed(&dir).unwrap();
        let environments = reopened.environments().unwrap();
        let token = environments[0]
            .vars
            .iter()
            .find(|kv| kv.key == "TOKEN")
            .unwrap();
        assert_eq!(token.value, "hunter2");
        assert!(token.secret);
    }

    /// Saving the same collection twice must still produce identical bytes, now
    /// that redaction runs on the way out.
    #[test]
    fn redaction_keeps_saves_byte_stable() {
        let dir = temp_dir("redact-stable");
        let mut collection = sample_collection("col-1", "Example");
        let CollectionItem::Folder(folder) = &mut collection.items[0] else {
            unreachable!();
        };
        let CollectionItem::Request(saved) = &mut folder.items[0] else {
            unreachable!();
        };
        saved.request.auth = restbook_core::Auth::ApiKey {
            name: "x-api-key".to_owned(),
            value: "abc123".to_owned(),
            location: restbook_core::ApiKeyLocation::Header,
        };

        let store = unkeyed(&dir).unwrap();
        store.save_collection(&collection).unwrap();
        let collection_dir = collection_in(&dir, "example-col1");
        let first = tracked_files(&collection_dir);
        store.save_collection(&collection).unwrap();
        let second = tracked_files(&collection_dir);
        assert_eq!(first, second, "a re-save produced a diff");
    }

    /// `restbook.local.json` is the one file in a workspace that holds real
    /// credentials, so it is `0600` where the platform has a mode.
    #[cfg(unix)]
    #[test]
    fn the_local_secrets_file_is_private() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = temp_dir("local-private");
        let mut collection = sample_collection("col-1", "Example");
        let CollectionItem::Folder(folder) = &mut collection.items[0] else {
            unreachable!();
        };
        let CollectionItem::Request(saved) = &mut folder.items[0] else {
            unreachable!();
        };
        saved.request.auth = restbook_core::Auth::Bearer {
            token: "super-secret-token".to_owned(),
        };

        unkeyed(&dir).unwrap().save_collection(&collection).unwrap();

        let local = dir.join(LOCAL_FILE);
        let mode = fs::metadata(&local).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "{LOCAL_FILE} should be private");
    }
}
