//! Experimental spaces (2.4.3 `server/test/space-store.test.ts` and `server/test/space.test.ts`): sync pages,
//! cursors, floors, restarts, subscriptions on event streams, the shared catch-up batch, unsubscribing, purges, and
//! the five routes over HTTP.
//!
//! Upstream's tests that pause a write between its commit and its sends, or a stream in the middle of a catch-up, check
//! interleavings this store does not have: a write and its sends, and a subscribe's whole catch-up, happen under one
//! lock, and sending to a stream never waits. Their outcome (each space's changes in revision order, none missed or
//! repeated) is checked by the tests below.

mod common;

use std::collections::HashMap;
use std::sync::Arc;

use oc_backend::spaces::{BATCH_SIZE, PURGE_INTERVAL, SpaceStore};
use oc_server::generated::SpacePage;
use oc_storage::Database;
use oc_storage::space::{self as rows, Change};
use serde_json::{Value, json};
use tokio::sync::mpsc;

fn range(count: usize) -> std::ops::Range<usize> {
    0..count
}

fn change(space: &str, key: &str, value: Option<&str>) -> Change {
    Change { space: space.into(), key: key.into(), value: value.map(String::from) }
}

/// Writes the changes to one space, and returns its head (revision, cursor).
fn write(store: &SpaceStore, space: &str, changes: &[(String, Option<String>)]) -> (i64, String) {
    let changes: Vec<Change> =
        changes.iter().map(|(key, value)| Change { space: space.into(), key: key.clone(), value: value.clone() }).collect();
    let head = store.write(&changes).unwrap().remove(0);
    assert_eq!(head.space, space);
    (head.revision, head.cursor)
}

fn set(store: &SpaceStore, space: &str, key: &str, value: &str) -> (i64, String) {
    write(store, space, &[(key.into(), Some(value.into()))])
}

fn del(store: &SpaceStore, space: &str, key: &str) -> (i64, String) {
    write(store, space, &[(key.into(), None)])
}

fn fill(store: &SpaceStore, space: &str, count: usize) {
    let changes: Vec<(String, Option<String>)> = range(count).map(|i| (format!("k{i}"), Some(i.to_string()))).collect();
    write(store, space, &changes);
}

fn page_json(page: &SpacePage) -> Value {
    serde_json::to_value(page).unwrap()
}

/// The page of a sync of one space alone, which always gets one.
fn sync_one(store: &SpaceStore, space: &str, cursor: Option<&str>) -> Value {
    let pages = store.sync(&[(space.into(), cursor.map(String::from))]).unwrap();
    page_json(&pages[0])
}

/// Every page of a sync from `cursor`, following `next`.
fn sync_all(store: &SpaceStore, space: &str, cursor: Option<&str>) -> Vec<Value> {
    let mut pages = vec![sync_one(store, space, cursor)];
    while let Some(next) = pages.last().unwrap()["next"].as_str().map(String::from) {
        pages.push(sync_one(store, space, Some(&next)));
    }
    pages
}

/// A client applying sync pages as the API describes: a delta's entries and deletions at once, a snapshot's entries
/// at once, and the keys none of a snapshot's pages held removed after its last one, the page without `next` or the
/// one before a delta.
#[derive(Default)]
struct Follower {
    state: HashMap<String, String>,
    snapshot: Option<std::collections::HashSet<String>>,
}

impl Follower {
    fn with(state: HashMap<String, String>) -> Self {
        Follower { state, snapshot: None }
    }

    fn finish(&mut self) {
        if let Some(snapshot) = self.snapshot.take() {
            self.state.retain(|key, _| snapshot.contains(key));
        }
    }

    fn apply(&mut self, page: &Value) {
        let delta = page["type"] == "delta";
        if delta {
            self.finish();
        }
        for entry in page["entries"].as_array().unwrap() {
            self.state.insert(entry["key"].as_str().unwrap().into(), entry["value"].as_str().unwrap().into());
        }
        if delta {
            for key in page["deleted"].as_array().unwrap() {
                self.state.remove(key.as_str().unwrap());
            }
        } else {
            let snapshot = self.snapshot.get_or_insert_with(Default::default);
            for entry in page["entries"].as_array().unwrap() {
                snapshot.insert(entry["key"].as_str().unwrap().into());
            }
        }
        if page.get("next").is_none() {
            self.finish();
        }
    }
}

fn apply_pages(pages: &[Value], state: HashMap<String, String>) -> HashMap<String, String> {
    let mut client = Follower::with(state);
    for page in pages {
        client.apply(page);
    }
    client.state
}

fn apply_event(state: &mut HashMap<String, String>, event: &Value) {
    match event["type"].as_str().unwrap() {
        "experimental.space.updated" => {
            state.insert(event["data"]["key"].as_str().unwrap().into(), event["data"]["value"].as_str().unwrap().into());
        }
        "experimental.space.deleted" => {
            state.remove(event["data"]["key"].as_str().unwrap());
        }
        _ => {}
    }
}

fn current(store: &SpaceStore, space: &str) -> HashMap<String, String> {
    apply_pages(&sync_all(store, space, None), HashMap::new())
}

/// The events a stream has been sent so far, as `{type, data}`.
fn take(rx: &mut mpsc::UnboundedReceiver<Value>) -> Vec<Value> {
    let mut out = vec![];
    while let Ok(event) = rx.try_recv() {
        assert!(event["id"].as_str().unwrap().starts_with("evt_"), "{event}");
        assert!(event["created"].is_i64(), "{event}");
        out.push(json!({ "type": event["type"], "data": event["data"] }));
    }
    out
}

fn updated(space: &str, key: &str, value: &str, revision: i64) -> Value {
    json!({ "type": "experimental.space.updated", "data": { "space": space, "key": key, "value": value, "revision": revision } })
}

fn deleted(space: &str, key: &str, revision: i64) -> Value {
    json!({ "type": "experimental.space.deleted", "data": { "space": space, "key": key, "revision": revision } })
}

fn resync(space: &str) -> Value {
    json!({ "type": "experimental.space.resync", "data": { "space": space } })
}

fn subscribe(store: &SpaceStore, stream: &str, spaces: &[(&str, &str)]) -> bool {
    let spaces: Vec<(String, String)> = spaces.iter().map(|(s, c)| (s.to_string(), c.to_string())).collect();
    store.subscribe(stream, &spaces).unwrap()
}

fn store() -> (SpaceStore, Database) {
    let db = Database::memory().unwrap();
    (SpaceStore::new(db.clone()), db)
}

#[test]
fn syncs_a_space_in_pages_live_rows_up_to_the_starting_head_then_a_delta_of_what_changed_meanwhile() {
    let (store, _) = store();
    let count = BATCH_SIZE + 10;
    fill(&store, "big", count);
    let epoch = store.epoch();

    let first = sync_one(&store, "big", None);
    assert_eq!(
        [&first["type"], &first["revision"], &json!(first["entries"].as_array().unwrap().len()), &first["cursor"], &first["next"]],
        [&json!("snapshot"), &json!(BATCH_SIZE), &json!(BATCH_SIZE), &json!(format!("{epoch}.{BATCH_SIZE}")), &json!(format!("{epoch}.{BATCH_SIZE}.{count}"))]
    );
    // Between pages: a delete and a rewrite of keys the first page held, and of keys the second would hold.
    del(&store, "big", "k0");
    set(&store, "big", "k1", "new");
    set(&store, "big", &format!("k{}", BATCH_SIZE + 5), "new");
    del(&store, "big", &format!("k{}", BATCH_SIZE + 6));

    let second = sync_one(&store, "big", first["next"].as_str());
    // The rest of the keys up to the starting head, without the two changed meanwhile.
    let entries: Vec<Value> = range(10)
        .filter(|i| *i != 5 && *i != 6)
        .map(|i| json!({ "key": format!("k{}", BATCH_SIZE + i), "value": (BATCH_SIZE + i).to_string() }))
        .collect();
    assert_eq!(
        second,
        json!({ "type": "snapshot", "space": "big", "epoch": epoch, "revision": count, "entries": entries,
                "cursor": format!("{epoch}.{count}"), "next": format!("{epoch}.{count}") })
    );
    let third = sync_one(&store, "big", second["next"].as_str());
    assert_eq!(
        third,
        json!({ "type": "delta", "space": "big", "epoch": epoch, "revision": count + 4,
                "entries": [{ "key": "k1", "value": "new" }, { "key": format!("k{}", BATCH_SIZE + 5), "value": "new" }],
                "cursor": format!("{epoch}.{}", count + 4), "deleted": ["k0", format!("k{}", BATCH_SIZE + 6)] })
    );

    // Every page's cursor resumes: what the pages up to it hold, then a sync from it, is the current state.
    let now = current(&store, "big");
    assert!(!now.contains_key("k0"));
    let mut held = Follower::default();
    for page in [&first, &second, &third] {
        held.apply(page);
        let resumed = sync_all(&store, "big", page["cursor"].as_str());
        assert!(resumed.iter().all(|p| p["type"] != "snapshot"));
        assert_eq!(apply_pages(&resumed, held.state.clone()), now);
    }
}

#[test]
fn a_snapshot_reads_no_tombstones_and_its_last_page_reports_the_head_it_started_from() {
    let (store, _) = store();
    fill(&store, "big", BATCH_SIZE + 1);
    del(&store, "big", "k0");
    let page = sync_one(&store, "big", None);
    assert_eq!(page["type"], "snapshot");
    assert_eq!(page["revision"], json!(BATCH_SIZE + 2));
    assert_eq!(page["entries"].as_array().unwrap().len(), BATCH_SIZE);
    assert!(page.get("next").is_none());
    assert!(!page["entries"].as_array().unwrap().iter().any(|e| e["key"] == "k0"));
}

#[test]
fn syncs_each_space_from_its_cursor_final_values_and_deletions_else_a_snapshot() {
    let (store, _) = store();
    set(&store, "app", "kept", "v1");
    set(&store, "app", "churn", "1");
    set(&store, "app", "doomed", "true");
    set(&store, "other", "x", "y");

    // While the client is away: repeated updates, a delete, a delete repeated, and a delete then re-set.
    set(&store, "app", "churn", "2");
    set(&store, "app", "churn", "3");
    del(&store, "app", "doomed");
    del(&store, "app", "doomed");
    del(&store, "app", "never-set");
    set(&store, "app", "back", "a");
    del(&store, "app", "back");
    set(&store, "app", "back", "b");

    let epoch = store.epoch();
    let page = |space: &str, cursor: Option<&str>| sync_one(&store, space, cursor);
    let c = |r: &str| format!("{epoch}.{r}");
    assert_eq!(
        page("app", Some(&c("3"))),
        json!({ "type": "delta", "space": "app", "epoch": epoch, "revision": 9,
                "entries": [{ "key": "churn", "value": "3" }, { "key": "back", "value": "b" }],
                "cursor": c("9"), "deleted": ["doomed"] })
    );
    let empty = |space: &str, revision: i64| {
        json!({ "type": "delta", "space": space, "epoch": epoch, "revision": revision, "entries": [],
                "cursor": format!("{epoch}.{revision}"), "deleted": [] })
    };
    assert_eq!(page("other", Some(&c("1"))), empty("other", 1));
    assert_eq!(page("zero", Some(&c("0"))), empty("zero", 0));
    assert_eq!(page("app", Some(&c("9"))), empty("app", 9));
    let snapshot = |space: &str| json!({ "type": "snapshot", "space": space, "epoch": epoch, "revision": 0, "entries": [], "cursor": c("0") });
    // No cursor, a revision this database never issued, another database's epoch, and one that does not parse.
    assert_eq!(page("fresh", None), snapshot("fresh"));
    assert_eq!(page("ahead", Some(&c("9"))), snapshot("ahead"));
    assert_eq!(
        page("app", Some("another-database.9")),
        json!({ "type": "snapshot", "space": "app", "epoch": epoch, "revision": 9,
                "entries": [{ "key": "kept", "value": "v1" }, { "key": "churn", "value": "3" }, { "key": "back", "value": "b" }],
                "cursor": c("9") })
    );
    assert_eq!(page("app", Some(&c("x")))["type"], "snapshot");
    assert_eq!(page("app", Some(&c("1.9.9")))["type"], "snapshot");
}

#[test]
fn a_cursor_below_the_spaces_floor_gets_a_snapshot_and_one_at_or_above_it_a_delta_after_a_restart_too() {
    let (before, db) = store();
    for key in ["a", "b", "c", "d"] {
        set(&before, "app", key, key);
    }
    // With a limit of 2, the third delete purges the first tombstone, at revision 5.
    for key in ["a", "b", "c"] {
        db.with(|c| rows::remove(c, "app", key)).unwrap();
    }
    rows::purge(&db, "app", 2).unwrap();

    let store = SpaceStore::new(db.clone());
    let epoch = store.epoch();
    // A delta from 4 could no longer report that a was deleted.
    assert_eq!(
        sync_one(&store, "app", Some(&format!("{epoch}.4"))),
        json!({ "type": "snapshot", "space": "app", "epoch": epoch, "revision": 7, "entries": [{ "key": "d", "value": "d" }],
                "cursor": format!("{epoch}.7") })
    );
    let delta = |deleted: Value| {
        json!({ "type": "delta", "space": "app", "epoch": epoch, "revision": 7, "entries": [], "cursor": format!("{epoch}.7"),
                "deleted": deleted })
    };
    assert_eq!(sync_one(&store, "app", Some(&format!("{epoch}.5"))), delta(json!(["b", "c"])));
    assert_eq!(sync_one(&store, "app", Some(&format!("{epoch}.6"))), delta(json!(["c"])));
}

#[test]
fn a_delta_page_whose_deletions_were_purged_meanwhile_comes_back_as_a_snapshot() {
    let (store, db) = store();
    // The client holds k0 to k9, at revision 10.
    fill(&store, "app", 10);
    let held: HashMap<String, String> = range(10).map(|i| (format!("k{i}"), i.to_string())).collect();
    // Then come a full page of new keys and two tombstones.
    let changes: Vec<(String, Option<String>)> = range(BATCH_SIZE).map(|i| (format!("u{i}"), Some(i.to_string()))).collect();
    write(&store, "app", &changes);
    db.with(|c| rows::remove(c, "app", "k0")).unwrap();
    db.with(|c| rows::remove(c, "app", "k1")).unwrap();

    let first = sync_one(&store, "app", Some(&format!("{}.10", store.epoch())));
    // Before the next page, a third delete purges k0's tombstone with a limit of 2.
    db.with(|c| rows::remove(c, "app", "k2")).unwrap();
    rows::purge(&db, "app", 2).unwrap();
    let rest = sync_all(&store, "app", first["next"].as_str());
    let pages: Vec<Value> = std::iter::once(first).chain(rest).collect();
    let head = BATCH_SIZE + 13;
    let shape: Vec<Value> =
        pages.iter().map(|p| json!([p["type"], p["revision"], p["entries"].as_array().unwrap().len()])).collect();
    assert_eq!(
        shape,
        vec![
            json!(["delta", BATCH_SIZE + 10, BATCH_SIZE]),
            // k3 to k9, then the new keys, up to the head when the snapshot started.
            json!(["snapshot", BATCH_SIZE + 3, BATCH_SIZE]),
            json!(["snapshot", head, 7]),
        ]
    );
    let after = apply_pages(&pages, held);
    assert!(!after.contains_key("k0"));
    assert_eq!(after, current(&store, "app"));
}

#[test]
fn a_restarted_store_resumes_revisions_and_sync_from_storage_alone() {
    let (before, db) = store();
    set(&before, "app", "k", "a");
    set(&before, "app", "k", "b");
    del(&before, "app", "k");

    // A new process over the same database. Its first write must not reuse a revision, even the tombstone's.
    let after = SpaceStore::new(db.clone());
    assert_eq!(after.epoch(), before.epoch());
    set(&after, "app", "j", "c");
    let epoch = after.epoch();
    assert_eq!(
        sync_one(&after, "app", Some(&format!("{epoch}.1"))),
        json!({ "type": "delta", "space": "app", "epoch": epoch, "revision": 4, "entries": [{ "key": "j", "value": "c" }],
                "cursor": format!("{epoch}.4"), "deleted": ["k"] })
    );
}

#[test]
fn a_subscription_sends_the_changes_since_its_cursor_once_then_live_changes_of_its_spaces_only() {
    let (store, _) = store();
    set(&store, "app", "k", "1");
    set(&store, "app", "gone", "x");
    set(&store, "other", "x", "1");
    let synced = sync_one(&store, "app", None);
    // After the sync and before the subscription.
    set(&store, "app", "k", "2");
    del(&store, "app", "gone");

    let (mut stream, _stream_alive) = store.attach("s1");
    let (mut plain, _plain_alive) = store.attach("s2");
    assert!(subscribe(&store, "s1", &[("app", synced["cursor"].as_str().unwrap())]));
    set(&store, "app", "k", "3");
    set(&store, "other", "x", "2");

    // The changes since the cursor, one event per row in revision order, then the live ones.
    assert_eq!(
        take(&mut stream),
        vec![updated("app", "k", "2", 3), deleted("app", "gone", 4), updated("app", "k", "3", 5)]
    );
    assert_eq!(take(&mut plain), Vec::<Value>::new());
}

#[test]
fn a_write_commits_all_its_changes_across_spaces_at_once_each_at_its_spaces_next_revision_then_sends_each() {
    let (store, _) = store();
    let epoch = store.epoch();
    let (mut stream, _stream_alive) = store.attach("s");
    let zero = format!("{epoch}.0");
    subscribe(&store, "s", &[("app", &zero), ("other", &zero)]);

    // The most changes a write takes: sets, then deletes of the same keys.
    let max = oc_backend::spaces::MAX_CHANGES;
    let half = max / 2;
    let changes: Vec<(String, Option<String>)> =
        range(max).map(|i| (format!("k{}", i % half), (i < half).then(|| i.to_string()))).collect();
    assert_eq!(write(&store, "app", &changes), (max as i64, format!("{epoch}.{max}")));
    let mut expected: Vec<Value> = range(half).map(|i| updated("app", &format!("k{i}"), &i.to_string(), i as i64 + 1)).collect();
    expected.extend(range(half).map(|i| deleted("app", &format!("k{i}"), (half + i) as i64 + 1)));
    assert_eq!(take(&mut stream), expected);

    // A delete of an unset key, or of one already deleted, takes no revision and sends nothing; a key changed twice
    // gets both.
    let head = max as i64;
    let heads = store
        .write(&[
            change("app", "a", Some("1")),
            change("other", "x", Some("1")),
            change("app", "never", None),
            change("app", "a", Some("2")),
            change("other", "x", None),
            change("app", "b", Some("1")),
            change("idle", "never", None),
            change("app", "b", None),
            change("app", "b", None),
        ])
        .unwrap();
    // Each space's head after the write, in the order the spaces first appear, also when its changes change nothing.
    let heads: Vec<(String, i64, String)> = heads.into_iter().map(|h| (h.space, h.revision, h.cursor)).collect();
    assert_eq!(
        heads,
        vec![
            ("app".into(), head + 4, format!("{epoch}.{}", head + 4)),
            ("other".into(), 2, format!("{epoch}.2")),
            ("idle".into(), 0, format!("{epoch}.0")),
        ]
    );
    assert_eq!(current(&store, "app"), HashMap::from([("a".to_string(), "2".to_string())]));
    assert_eq!(del(&store, "app", "never"), (head + 4, format!("{epoch}.{}", head + 4)));
    set(&store, "app", "c", "1");
    // In request order, so each space's in revision order.
    assert_eq!(
        take(&mut stream),
        vec![
            updated("app", "a", "1", head + 1),
            updated("other", "x", "1", 1),
            updated("app", "a", "2", head + 2),
            deleted("other", "x", 2),
            updated("app", "b", "1", head + 3),
            deleted("app", "b", head + 4),
            updated("app", "c", "1", head + 5),
        ]
    );
}

#[test]
fn concurrent_writes_reach_a_subscribed_stream_in_revision_order() {
    let (store, _) = store();
    let store = Arc::new(store);
    let (mut stream, _stream_alive) = store.attach("s");
    let cursor = sync_one(&store, "app", None)["cursor"].as_str().unwrap().to_string();
    subscribe(&store, "s", &[("app", &cursor)]);
    let writes = 20;
    let threads: Vec<_> = range(writes)
        .map(|i| {
            let store = store.clone();
            std::thread::spawn(move || {
                set(&store, "app", &format!("k{}", i % 4), &i.to_string());
                set(&store, &format!("space-{}", i % 3), "k", &i.to_string());
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    // Nothing changed since the cursor, so only the live changes arrive.
    let changes = take(&mut stream);
    let revisions: Vec<(Value, i64)> = changes.iter().map(|c| (c["data"]["space"].clone(), c["data"]["revision"].as_i64().unwrap())).collect();
    assert_eq!(revisions, range(writes).map(|i| (json!("app"), i as i64 + 1)).collect::<Vec<_>>());
    // The last change of each key is the value synced.
    let mut state = HashMap::new();
    for c in &changes {
        apply_event(&mut state, c);
    }
    assert_eq!(state, current(&store, "app"));
}

#[test]
fn a_subscribes_catch_ups_share_one_batch_what_does_not_fit_all_after_it_and_unusable_cursors_get_resync() {
    let (store, db) = store();
    let epoch = store.epoch();
    fill(&store, "big", BATCH_SIZE + 1);
    fill(&store, "purged", 3);
    for key in ["k0", "k1", "k2"] {
        db.with(|c| rows::remove(c, "purged", key)).unwrap();
    }
    rows::purge(&db, "purged", 2).unwrap();
    fill(&store, "small", 10);
    fill(&store, "rest", BATCH_SIZE - 10);
    fill(&store, "later", 1);
    let updates = |space: &str, count: usize| -> Vec<Value> {
        range(count).map(|i| updated(space, &format!("k{i}"), &i.to_string(), i as i64 + 1)).collect()
    };

    // Below the floor, from another database, a revision never issued and a snapshot's continuation cost nothing;
    // small and rest fill the batch exactly, so later is not read at all.
    let (mut first, _first_alive) = store.attach("first");
    let cursors: Vec<(&str, String)> = ["purged", "elsewhere", "ahead", "partial", "small", "rest", "later"]
        .into_iter()
        .map(|space| {
            let cursor = match space {
                "purged" => format!("{epoch}.3"),
                "elsewhere" => "another-database.0".into(),
                "ahead" => format!("{epoch}.9"),
                "partial" => format!("{epoch}.0.5"),
                _ => format!("{epoch}.0"),
            };
            (space, cursor)
        })
        .collect();
    let cursors: Vec<(&str, &str)> = cursors.iter().map(|(s, c)| (*s, c.as_str())).collect();
    subscribe(&store, "first", &cursors);
    set(&store, "later", "after", "true");
    let mut expected: Vec<Value> = ["purged", "elsewhere", "ahead", "partial"].into_iter().map(resync).collect();
    expected.extend(updates("small", 10));
    expected.extend(updates("rest", BATCH_SIZE - 10));
    expected.push(resync("later"));
    // Live changes still follow a resync.
    expected.push(updated("later", "after", "true", 2));
    assert_eq!(take(&mut first), expected);

    // Big does not fit and uses up the batch, so small, which would, is not read either.
    let (mut second, _second_alive) = store.attach("second");
    let zero = format!("{epoch}.0");
    subscribe(&store, "second", &[("big", &zero), ("small", &zero)]);
    assert_eq!(take(&mut second), vec![resync("big"), resync("small")]);
}

#[test]
fn syncs_several_spaces_in_one_request_in_order_from_one_batch_of_rows_and_unread_once_it_is_used_up() {
    let (store, _) = store();
    let epoch = store.epoch();
    fill(&store, "a", 300);
    fill(&store, "b", 300);
    fill(&store, "c", 5);
    let snapshot = |space: &str, from: usize, to: usize, revision: usize, next: Option<String>| {
        let entries: Vec<Value> = (from..to).map(|i| json!({ "key": format!("k{i}"), "value": i.to_string() })).collect();
        let mut page = json!({ "type": "snapshot", "space": space, "epoch": epoch, "revision": revision, "entries": entries,
                               "cursor": format!("{epoch}.{revision}") });
        if let Some(next) = next {
            page["next"] = json!(next);
        }
        page
    };
    let sync = |requests: &[(&str, Option<String>)]| -> Vec<Value> {
        let requests: Vec<(String, Option<String>)> = requests.iter().map(|(s, c)| (s.to_string(), c.clone())).collect();
        store.sync(&requests).unwrap().iter().map(page_json).collect()
    };

    // An empty space is a snapshot of nothing and costs no rows; b gets what a leaves, and c gets no page.
    let pages = sync(&[("empty", None), ("a", None), ("b", None), ("c", None)]);
    assert_eq!(
        pages,
        vec![
            snapshot("empty", 0, 0, 0, None),
            snapshot("a", 0, 300, 300, None),
            snapshot("b", 0, 200, 200, Some(format!("{epoch}.200.300"))),
        ]
    );

    // The client sends b's `next` and c without a cursor again, and both fit.
    set(&store, "b", "k0", "new");
    set(&store, "c", "k9", "9");
    let rest = sync(&[("b", Some(format!("{epoch}.200.300"))), ("c", None)]);
    let mut c = snapshot("c", 0, 5, 6, None);
    c["entries"].as_array_mut().unwrap().push(json!({ "key": "k9", "value": "9" }));
    // The rest of b up to its starting head, then a delta of what changed meanwhile.
    assert_eq!(rest, vec![snapshot("b", 200, 300, 300, Some(format!("{epoch}.300"))), c]);
    let delta = sync(&[("b", Some(format!("{epoch}.300")))]);
    assert_eq!(
        delta,
        vec![json!({ "type": "delta", "space": "b", "epoch": epoch, "revision": 301, "entries": [{ "key": "k0", "value": "new" }],
                     "cursor": format!("{epoch}.301"), "deleted": [] })]
    );
    assert_eq!(apply_pages(&[pages[2].clone(), rest[0].clone(), delta[0].clone()], HashMap::new()), current(&store, "b"));
}

#[test]
fn subscribe_needs_an_open_stream_and_a_stream_leaves_the_store_when_it_closes() {
    let (store, _) = store();
    let cursor = format!("{}.0", store.epoch());
    assert!(!subscribe(&store, "not-a-stream", &[("app", &cursor)]));
    let stream = store.attach("s");
    assert!(subscribe(&store, "s", &[("app", &cursor)]));
    drop(stream);
    assert!(!subscribe(&store, "s", &[("app", &cursor)]));
    assert!(!store.unsubscribe("s", &["app".into()]));
    // Writes to a space a closed stream subscribed to go nowhere.
    set(&store, "app", "k", "1");
}

#[test]
fn subscribing_a_space_again_on_the_same_stream_replaces_its_subscription() {
    let (store, _) = store();
    let cursor = sync_one(&store, "app", None)["cursor"].as_str().unwrap().to_string();
    let (mut stream, _stream_alive) = store.attach("s");
    subscribe(&store, "s", &[("app", &cursor)]);
    set(&store, "app", "k", "1");
    subscribe(&store, "s", &[("app", &cursor)]);
    set(&store, "app", "k", "2");
    assert_eq!(
        take(&mut stream),
        vec![
            updated("app", "k", "1", 1),
            // The second subscription's catch-up from the same cursor, then the next change once, not once per
            // subscription.
            updated("app", "k", "1", 1),
            updated("app", "k", "2", 2),
        ]
    );
}

#[test]
fn unsubscribing_stops_a_spaces_events_while_other_spaces_keep_flowing() {
    let (store, _) = store();
    let cursor = format!("{}.0", store.epoch());
    let (mut stream, _stream_alive) = store.attach("s");
    subscribe(&store, "s", &[("app", &cursor), ("other", &cursor)]);
    set(&store, "app", "a", "1");
    assert!(store.unsubscribe("s", &["app".into()]));
    set(&store, "app", "b", "2");
    set(&store, "other", "x", "1");
    assert_eq!(take(&mut stream), vec![updated("app", "a", "1", 1), updated("other", "x", "1", 1)]);
    // A space the stream does not follow is fine; a stream that is not open is not.
    assert!(store.unsubscribe("s", &["never".into()]));
    assert!(!store.unsubscribe("not-a-stream", &["app".into()]));
}

#[test]
fn a_client_that_syncs_while_writes_go_on_then_subscribes_ends_with_exactly_the_current_state() {
    let (store, _) = store();
    fill(&store, "app", BATCH_SIZE + 5);
    let (mut stream, _stream_alive) = store.attach("s");

    // Writes between every page, and between the last page and the subscription. The client still holds a key from
    // before, which the snapshot drops after its last page.
    let mut client = Follower::with(HashMap::from([("stale".to_string(), "x".to_string())]));
    let mut page = sync_one(&store, "app", None);
    client.apply(&page);
    assert_eq!(client.state.get("stale").map(String::as_str), Some("x"));
    let mut round = 0;
    while let Some(next) = page["next"].as_str().map(String::from) {
        set(&store, "app", &format!("k{round}"), &format!("during {round}"));
        del(&store, "app", &format!("k{}", BATCH_SIZE + round));
        page = sync_one(&store, "app", Some(&next));
        client.apply(&page);
        round += 1;
    }
    assert!(!client.state.contains_key("stale"));
    set(&store, "app", "k1", "before subscribe");
    del(&store, "app", "k2");
    subscribe(&store, "s", &[("app", page["cursor"].as_str().unwrap())]);
    set(&store, "app", "k3", "live");
    del(&store, "app", "k4");

    let events = take(&mut stream);
    let types: Vec<&str> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(
        types,
        ["experimental.space.updated", "experimental.space.deleted", "experimental.space.updated", "experimental.space.deleted"]
    );
    let mut state = client.state;
    for e in &events {
        apply_event(&mut state, e);
    }
    assert_eq!(state, current(&store, "app"));
}

#[test]
fn checks_a_spaces_tombstones_on_its_first_delete_after_a_start_then_on_every_64th_that_makes_one() {
    let db = Database::memory().unwrap();
    let limit = rows::TOMBSTONE_LIMIT;
    let interval = PURGE_INTERVAL;
    // As a previous process left them: 5 tombstones past the limit.
    db.transaction(|c| {
        let mut s = c.prepare("INSERT INTO space (space, key, value, revision) VALUES ('app', ?1, NULL, ?2)")?;
        for i in 0..limit + 5 {
            s.execute(rusqlite::params![format!("t{i}"), i + 1])?;
        }
        Ok(())
    })
    .unwrap();
    let tombstones = || db.with(|c| c.query_row("SELECT count(*) FROM space WHERE value IS NULL", [], |r| r.get::<_, i64>(0))).unwrap();
    let floor = || db.with(|c| rows::floor(c, "app")).unwrap();

    let store = SpaceStore::new(db.clone());
    let changes: Vec<(String, Option<String>)> = (0..interval + 2).map(|i| (format!("k{i}"), Some(i.to_string()))).collect();
    write(&store, "app", &changes);
    del(&store, "app", "missing");
    // Neither writes nor deletes that make no tombstone check.
    assert_eq!((tombstones(), floor()), (limit + 5, 0));
    del(&store, "app", "k0");
    assert_eq!((tombstones(), floor()), (limit, 6));

    for i in 0..interval - 1 {
        write(
            &store,
            "app",
            &[
                (format!("k{}", i + 1), None),
                (format!("k{}", i + 1), None),
                ("missing".into(), None),
                ("written".into(), Some(i.to_string())),
            ],
        );
    }
    // At most `interval - 1` past the limit between checks.
    assert_eq!((tombstones(), floor()), (limit + interval - 1, 6));
    del(&store, "app", &format!("k{interval}"));
    assert_eq!((tombstones(), floor()), (limit, 6 + interval));

    // A restarted store checks on the first delete again.
    let restarted = SpaceStore::new(db.clone());
    del(&restarted, "app", &format!("k{}", interval + 1));
    assert_eq!((tombstones(), floor()), (limit, 7 + interval));

    // A write that makes `interval` tombstones counts each of them, and checks once after it.
    let mut changes: Vec<(String, Option<String>)> = (0..interval).map(|i| (format!("n{i}"), Some("1".into()))).collect();
    changes.extend((0..interval).map(|i| (format!("n{i}"), None)));
    write(&restarted, "app", &changes);
    assert_eq!(tombstones(), limit);
}

#[test]
fn cursors_parse_as_upstream_does() {
    use oc_backend::spaces::parse;
    assert_eq!(parse("e", "e.0"), Some((0, None)));
    assert_eq!(parse("e", "e.007.12"), Some((7, Some(12))));
    assert_eq!(parse("e", "e.9007199254740991"), Some((9_007_199_254_740_991, None)));
    for bad in ["e.9007199254740992", "e.", "e", "e.1.", "e.1.2.3", "e.-1", "e.1e3", "e. 1", "f.1", "e.x"] {
        assert_eq!(parse("e", bad), None, "{bad}");
    }
}

// ---- the routes and the event stream (`server/test/space.test.ts`) --------------------------------------------------

use common::*;
use futures::StreamExt;

/// An open `/api/event` response: its stream ID and the events read from it so far.
struct EventStream {
    id: String,
    body: futures::stream::BoxStream<'static, Result<bytes::Bytes, axum::Error>>,
    buffer: String,
}

impl EventStream {
    async fn open(h: &Harness, query: &str) -> EventStream {
        use tower::ServiceExt;
        let req = axum::http::Request::builder().uri(format!("/api/event{query}")).body(axum::body::Body::empty()).unwrap();
        let res = h.router.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), 200);
        let mut stream = EventStream { id: String::new(), body: res.into_body().into_data_stream().boxed(), buffer: String::new() };
        let connected = stream.next().await;
        assert_eq!(connected["type"], "server.connected");
        stream.id = connected["data"]["stream"].as_str().unwrap().to_string();
        stream
    }

    /// The next event as `{type, data}`.
    async fn next(&mut self) -> Value {
        loop {
            if let Some(end) = self.buffer.find("\n\n") {
                let frame: String = self.buffer.drain(..end + 2).collect();
                if let Some(data) = frame.trim_end().strip_prefix("data: ") {
                    let event: Value = serde_json::from_str(data).unwrap();
                    return json!({ "type": event["type"], "data": event["data"] });
                }
                continue;
            }
            let chunk = tokio::time::timeout(std::time::Duration::from_secs(10), self.body.next())
                .await
                .expect("an event within 10 s")
                .expect("the stream is open")
                .unwrap();
            self.buffer.push_str(&String::from_utf8_lossy(&chunk));
        }
    }
}

fn api(r: &Res) -> (u16, Value) {
    (r.status.as_u16(), if r.body.is_empty() { Value::Null } else { r.json() })
}

#[tokio::test]
async fn syncs_a_space_through_the_api_and_follows_it_on_the_event_stream() {
    let h = harness();
    // The store made its epoch when the server started.
    let stored = h.app.db.with(|c| c.query_row("SELECT value FROM space WHERE space = '' AND key = 'epoch'", [], |r| r.get::<_, String>(0))).unwrap();

    // A stream that subscribes to no space still connects at once and gets its other events.
    let mut plain = EventStream::open(&h, "?types=session.created").await;
    assert_eq!(plain.id.len(), 36);
    h.session().await;
    assert_eq!(plain.next().await["type"], "session.created");

    // One write and one sync cover several spaces.
    let written = h
        .post("/api/experimental/space/write", json!({ "changes": [
            { "space": "app", "key": "draft/1", "value": "{\"text\":\"hi\",\"n\":[1,null]}" },
            { "space": "other", "key": "draft/1", "value": "elsewhere" },
        ] }))
        .await;
    let mut reader = EventStream::open(&h, "?types=session.created").await;
    assert_ne!(reader.id, plain.id);
    let synced = h.post("/api/experimental/space/sync", json!({ "spaces": [{ "space": "app" }, { "space": "other" }] })).await.json();
    let epoch = synced["pages"][0]["epoch"].as_str().unwrap().to_string();
    assert_eq!(epoch, stored);
    let c = |r: i64| format!("{epoch}.{r}");
    assert_eq!(
        api(&written),
        (200, json!({ "spaces": [{ "space": "app", "revision": 1, "cursor": c(1) }, { "space": "other", "revision": 1, "cursor": c(1) }] }))
    );
    assert_eq!(
        synced,
        json!({ "pages": [
            { "type": "snapshot", "space": "app", "epoch": epoch, "revision": 1,
              "entries": [{ "key": "draft/1", "value": "{\"text\":\"hi\",\"n\":[1,null]}" }], "cursor": c(1) },
            { "type": "snapshot", "space": "other", "epoch": epoch, "revision": 1,
              "entries": [{ "key": "draft/1", "value": "elsewhere" }], "cursor": c(1) },
        ] })
    );
    // Between the sync and the subscription.
    h.post("/api/experimental/space/write", json!({ "changes": [{ "space": "app", "key": "draft/2", "value": "2" }] })).await;
    let r = h.post("/api/experimental/space/subscribe", json!({ "stream": reader.id, "spaces": [{ "space": "app", "cursor": c(1) }] })).await;
    assert_eq!(api(&r), (204, Value::Null));
    assert_eq!(reader.next().await, updated("app", "draft/2", "2", 2));
    let mut bus = h.app.bus.subscribe();
    h.post("/api/experimental/space/write", json!({ "changes": [{ "space": "other", "key": "draft/1", "value": "unseen" }] })).await;
    h.post("/api/experimental/space/write", json!({ "changes": [{ "space": "app", "key": "draft/1", "value": null }] })).await;
    h.session().await;
    assert_eq!(reader.next().await, deleted("app", "draft/1", 3));
    assert_eq!(reader.next().await["type"], "session.created");
    // The stream that subscribed to nothing sees no space events at all, and nothing went through the bus.
    assert_eq!(plain.next().await["type"], "session.created");
    while let Ok(event) = bus.try_recv() {
        let event = serde_json::to_value(&*event).unwrap();
        assert!(!event["type"].as_str().unwrap().starts_with("experimental.space"), "{event}");
    }
    // Unsubscribing a space the stream does not follow succeeds.
    let r = h.post("/api/experimental/space/unsubscribe", json!({ "stream": plain.id, "spaces": ["never"] })).await;
    assert_eq!(api(&r), (204, Value::Null));
    let reader_id = reader.id.clone();
    drop(reader);
    drop(plain);

    // A closed stream, or one that never existed, cannot be subscribed.
    let not_found = (400, json!({ "_tag": "InvalidRequestError", "message": "No open event stream has this ID", "kind": "stream_not_found", "field": "stream" }));
    for stream in [reader_id.as_str(), "not-a-stream"] {
        let r = h.post("/api/experimental/space/subscribe", json!({ "stream": stream, "spaces": [{ "space": "app", "cursor": c(3) }] })).await;
        assert_eq!(api(&r), not_found);
    }
    let r = h.post("/api/experimental/space/unsubscribe", json!({ "stream": "not-a-stream", "spaces": ["app"] })).await;
    assert_eq!(api(&r), not_found);

    // Offline, in one write: repeated updates, a key created and deleted, and deletes of already deleted keys. It
    // reports the head after its last change that changed a key.
    let r = h
        .post("/api/experimental/space/write", json!({ "changes": [
            { "space": "app", "key": "draft/2", "value": "3" },
            { "space": "app", "key": "draft/2", "value": "4" },
            { "space": "app", "key": "draft/3", "value": "x" },
            { "space": "app", "key": "draft/3", "value": null },
            { "space": "app", "key": "draft/3", "value": null },
            { "space": "app", "key": "draft/1", "value": null },
        ] }))
        .await;
    assert_eq!(api(&r), (200, json!({ "spaces": [{ "space": "app", "revision": 7, "cursor": c(7) }] })));
    let r = h.post("/api/experimental/space/sync", json!({ "spaces": [{ "space": "app", "cursor": c(3) }] })).await;
    assert_eq!(
        r.body,
        serde_json::to_vec(&json!({ "pages": [{ "type": "delta", "space": "app", "epoch": epoch, "revision": 7,
            "entries": [{ "key": "draft/2", "value": "4" }], "cursor": c(7), "deleted": ["draft/3"] }] }))
        .unwrap()
    );

    // Sync, subscribe and unsubscribe name 1 to 100 spaces, each once, on an open stream.
    let open = EventStream::open(&h, "?types=session.created").await;
    let names = |count: usize| -> Vec<String> { range(count).map(|i| format!("s{i}")).collect() };
    let cursor = c(7);
    for spaces in [vec![], names(101), vec!["app".to_string(), "app".to_string()]] {
        let sync: Vec<Value> = spaces.iter().map(|s| json!({ "space": s })).collect();
        let subscribe: Vec<Value> = spaces.iter().map(|s| json!({ "space": s, "cursor": cursor })).collect();
        assert_eq!(h.post("/api/experimental/space/sync", json!({ "spaces": sync })).await.status, 400);
        assert_eq!(h.post("/api/experimental/space/subscribe", json!({ "stream": open.id, "spaces": subscribe })).await.status, 400);
        assert_eq!(h.post("/api/experimental/space/unsubscribe", json!({ "stream": open.id, "spaces": spaces })).await.status, 400);
    }
    let repeated = (400, json!({ "_tag": "InvalidRequestError", "message": "Each space may appear only once", "field": "spaces" }));
    let r = h.post("/api/experimental/space/sync", json!({ "spaces": [{ "space": "app" }, { "space": "app", "cursor": cursor }] })).await;
    assert_eq!(api(&r), repeated);
    // A repeated space is refused before the stream is looked up.
    let r = h
        .post("/api/experimental/space/subscribe", json!({ "stream": "nope", "spaces": [{ "space": "app", "cursor": cursor }, { "space": "app", "cursor": cursor }] }))
        .await;
    assert_eq!(api(&r), repeated);
    let r = h.post("/api/experimental/space/unsubscribe", json!({ "stream": open.id, "spaces": ["app", "app"] })).await;
    assert_eq!(api(&r), repeated);
    let sync: Vec<Value> = names(100).iter().map(|s| json!({ "space": s })).collect();
    assert_eq!(h.post("/api/experimental/space/sync", json!({ "spaces": sync })).await.json()["pages"].as_array().unwrap().len(), 100);
    let subscribe: Vec<Value> = names(100).iter().map(|s| json!({ "space": s, "cursor": cursor })).collect();
    assert_eq!(h.post("/api/experimental/space/subscribe", json!({ "stream": open.id, "spaces": subscribe })).await.status, 204);
    assert_eq!(h.post("/api/experimental/space/unsubscribe", json!({ "stream": open.id, "spaces": names(100) })).await.status, 204);
    let r = h.post("/api/experimental/space/sync", json!({ "spaces": [{ "space": "a b" }] })).await;
    assert_eq!(
        api(&r),
        (400, json!({ "_tag": "InvalidRequestError", "message": "Expected a string matching the RegExp ^[A-Za-z0-9._-]{1,128}$\n  at [\"spaces\"][0][\"space\"]", "kind": "Payload" }))
    );
    // The cursor's schema is named by its identifier, not the document's `Space.Cursor_1`.
    let r = h.post("/api/experimental/space/sync", json!({ "spaces": [{ "space": "a", "cursor": 1 }] })).await;
    assert_eq!(
        api(&r),
        (400, json!({ "_tag": "InvalidRequestError", "message": "Expected Space.Cursor\n  at [\"spaces\"][0][\"cursor\"]", "kind": "Payload" }))
    );
    drop(open);

    // In their own spaces, so the revisions above are unchanged.
    let write = |changes: Value| h.post("/api/experimental/space/write", json!({ "changes": changes }));
    let values = |count: usize| -> Value { range(count).map(|i| json!({ "space": "limit", "key": "c", "value": i.to_string() })).collect() };
    // A write has 1 to 1024 changes, each value a string or null, in a named space.
    for changes in [
        json!([]),
        values(1025),
        json!([{ "space": "limit", "key": "c", "value": 1 }]),
        json!([{ "space": "limit", "key": "c" }]),
        json!([{ "key": "c", "value": "1" }]),
        json!([{ "space": "limit", "key": "", "value": "1" }]),
    ] {
        assert_eq!(write(changes).await.status, 400);
    }
    assert_eq!(api(&write(values(1024)).await), (200, json!({ "spaces": [{ "space": "limit", "revision": 1024, "cursor": c(1024) }] })));
    // The cap is the UTF-8 length of a write's values together, keys aren't counted: exactly 1 MiB is stored, one byte
    // more is not.
    let mib = 1024 * 1024;
    assert_eq!(write(json!([{ "space": "limit", "key": "c", "value": "x".repeat(mib) }])).await.status, 200);
    let r = write(json!([{ "space": "limit", "key": "c", "value": "x".repeat(mib - 2) }, { "space": "limit", "key": "d", "value": "é" }])).await;
    assert_eq!(r.status, 200);
    let r = write(json!([{ "space": "limit", "key": "c", "value": "x".repeat(mib - 1) }, { "space": "other-limit", "key": "d", "value": "é" }])).await;
    assert_eq!(api(&r), (400, json!({ "_tag": "InvalidRequestError", "message": "Values exceed 1 MiB of UTF-8 in total", "field": "changes" })));
    // A rejected write commits none of its changes in any space, though each value would fit, and one that changes
    // nothing reports the head.
    let r = write(json!([{ "space": "limit", "key": "e", "value": "x".repeat(mib / 2) }, { "space": "other-limit", "key": "e", "value": "x".repeat(mib / 2 + 1) }])).await;
    assert_eq!(r.status, 400);
    let r = write(json!([{ "space": "limit", "key": "e", "value": null }, { "space": "other-limit", "key": "e", "value": null }])).await;
    assert_eq!(
        api(&r),
        (200, json!({ "spaces": [{ "space": "limit", "revision": 1027, "cursor": c(1027) }, { "space": "other-limit", "revision": 0, "cursor": c(0) }] }))
    );

    // A reset, as after a restore, makes every saved cursor unusable.
    let r = h.req("POST", "/api/experimental/space/reset", None).await;
    assert_eq!(api(&r), (204, Value::Null));
    let reset = h.post("/api/experimental/space/sync", json!({ "spaces": [{ "space": "app", "cursor": c(7) }] })).await.json();
    assert_eq!(reset["pages"][0]["type"], "snapshot");
    assert_ne!(reset["pages"][0]["epoch"], json!(epoch));
}

#[tokio::test]
async fn two_clients_follow_one_space_on_their_own_streams_through_unsubscribe_and_a_reconnect() {
    let h = harness();
    let h = &h;
    let space = |path: &str, body: Value| {
        let uri = format!("/api/experimental/space/{path}");
        async move { h.post(&uri, body).await }
    };
    // Each client opens its own stream and reads its ID, then syncs unless it has a saved cursor, and subscribes.
    let follow = |saved: Option<String>| async {
        let events = EventStream::open(&h, "?types=session.created").await;
        let page = match &saved {
            None => Some(space("sync", json!({ "spaces": [{ "space": "pins" }] })).await.json()["pages"][0].clone()),
            Some(_) => None,
        };
        let cursor = saved.unwrap_or_else(|| page.as_ref().unwrap()["cursor"].as_str().unwrap().to_string());
        let r = space("subscribe", json!({ "stream": events.id, "spaces": [{ "space": "pins", "cursor": cursor }] })).await;
        assert_eq!(r.status, 204);
        (events, page)
    };
    let (mut a, a_page) = follow(None).await;
    let (mut b, b_page) = follow(None).await;
    assert_ne!(a.id, b.id);
    let epoch = a_page.as_ref().unwrap()["epoch"].as_str().unwrap().to_string();
    for page in [a_page, b_page] {
        assert_eq!(page.unwrap(), json!({ "type": "snapshot", "space": "pins", "epoch": epoch, "revision": 0, "entries": [], "cursor": format!("{epoch}.0") }));
    }

    space("write", json!({ "changes": [{ "space": "pins", "key": "x", "value": "1" }] })).await;
    assert_eq!([a.next().await, b.next().await], [updated("pins", "x", "1", 1), updated("pins", "x", "1", 1)]);
    space("write", json!({ "changes": [{ "space": "pins", "key": "x", "value": null }] })).await;
    assert_eq!([a.next().await, b.next().await], [deleted("pins", "x", 2), deleted("pins", "x", 2)]);
    space("write", json!({ "changes": [{ "space": "pins", "key": "y", "value": "2" }] })).await;
    assert_eq!([a.next().await, b.next().await], [updated("pins", "y", "2", 3), updated("pins", "y", "2", 3)]);

    // B stops following pins: A still gets z, and B's next event is the session created after it.
    space("unsubscribe", json!({ "stream": b.id, "spaces": ["pins"] })).await;
    space("write", json!({ "changes": [{ "space": "pins", "key": "z", "value": "3" }] })).await;
    h.session().await;
    assert_eq!(a.next().await, updated("pins", "z", "3", 4));
    assert_eq!(a.next().await["type"], "session.created");
    assert_eq!(b.next().await["type"], "session.created");

    // B goes away; A changes more; B comes back on a new stream with the cursor of the last change it applied.
    let old = b.id.clone();
    drop(b);
    space("write", json!({ "changes": [
        { "space": "pins", "key": "a", "value": "4" },
        { "space": "pins", "key": "b", "value": "5" },
        { "space": "pins", "key": "a", "value": null },
    ] }))
    .await;
    let (mut back, _) = follow(Some(format!("{epoch}.3"))).await;
    assert_ne!(back.id, old);
    space("write", json!({ "changes": [{ "space": "pins", "key": "c", "value": "6" }] })).await;
    // What it missed, one event per key in revision order, then the live change.
    let mut got = vec![];
    for _ in 0..4 {
        got.push(back.next().await);
    }
    assert_eq!(got, vec![updated("pins", "z", "3", 4), updated("pins", "b", "5", 6), deleted("pins", "a", 7), updated("pins", "c", "6", 8)]);

    // A fresh client with no cursor gets the final state as a snapshot.
    assert_eq!(
        space("sync", json!({ "spaces": [{ "space": "pins" }] })).await.json()["pages"],
        json!([{ "type": "snapshot", "space": "pins", "epoch": epoch, "revision": 8,
                 "entries": [{ "key": "y", "value": "2" }, { "key": "z", "value": "3" }, { "key": "b", "value": "5" }, { "key": "c", "value": "6" }],
                 "cursor": format!("{epoch}.8") }])
    );
    drop(a);
}
