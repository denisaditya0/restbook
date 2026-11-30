use super::*;
use restbook_core::{CollectionItem, Method, RequestDef, ResponseRecord, SavedRequest};

/// `load_or_create_key` races when the keyring entry does not exist yet and
/// two tests start at once, so the encrypted tests take a turn each.
static KEYRING_LOCK: Mutex<()> = Mutex::new(());

fn exclusive() -> std::sync::MutexGuard<'static, ()> {
    KEYRING_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A key every test database opens with. The real path takes it from the OS
/// keyring, which a headless machine or CI runner may not have, and
/// `keyring`'s own mock store keeps nothing between entries — useless for a
/// test that reopens a database.
const TEST_KEY: [u8; 32] = [0x5a; 32];

fn open_test(path: impl AsRef<Path>) -> Result<SqlcipherStore> {
    SqlcipherStore::open_with_key(path, &TEST_KEY)
}

fn sample_entry() -> HistoryEntry {
    let mut request = RequestDef::new(Method::Post, "https://example.com/things");
    request.headers.push(restbook_core::Kv::new("x-test", "1"));
    request.body = Body::Raw {
        mime: "application/json".to_owned(),
        text: "{\"ok\":true}".to_owned(),
    };

    HistoryEntry {
        id: 0,
        truncated: false,
        url: request.url.clone(),
        request,
        response: ResponseRecord {
            status: 200,
            headers: vec![("content-type".to_owned(), "application/json".to_owned())],
            body: br#"{"ok":true}"#.to_vec().into(),
            duration_ms: 12,
            received_at: chrono::Utc::now(),
            final_url: None,
            redirects: Vec::new(),
        },
        origin: Origin::default(),
    }
}

#[test]
fn roundtrips_history_through_an_encrypted_database() {
    let _guard = exclusive();

    let dir = std::env::temp_dir().join("restbook-sqlcipher-test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let store = open_test(dir.join("history.db")).unwrap();
    let id = store.append_history(&sample_entry()).unwrap();
    assert!(id > 0);

    let hits = store
        .search_history("example.com", &HistoryFilter::default(), 10)
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].status, 200);
    assert_eq!(hits[0].url, "https://example.com/things");

    // The hit is only a row; the full request comes back through
    // `get_history`, which is what a history click restores.
    let loaded = store.get_history(hits[0].id).unwrap().unwrap();
    assert_eq!(loaded.request.method, Method::Post);
    assert_eq!(loaded.request.headers.len(), 1);
    assert!(matches!(loaded.request.body, Body::Raw { .. }));
    assert_eq!(loaded.response.status, 200);
}

/// Two saved requests with the same URL are different owners, so they do not
/// share a send log. Ownership is stored on the execution and is what a
/// draft's sends are moved over to when the draft is filed.
#[test]
fn origins_scope_and_move_history_in_an_encrypted_database() {
    let _guard = exclusive();
    let dir = test_dir("restbook-sqlcipher-origin-test");
    let db = dir.join("history.db");
    let store = open_test(&db).unwrap();

    let url = "https://example.com/things";
    let mut earlier = entry_named(Method::Get, url, "things", 1_700_000_000_000);
    earlier.origin = Origin::Saved {
        node: "node-a".to_owned(),
    };
    let mut later = entry_named(Method::Get, url, "things", 1_700_000_001_000);
    later.origin = Origin::Saved {
        node: "node-a".to_owned(),
    };
    let mut sibling = entry_named(Method::Get, url, "things", 1_700_000_002_000);
    sibling.origin = Origin::Saved {
        node: "node-b".to_owned(),
    };
    let mut draft = entry_named(Method::Get, url, "things", 1_700_000_003_000);
    draft.origin = Origin::Draft { draft: 5 };
    let unowned = entry_named(Method::Get, url, "things", 1_700_000_004_000);

    let earlier_id = store.append_history(&earlier).unwrap();
    let later_id = store.append_history(&later).unwrap();
    store.append_history(&sibling).unwrap();
    store.append_history(&draft).unwrap();
    store.append_history(&unowned).unwrap();

    // The owner survives the round trip through `get_history`.
    assert_eq!(
        store.get_history(earlier_id).unwrap().unwrap().origin,
        Origin::Saved {
            node: "node-a".to_owned()
        }
    );

    let node_a = Origin::Saved {
        node: "node-a".to_owned(),
    };
    let rows = store
        .history_for_origin(&node_a, &HistoryFilter::default(), 10)
        .unwrap()
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].id, later_id, "newest first, like the URL search");

    // Ownership narrows the list; it does not hide rows from a URL search.
    assert_eq!(
        store
            .search_history("example.com", &HistoryFilter::default(), 10)
            .unwrap()
            .len(),
        5
    );

    // Filing the draft moves only its own row.
    let from = Origin::Draft { draft: 5 };
    let to = Origin::Saved {
        node: "node-c".to_owned(),
    };
    assert_eq!(store.reassign_history_origin(&from, &to).unwrap(), 1);
    assert!(store
        .history_for_origin(&from, &HistoryFilter::default(), 10)
        .unwrap()
        .unwrap()
        .is_empty());
    assert_eq!(
        store
            .history_for_origin(&to, &HistoryFilter::default(), 10)
            .unwrap()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store
            .history_for_origin(&Origin::Standalone, &HistoryFilter::default(), 10)
            .unwrap()
            .unwrap()
            .len(),
        1,
        "the unsaved send is still unowned"
    );

    // The owners are on disk, not in memory.
    drop(store);
    let reopened = open_test(&db).unwrap();
    assert_eq!(
        reopened
            .history_for_origin(&node_a, &HistoryFilter::default(), 10)
            .unwrap()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        reopened.get_history(earlier_id).unwrap().unwrap().origin,
        node_a
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Removing a send must also take its row out of the contentless search
/// index, or a later search would return an id that no longer resolves.
#[test]
fn deleting_and_clearing_sends_in_an_encrypted_database() {
    let _guard = exclusive();
    let dir = test_dir("restbook-sqlcipher-delete-test");
    let db = dir.join("history.db");
    let store = open_test(&db).unwrap();

    let a = entry_named(
        Method::Get,
        "https://example.com/one",
        "one",
        1_700_000_000_000,
    );
    let b = entry_named(
        Method::Get,
        "https://example.com/two",
        "two",
        1_700_000_001_000,
    );
    let mut owned = entry_named(
        Method::Get,
        "https://example.com/two",
        "two",
        1_700_000_002_000,
    );
    owned.origin = Origin::Saved {
        node: "node-a".to_owned(),
    };
    let a_id = store.append_history(&a).unwrap();
    let b_id = store.append_history(&b).unwrap();
    store.append_history(&owned).unwrap();

    assert!(store.delete_history(b_id).unwrap());
    assert!(
        !store.delete_history(b_id).unwrap(),
        "a second delete is a no-op"
    );
    assert!(store.get_history(b_id).unwrap().is_none());
    // The trigram index no longer returns the deleted row.
    assert_eq!(
        store
            .search_history("two", &HistoryFilter::default(), 10)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store
            .search_history("one", &HistoryFilter::default(), 10)
            .unwrap()
            .len(),
        1
    );
    assert!(store.get_history(a_id).unwrap().is_some());

    // An owner-scoped clear forgets only that owner's sends.
    assert_eq!(
        store
            .delete_history_for_origin(&Origin::Saved {
                node: "node-a".to_owned(),
            })
            .unwrap(),
        1
    );
    assert_eq!(
        store
            .search_history("", &HistoryFilter::default(), 10)
            .unwrap()
            .len(),
        1
    );

    assert_eq!(store.clear_history().unwrap(), 1);
    assert!(store
        .search_history("", &HistoryFilter::default(), 10)
        .unwrap()
        .is_empty());

    // The deletions are on disk, and the index agrees on reopen.
    drop(store);
    let reopened = open_test(&db).unwrap();
    assert!(reopened
        .search_history("", &HistoryFilter::default(), 10)
        .unwrap()
        .is_empty());
    assert!(reopened.get_history(a_id).unwrap().is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

/// A database written before ownership existed gets the columns on open and
/// its rows read as `Standalone` — the URL fallback, not lost history.
#[test]
fn an_old_database_gains_ownership_columns_on_open() {
    let _guard = exclusive();
    let dir = test_dir("restbook-sqlcipher-migration-test");
    let db = dir.join("history.db");

    let id = {
        let store = open_test(&db).unwrap();
        store.append_history(&sample_entry()).unwrap()
    };

    // Strip the feature back to the previous schema, index included: the
    // index references the columns, so SQLite refuses to drop them first.
    {
        let store = open_test(&db).unwrap();
        let conn = store
            .conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        conn.execute_batch(
            "DROP INDEX IF EXISTS executions_origin;
                 ALTER TABLE executions DROP COLUMN origin_id;
                 ALTER TABLE executions DROP COLUMN origin_kind;",
        )
        .expect("the bundled SQLite supports DROP COLUMN");
    }

    let store = open_test(&db).unwrap();
    assert_eq!(
        store.get_history(id).unwrap().unwrap().origin,
        Origin::Standalone
    );
    assert_eq!(
        store
            .history_for_origin(&Origin::Standalone, &HistoryFilter::default(), 10)
            .unwrap()
            .unwrap()
            .len(),
        1
    );

    // New sends on the migrated database are owned normally.
    let mut owned = sample_entry();
    owned.origin = Origin::Saved {
        node: "node-after".to_owned(),
    };
    let owned_id = store.append_history(&owned).unwrap();
    assert_eq!(
        store.get_history(owned_id).unwrap().unwrap().origin,
        Origin::Saved {
            node: "node-after".to_owned()
        }
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn trims_the_oldest_executions_and_rebuilds_the_index() {
    let _guard = exclusive();
    let dir = test_dir("restbook-sqlcipher-trim-test");
    let store = open_test(dir.join("history.db")).unwrap();

    for index in 0..20 {
        let url = format!("https://example.com/item/{index}");
        store
            .append_history(&entry_named(
                Method::Get,
                &url,
                "item",
                1_700_000_000_000 + index * 1_000,
            ))
            .unwrap();
    }
    assert_eq!(
        store
            .search_history("example.com", &HistoryFilter::default(), 100)
            .unwrap()
            .len(),
        20
    );

    // 20 rows with a cap of 10 trims to the low-water mark of 9.
    assert_eq!(store.trim_history(10).unwrap(), 11);
    // The indexed query and the LIKE scan must agree: the contentless FTS
    // table was rebuilt, not left pointing at deleted executions.
    assert_eq!(
        store
            .search_history("example.com", &HistoryFilter::default(), 100)
            .unwrap()
            .len(),
        9
    );
    assert_eq!(
        store
            .search_history("example", &HistoryFilter::default(), 100)
            .unwrap()
            .len(),
        9
    );

    // The newest survive and the oldest are gone. Indices 0..=10 were the
    // eleven trimmed; 11..=19 remain.
    assert_eq!(
        store
            .search_history("item/19", &HistoryFilter::default(), 10)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store
            .search_history("item/11", &HistoryFilter::default(), 10)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store
            .search_history("item/10", &HistoryFilter::default(), 10)
            .unwrap()
            .len(),
        0
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn retention_by_age_trims_executions_before_the_cutoff() {
    let _guard = exclusive();
    let dir = test_dir("restbook-sqlcipher-age-trim-test");
    let store = open_test(dir.join("history.db")).unwrap();

    let day_ms = 86_400_000_i64;
    let now_ms = 1_700_000_000_000_i64;
    store
        .append_history(&entry_named(
            Method::Get,
            "https://example.com/old",
            "old",
            now_ms - 30 * day_ms,
        ))
        .unwrap();
    store
        .append_history(&entry_named(
            Method::Get,
            "https://example.com/new",
            "new",
            now_ms,
        ))
        .unwrap();

    // A seven-day window keeps the send from today and drops the month-old one.
    let cutoff = chrono::DateTime::from_timestamp_millis(now_ms - 7 * day_ms).unwrap();
    assert_eq!(store.trim_history_older_than(cutoff).unwrap(), 1);

    let urls: Vec<String> = store
        .search_history("example.com", &HistoryFilter::default(), 100)
        .unwrap()
        .into_iter()
        .map(|hit| hit.url)
        .collect();
    assert_eq!(urls, ["https://example.com/new"]);

    // The contentless index was rebuilt with the rows, so it no longer answers
    // for the trimmed execution.
    assert!(store
        .search_history("old", &HistoryFilter::default(), 100)
        .unwrap()
        .is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn retention_forecast_counts_executions_past_either_limit() {
    let _guard = exclusive();
    let dir = test_dir("restbook-sqlcipher-retention-forecast-test");
    let store = open_test(dir.join("history.db")).unwrap();

    let day_ms = 86_400_000_i64;
    let now_ms = 1_700_000_000_000_i64;
    for index in 0..12 {
        let url = format!("https://example.com/item/{index}");
        store
            .append_history(&entry_named(
                Method::Get,
                &url,
                "item",
                now_ms + index * 1_000,
            ))
            .unwrap();
    }

    // Twelve sends, keep ten: two fall outside the newest ten.
    assert_eq!(store.history_retention(10, None).unwrap(), 2);
    assert_eq!(store.history_retention(100, None).unwrap(), 0);

    // A cutoff after every send would remove them all by age.
    let future = chrono::DateTime::from_timestamp_millis(now_ms + 10 * day_ms).unwrap();
    assert_eq!(store.history_retention(100, Some(future)).unwrap(), 12);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_body_over_the_cap_is_stored_truncated_and_marked() {
    let _guard = exclusive();
    let dir = test_dir("restbook-sqlcipher-body-cap-test");
    let db = dir.join("history.db");
    let cap = restbook_core::store::MAX_STORED_BODY_BYTES;

    let id = {
        let store = open_test(&db).unwrap();
        let mut entry = sample_entry();
        entry.response.body = vec![b'x'; cap + 4_096].into();
        let id = store.append_history(&entry).unwrap();
        let loaded = store.get_history(id).unwrap().unwrap();
        assert!(loaded.truncated, "the entry should be marked truncated");
        assert_eq!(loaded.response.body.len(), cap);
        id
    };

    // The flag and the cut survive a reopen: a later session must not read the
    // short body as the whole response.
    let reopened = open_test(&db).unwrap();
    let loaded = reopened.get_history(id).unwrap().unwrap();
    assert!(loaded.truncated);
    assert_eq!(loaded.response.body.len(), cap);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn search_matches_text_in_the_response_body() {
    let _guard = exclusive();
    let dir = test_dir("restbook-sqlcipher-body-search-test");
    let db = dir.join("history.db");
    {
        let store = open_test(&db).unwrap();
        let mut entry = sample_entry();
        entry.response.body = br#"{"note":"arctic quokka marker"}"#.to_vec().into();
        store.append_history(&entry).unwrap();
    }

    // Reopened: the body text was indexed on insert and the index survived.
    let store = open_test(&db).unwrap();
    let hits = store
        .search_history("quokka", &HistoryFilter::default(), 10)
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert!(store
        .search_history("gibberish", &HistoryFilter::default(), 10)
        .unwrap()
        .is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pages_continue_after_the_last_row_and_ignore_a_later_write() {
    let _guard = exclusive();
    let dir = test_dir("restbook-sqlcipher-pagination-test");
    let store = open_test(dir.join("history.db")).unwrap();

    let base = 1_700_000_000_000_i64;
    for index in 0..5 {
        let url = format!("https://example.com/p{index}");
        store
            .append_history(&entry_named(Method::Get, &url, "p", base + index * 1_000))
            .unwrap();
    }

    let first = store
        .search_history_page("example.com", &HistoryFilter::default(), 2, None)
        .unwrap();
    assert_eq!(first.len(), 2);
    let cursor = HistoryCursor {
        at_millis: chrono::DateTime::parse_from_rfc3339(&first[1].at)
            .unwrap()
            .timestamp_millis(),
        id: first[1].id,
    };

    // A send that lands between pages must not shift the second page, which is
    // the point of a keyset cursor over an offset.
    store
        .append_history(&entry_named(
            Method::Get,
            "https://example.com/new",
            "new",
            base + 10_000,
        ))
        .unwrap();

    let second = store
        .search_history_page("example.com", &HistoryFilter::default(), 2, Some(cursor))
        .unwrap();
    assert_eq!(second.len(), 2);
    assert!(second.iter().all(|hit| hit.id < first[1].id));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn filters_narrow_the_index_and_the_scan_alike() {
    let _guard = exclusive();
    let dir = test_dir("restbook-sqlcipher-filter-test");
    let db = dir.join("history.db");
    let base = 1_700_000_000_000;

    {
        let store = open_test(&db).unwrap();
        for (method, status, at_ms) in [
            (Method::Get, 200, base),
            (Method::Post, 404, base + 1_000),
            (Method::Get, 500, base + 2_000),
        ] {
            let mut item = entry_named(
                method,
                &format!("https://example.com/{}", method.as_str().to_lowercase()),
                "thing",
                at_ms,
            );
            item.response.status = status;
            store.append_history(&item).unwrap();
        }

        // A query of three or more characters takes the FTS path; an empty
        // one takes the LIKE scan. Filters have to work on both.
        let get = HistoryFilter {
            methods: vec!["get".to_owned()],
            ..Default::default()
        };
        assert_eq!(store.search_history("example", &get, 10).unwrap().len(), 2);

        let client_error = HistoryFilter {
            status_classes: vec![4],
            ..Default::default()
        };
        assert_eq!(
            store.search_history("", &client_error, 10).unwrap().len(),
            1
        );

        let recent = HistoryFilter {
            since: Some(chrono::DateTime::from_timestamp_millis(base + 1_000).unwrap()),
            ..Default::default()
        };
        assert_eq!(store.search_history("", &recent, 10).unwrap().len(), 2);
    }

    // The narrowing is storage-side, so it survives a reopen.
    let reopened = open_test(&db).unwrap();
    let get = HistoryFilter {
        methods: vec!["GET".to_owned()],
        ..Default::default()
    };
    assert_eq!(reopened.search_history("", &get, 10).unwrap().len(), 2);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn roundtrips_a_workspace_through_an_encrypted_database() {
    let _guard = exclusive();

    let dir = std::env::temp_dir().join("restbook-sqlcipher-workspace-test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let db = dir.join("history.db");
    {
        let store = open_test(&db).unwrap();
        store
            .save_environment(&Environment {
                name: "dev".to_owned(),
                vars: vec![Kv::new("host", "localhost")],
            })
            .unwrap();
        store
            .save_collection(&Collection {
                items: vec![CollectionItem::Request(SavedRequest {
                    id: "req-1".to_owned(),
                    name: "List".to_owned(),
                    request: RequestDef::new(Method::Get, "https://example.com/things"),
                })],
                ..Collection::new("col-1", "Example")
            })
            .unwrap();
        store.set_active_environment(Some("dev")).unwrap();
        store.save_globals(&[Kv::new("token", "abc")]).unwrap();
    }

    // Reopen so the roundtrip goes through the encrypted file, not memory.
    let store = open_test(&db).unwrap();

    let environments = store.environments().unwrap();
    assert_eq!(environments.len(), 1);
    assert_eq!(environments[0].name, "dev");
    assert_eq!(environments[0].vars[0].value, "localhost");

    let collections = store.collections().unwrap();
    assert_eq!(collections.len(), 1);
    assert_eq!(collections[0].name, "Example");
    assert!(matches!(
        &collections[0].items[0],
        CollectionItem::Request(request) if request.request.url == "https://example.com/things"
    ));

    assert_eq!(store.active_environment().unwrap().as_deref(), Some("dev"));
    assert_eq!(store.globals().unwrap()[0].key, "token");
}

#[test]
fn roundtrips_drafts_through_an_encrypted_database() {
    let _guard = exclusive();

    let dir = std::env::temp_dir().join("restbook-sqlcipher-drafts-test");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let db = dir.join("history.db");
    let id = {
        let store = open_test(&db).unwrap();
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

    // Reopen so the roundtrip goes through the encrypted file, not memory.
    let store = open_test(&db).unwrap();
    let drafts = store.drafts().unwrap();
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].id, id);
    assert_eq!(drafts[0].request.method, Method::Post);
    assert_eq!(drafts[0].request.url, "https://example.com/drafts");

    store.delete_draft(id).unwrap();
    assert!(store.drafts().unwrap().is_empty());
}

/// An entry with a controlled name, method, and timestamp, so the search
/// tests can order and label their rows without depending on `Utc::now`.
fn entry_named(method: Method, url: &str, name: &str, at_ms: i64) -> HistoryEntry {
    let mut request = RequestDef::new(method, url);
    request.name = name.to_owned();
    HistoryEntry {
        id: 0,
        truncated: false,
        url: url.to_owned(),
        request,
        response: ResponseRecord {
            status: 200,
            headers: Vec::new(),
            body: b"ok".to_vec().into(),
            duration_ms: 1,
            received_at: chrono::DateTime::from_timestamp_millis(at_ms).unwrap(),
            final_url: None,
            redirects: Vec::new(),
        },
        origin: Origin::default(),
    }
}

fn test_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn search_finds_a_substring_in_the_middle_of_a_url() {
    let _guard = exclusive();
    let dir = test_dir("restbook-sqlcipher-fts-substring-test");

    let store = open_test(dir.join("history.db")).unwrap();
    store
        .append_history(&entry_named(
            Method::Get,
            "https://api.example.com/users/42",
            "fetch user",
            1_700_000_000_000,
        ))
        .unwrap();

    // Neither of these is a prefix of the URL, which is the shape `LIKE
    // '%q%'` supported and the trigram index has to reproduce.
    assert_eq!(
        store
            .search_history("example.co", &HistoryFilter::default(), 10)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store
            .search_history("users", &HistoryFilter::default(), 10)
            .unwrap()
            .len(),
        1
    );
    // The trigram tokenizer folds ASCII case, which is what `lower() LIKE`
    // did before; a mixed-case query has to keep matching.
    assert_eq!(
        store
            .search_history("USERS", &HistoryFilter::default(), 10)
            .unwrap()
            .len(),
        1
    );
    assert!(store
        .search_history("nothing-here", &HistoryFilter::default(), 10)
        .unwrap()
        .is_empty());
}

#[test]
fn search_keeps_matching_short_queries() {
    let _guard = exclusive();
    let dir = test_dir("restbook-sqlcipher-fts-short-test");

    let store = open_test(dir.join("history.db")).unwrap();
    store
        .append_history(&entry_named(
            Method::Get,
            "https://api.example.com/users/42",
            "fetch user",
            1_700_000_000_000,
        ))
        .unwrap();

    // Two characters cannot be indexed by a trigram tokenizer, so this hit
    // can only come from the `LIKE` fallback.
    let hits = store
        .search_history("us", &HistoryFilter::default(), 10)
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].url, "https://api.example.com/users/42");
}

#[test]
fn search_treats_quotes_in_the_query_as_text() {
    let _guard = exclusive();
    let dir = test_dir("restbook-sqlcipher-fts-quotes-test");

    let store = open_test(dir.join("history.db")).unwrap();
    store
        .append_history(&entry_named(
            Method::Get,
            "https://example.com/q?text=said \"hi\" now",
            "quoted",
            1_700_000_000_000,
        ))
        .unwrap();

    // An unescaped `"` is an FTS5 phrase delimiter; escaped it is just text.
    let hits = store
        .search_history("said \"hi", &HistoryFilter::default(), 10)
        .unwrap();
    assert_eq!(hits.len(), 1);

    // A lone quote is under three characters, so it exercises the fallback.
    assert_eq!(
        store
            .search_history("\"", &HistoryFilter::default(), 10)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn search_matches_method_and_name() {
    let _guard = exclusive();
    let dir = test_dir("restbook-sqlcipher-fts-method-name-test");

    let store = open_test(dir.join("history.db")).unwrap();
    store
        .append_history(&entry_named(
            Method::Patch,
            "https://api.example.com/widgets",
            "Create Widget",
            1_700_000_000_000,
        ))
        .unwrap();

    assert_eq!(
        store
            .search_history("widget", &HistoryFilter::default(), 10)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store
            .search_history("patc", &HistoryFilter::default(), 10)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn search_survives_reopening_the_database() {
    let _guard = exclusive();
    let dir = test_dir("restbook-sqlcipher-fts-reopen-test");
    let db = dir.join("history.db");

    {
        let store = open_test(&db).unwrap();
        for index in 0..3 {
            store
                .append_history(&entry_named(
                    Method::Get,
                    &format!("https://api.example.com/items/{index}"),
                    "item",
                    1_700_000_000_000 + index,
                ))
                .unwrap();
        }
    }

    // Each open runs the one-time backfill check; a second open must not
    // index the same executions again, or hits would multiply.
    for _ in 0..2 {
        let store = open_test(&db).unwrap();
        assert_eq!(
            store
                .search_history("example.co", &HistoryFilter::default(), 10)
                .unwrap()
                .len(),
            3
        );
    }

    // Hits written after a reopen are indexed on insert, not only by the
    // backfill, and come back newest first.
    let store = open_test(&db).unwrap();
    store
        .append_history(&entry_named(
            Method::Get,
            "https://api.example.com/items/newest",
            "item",
            1_700_000_100_000,
        ))
        .unwrap();
    let hits = store
        .search_history("example.co", &HistoryFilter::default(), 10)
        .unwrap();
    assert_eq!(hits.len(), 4);
    assert_eq!(hits[0].url, "https://api.example.com/items/newest");
}

#[test]
fn history_fts_index_is_available_and_in_sync() {
    let _guard = exclusive();
    let dir = test_dir("restbook-sqlcipher-fts-sync-test");
    let db = dir.join("history.db");

    let store = open_test(&db).unwrap();
    // The bundled SQLCipher has FTS5 with the trigram tokenizer. If this
    // ever fails, the store still works but search is back on the scan.
    assert!(store.fts, "FTS5 trigram is unavailable in this build");

    for index in 0..3 {
        store
            .append_history(&entry_named(
                Method::Get,
                &format!("https://api.example.com/items/{index}"),
                "item",
                1_700_000_000_000 + index,
            ))
            .unwrap();
    }

    // One index row per execution, keyed by the execution id.
    let conn = store.conn.lock().unwrap();
    let executions: i64 = conn
        .query_row("SELECT count(*) FROM executions", [], |row| row.get(0))
        .unwrap();
    let indexed: i64 = conn
        .query_row("SELECT count(*) FROM history_fts", [], |row| row.get(0))
        .unwrap();
    assert_eq!(indexed, executions);
}

/// The database file is app-owned and holds every request and response, so
/// it is `0600` and its directory `0700` where the platform has a mode.
#[cfg(unix)]
#[test]
fn the_database_and_its_directory_are_private() {
    use std::os::unix::fs::PermissionsExt as _;

    let _guard = exclusive();
    let root = std::env::temp_dir().join("restbook-sqlcipher-private-test");
    let _ = std::fs::remove_dir_all(&root);
    let db = root.join("nested").join("history.db");

    let _store = open_test(&db).unwrap();

    let dir_mode = std::fs::metadata(db.parent().unwrap())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    let file_mode = std::fs::metadata(&db).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700, "the database directory should be private");
    assert_eq!(file_mode, 0o600, "the database should be private");
}

/// A body large enough to compress is stored zstd-compressed, and reading it
/// back returns the exact original bytes, not a lossy preview.
#[test]
fn a_compressible_body_roundtrips_byte_for_byte() {
    let _guard = exclusive();
    let dir = test_dir("restbook-sqlcipher-codec-test");
    let store = open_test(dir.join("history.db")).unwrap();

    let original = b"A".repeat(64 * 1024);
    let mut entry = sample_entry();
    entry.response.body = original.clone().into();
    let id = store.append_history(&entry).unwrap();

    let (codec, stored_len): (String, i64) = {
        let conn = store
            .conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        conn.query_row(
            "SELECT body_codec, length(body) FROM executions WHERE id = ?1",
            rusqlite::params![id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
    };
    assert_eq!(codec, "zstd");
    assert!(
        stored_len < original.len() as i64,
        "a repetitive body should shrink on disk"
    );

    let loaded = store.get_history(id).unwrap().unwrap();
    assert_eq!(loaded.response.body.as_bytes(), original.as_slice());

    // The size on the row is the real body length, not the compressed one.
    let hit = &store
        .search_history("example.com", &HistoryFilter::default(), 10)
        .unwrap()[0];
    assert_eq!(hit.size_bytes, Some(original.len() as u64));

    let _ = std::fs::remove_dir_all(&dir);
}

/// A row written before bodies moved out of the JSON blob keeps its base64 body
/// readable, and a database can hold it beside a newly written compressed row.
#[test]
fn a_mixed_database_reads_legacy_and_codec_bodies() {
    let _guard = exclusive();
    let dir = test_dir("restbook-sqlcipher-mixed-test");
    let store = open_test(dir.join("history.db")).unwrap();

    let legacy_body = b"legacy bytes";
    let legacy_response = serde_json::json!({
        "status": 201,
        "headers": [],
        "body_b64": BASE64.encode(legacy_body),
        "duration_ms": 5,
        "received_at": 1_700_000_000_000i64,
    })
    .to_string();

    let legacy_id = {
        let conn = store
            .conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        conn.execute(
            "INSERT INTO requests (method, url, url_key, name, body, request_json, updated_at)
             VALUES ('GET', 'https://old.example/legacy', 'GET https://old.example/legacy', '', 'null', '', 0)",
            [],
        )
        .unwrap();
        let request_id = conn.last_insert_rowid();
        // A pre-codec row: `body` and `body_codec` keep their defaults.
        conn.execute(
            "INSERT INTO executions
                 (request_id, status, duration_ms, size_bytes, received_at, response,
                  origin_kind, origin_id)
             VALUES (?1, 201, 5, ?2, 1700000000000, ?3, 'standalone', '')",
            rusqlite::params![request_id, legacy_body.len() as i64, legacy_response],
        )
        .unwrap();
        conn.last_insert_rowid()
    };

    let mut fresh = sample_entry();
    fresh.url = "https://new.example/fresh".to_owned();
    fresh.request.url = fresh.url.clone();
    fresh.response.body = b"B".repeat(16 * 1024).into();
    let fresh_id = store.append_history(&fresh).unwrap();

    let legacy = store.get_history(legacy_id).unwrap().unwrap();
    assert_eq!(legacy.response.status, 201);
    assert_eq!(legacy.response.body.as_bytes(), legacy_body);

    let fresh = store.get_history(fresh_id).unwrap().unwrap();
    assert_eq!(fresh.response.body.as_bytes(), b"B".repeat(16 * 1024));

    let _ = std::fs::remove_dir_all(&dir);
}

/// The storage readout reports how many sends are stored, the largest body, and
/// the database file size, without reading any body.
#[test]
fn history_stats_reports_size_count_and_largest() {
    let _guard = exclusive();
    let dir = test_dir("restbook-sqlcipher-stats-test");
    let store = open_test(dir.join("history.db")).unwrap();

    let mut small = sample_entry();
    small.response.body = b"tiny".to_vec().into();
    store.append_history(&small).unwrap();

    let mut large = sample_entry();
    large.url = "https://example.com/large".to_owned();
    large.request.url = large.url.clone();
    large.response.body = vec![0u8; 4096].into();
    store.append_history(&large).unwrap();

    let stats = store.history_stats().unwrap();
    assert_eq!(stats.executions, 2);
    assert_eq!(stats.largest_response_bytes, 4096);
    assert!(stats.database_bytes.unwrap() > 0);

    let _ = std::fs::remove_dir_all(&dir);
}
