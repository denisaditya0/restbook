use std::collections::BTreeMap;

use restbook_core::secrets::REDACTED;
use restbook_core::store::Draft;
use restbook_core::{
    Auth, Collection, CollectionItem, Environment, Folder, Kv, Method, RequestDef, SavedRequest,
};

use super::layout::*;
use super::local::*;
use super::*;

use crate::crypto;
use crate::MemoryStore;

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
    let request: SavedRequest = serde_json::from_slice(&fs::read(&request_file).unwrap()).unwrap();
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
        FolderStore::with_keys(&dir, Arc::new(MemoryStore::new()), Some(LOCAL_KEY), None).unwrap();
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
