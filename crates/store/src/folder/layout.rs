//! The on-disk shape of a workspace: a collection's settings and item tree in
//! `collection.json`, one file per request under `requests/`, and the migration
//! from the layout that kept a request inline.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use restbook_core::{Auth, Collection, CollectionItem, Error, Folder, Kv, Result, SavedRequest};
use serde::{Deserialize, Serialize};

/// The marker file at a workspace root. Its presence is what makes a directory
/// a workspace rather than just a directory.
pub const MARKER_FILE: &str = "restbook.json";

/// Where collections and environments live, relative to the root.
pub(super) const COLLECTIONS_DIR: &str = "collections";
pub(super) const ENVIRONMENTS_DIR: &str = "environments";

/// One file per request, inside a collection's directory.
pub(super) const REQUESTS_DIR: &str = "requests";

/// Local-only state, expected to be gitignored.
pub(super) const LOCAL_FILE: &str = "restbook.local.json";

/// The per-workspace, gitignored state directory. Public because whoever opens
/// the workspace scopes its history to this directory.
pub const STATE_DIR: &str = ".restbook";

/// The file name every collection is stored under, inside its own directory. It
/// holds the collection's settings and the item tree; a request's definition
/// lives in `requests/`, so editing one request rewrites one file.
pub(super) const COLLECTION_FILE: &str = "collection.json";

/// 2 is one file per request; 1 kept the request inside `collection.json`. The
/// marker names it so a build that only understands 1 can refuse the layout,
/// and a collection still in the older shape is migrated when it is opened.
pub(super) const FORMAT_VERSION: u32 = 2;

/// The tracked view of a collection: its settings and its item tree, with every
/// request reduced to an id. The [`SavedRequest`] itself lives in `requests/`,
/// so an edit diffs one file instead of the whole collection.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct StoredCollection {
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

/// Whether a collection file still keeps any request inline, which is the layout
/// before one file per request. This is decided on the shape of the file rather
/// than on a version number, so a workspace that lost its marker, or a collection
/// copied in from an old checkout, is still recognized and migrated.
pub(super) fn has_inline_requests(bytes: &[u8]) -> bool {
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
pub(super) fn write_collection(dir: &Path, collection: &Collection) -> Result<()> {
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
pub(super) fn read_requests(dir: &Path) -> Result<BTreeMap<String, VecDeque<SavedRequest>>> {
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
pub(super) fn collection_id(path: &Path) -> Option<String> {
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

pub(super) fn join_collection(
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
pub(super) fn slug(name: &str, id: &str) -> String {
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

/// Write the layout version into the marker, creating the file when absent.
///
/// Every other key is kept: a marker may carry settings this build does not own,
/// and a hand-edited one is never rewritten. A workspace written by a newer build
/// is refused rather than read in the wrong shape.
pub(super) fn write_marker(root: &Path, version: u32) -> Result<()> {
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
pub(super) fn write_gitignore(root: &Path) -> Result<()> {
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
pub(super) fn write_json<T: Serialize>(path: &Path, value: &T, private: bool) -> Result<()> {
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
