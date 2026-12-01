//! Space rows (2.4.3 `core/test/space.test.ts`): revisions per space, tombstones, purges and their floors, the epoch,
//! and reads of a page with the head in one statement through the table's indexes.

use oc_storage::Database;
use oc_storage::space::{self, Change, Read, ReadFrom, Row, Written};

fn row(key: &str, value: Option<&str>, revision: i64) -> Row {
    Row { key: key.into(), value: value.map(String::from), revision }
}

fn all_rows(db: &Database) -> Vec<(String, String, Option<String>, i64)> {
    db.with(|c| {
        let mut s = c.prepare("SELECT space, key, value, revision FROM space ORDER BY space, key")?;
        let r = s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect();
        r
    })
    .unwrap()
}

fn set(db: &Database, space: &str, key: &str, value: &str) -> i64 {
    db.with(|c| space::set(c, space, key, value)).unwrap()
}

fn remove(db: &Database, space: &str, key: &str) -> Option<i64> {
    db.with(|c| space::remove(c, space, key)).unwrap()
}

fn head(db: &Database, space: &str) -> i64 {
    db.with(|c| space::head(c, space)).unwrap()
}

fn floor(db: &Database, space: &str) -> i64 {
    db.with(|c| space::floor(c, space)).unwrap()
}

fn read(db: &Database, space: &str, from: ReadFrom, limit: usize) -> Read {
    db.with(|c| space::read(c, space, from, limit)).unwrap()
}

fn change(space: &str, key: &str, value: Option<&str>) -> Change {
    Change { space: space.into(), key: key.into(), value: value.map(String::from) }
}

fn written(space: &str, key: &str, value: Option<&str>, revision: i64) -> Written {
    Written { space: space.into(), key: key.into(), value: value.map(String::from), revision }
}

fn heads(list: &[(&str, i64)]) -> Vec<(String, i64)> {
    list.iter().map(|(s, r)| (s.to_string(), *r)).collect()
}

#[test]
fn numbers_each_spaces_writes_on_its_own_and_keeps_deletes_as_tombstones() {
    let db = Database::memory().unwrap();
    assert_eq!(head(&db, "app"), 0);
    assert_eq!(set(&db, "app", "a", "1"), 1);
    assert_eq!(set(&db, "app", "b", "{\"n\":1}"), 2);
    assert_eq!(set(&db, "other", "a", "x"), 1);
    assert_eq!(set(&db, "app", "a", "2"), 3);
    assert_eq!(remove(&db, "app", "b"), Some(4));
    // Removing a missing or already removed key writes nothing and takes no revision.
    assert_eq!(remove(&db, "app", "b"), None);
    assert_eq!(remove(&db, "app", "never"), None);
    assert_eq!(
        all_rows(&db),
        vec![
            ("app".into(), "a".into(), Some("2".into()), 3),
            ("app".into(), "b".into(), None, 4),
            ("other".into(), "a".into(), Some("x".into()), 1),
        ]
    );
    assert_eq!(head(&db, "app"), 4);
    assert_eq!(
        read(&db, "app", ReadFrom::Delta { since: 2, snapshot: false }, 10),
        Read { head: 4, continued: true, rows: vec![row("a", Some("2"), 3), row("b", None, 4)] }
    );
    assert_eq!(set(&db, "app", "b", "true"), 5);
}

#[test]
fn writes_changes_in_order_in_one_transaction_returning_those_that_changed_a_row_and_each_spaces_head() {
    let db = Database::memory().unwrap();
    let result = space::write(
        &db,
        &[
            change("batch", "a", Some("1")),
            change("second", "a", Some("x")),
            change("batch", "b", None),
            change("batch", "a", None),
            change("second", "a", Some("y")),
            change("batch", "a", None),
            change("batch", "b", Some("2")),
        ],
    )
    .unwrap();
    assert_eq!(
        result.written,
        vec![
            written("batch", "a", Some("1"), 1),
            written("second", "a", Some("x"), 1),
            written("batch", "a", None, 2),
            written("second", "a", Some("y"), 2),
            written("batch", "b", Some("2"), 3),
        ]
    );
    assert_eq!(result.heads, heads(&[("batch", 3), ("second", 2)]));
    // A space whose changes change nothing reports its head.
    let result = space::write(
        &db,
        &[change("unwritten", "c", None), change("batch", "c", None), change("second", "b", Some("1"))],
    )
    .unwrap();
    assert_eq!(result.written, vec![written("second", "b", Some("1"), 3)]);
    assert_eq!(result.heads, heads(&[("unwritten", 0), ("batch", 3), ("second", 3)]));
}

#[test]
fn reads_a_page_with_the_head_in_one_statement() {
    let db = Database::memory().unwrap();
    let r = |from: ReadFrom, limit: usize| read(&db, "read", from, limit);
    // An empty space: a snapshot of nothing at head 0, and a delta from 0.
    assert_eq!(r(ReadFrom::Snapshot { since: 0, until: None }, 10), Read { head: 0, continued: false, rows: vec![] });
    assert_eq!(r(ReadFrom::Delta { since: 0, snapshot: true }, 10), Read { head: 0, continued: true, rows: vec![] });

    for key in ["a", "b", "c", "d"] {
        set(&db, "read", key, key);
    }
    remove(&db, "read", "a");
    remove(&db, "read", "b");
    // With a limit of 1, the purge takes a's tombstone at revision 5: the floor is 5, the head 6.
    space::purge(&db, "read", 1).unwrap();
    set(&db, "other", "x", "1");

    // A snapshot reads live rows only, up to the head without `until`, and `limit` of them.
    assert_eq!(
        r(ReadFrom::Snapshot { since: 0, until: None }, 10),
        Read { head: 6, continued: false, rows: vec![row("c", Some("c"), 3), row("d", Some("d"), 4)] }
    );
    assert_eq!(
        r(ReadFrom::Snapshot { since: 0, until: None }, 1),
        Read { head: 6, continued: false, rows: vec![row("c", Some("c"), 3)] }
    );
    // A continuation up to its own head; one past the head starts over.
    assert_eq!(
        r(ReadFrom::Snapshot { since: 3, until: Some(4) }, 10),
        Read { head: 6, continued: true, rows: vec![row("d", Some("d"), 4)] }
    );
    assert!(!r(ReadFrom::Snapshot { since: 3, until: Some(7) }, 10).continued);
    // A delta at or above the floor, tombstones included; at the head, nothing.
    assert_eq!(
        r(ReadFrom::Delta { since: 5, snapshot: true }, 10),
        Read { head: 6, continued: true, rows: vec![row("b", None, 6)] }
    );
    assert_eq!(r(ReadFrom::Delta { since: 6, snapshot: true }, 10), Read { head: 6, continued: true, rows: vec![] });
    // Below the floor or past the head, a snapshot instead, or no rows without `snapshot`.
    for since in [4, 7] {
        assert_eq!(
            r(ReadFrom::Delta { since, snapshot: true }, 10),
            Read { head: 6, continued: false, rows: vec![row("c", Some("c"), 3), row("d", Some("d"), 4)] }
        );
        assert_eq!(r(ReadFrom::Delta { since, snapshot: false }, 10), Read { head: 6, continued: false, rows: vec![] });
    }
}

#[test]
fn keeps_a_spaces_newest_tombstones_and_raises_its_floor_to_the_highest_purged_one() {
    let db = Database::memory().unwrap();
    let remove_purging = |space: &str, key: &str, limit: i64| {
        let revision = remove(&db, space, key);
        space::purge(&db, space, limit).unwrap();
        revision
    };
    let tombstones = || -> Vec<(String, i64)> {
        db.with(|c| {
            let mut s = c.prepare("SELECT key, revision FROM space WHERE space = 'pruned' AND value IS NULL ORDER BY revision")?;
            let r = s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect();
            r
        })
        .unwrap()
    };
    let stored = |space: &str| -> Vec<(String, Option<String>, i64)> {
        db.with(|c| {
            let mut s = c.prepare("SELECT key, value, revision FROM space WHERE space = ?1 ORDER BY revision")?;
            let r = s.query_map([space], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect();
            r
        })
        .unwrap()
    };
    for key in ["a", "b", "c", "d", "e", "f"] {
        set(&db, "pruned", key, key);
    }
    set(&db, "kept", "a", "1");
    remove_purging("kept", "a", 2);
    assert_eq!(remove_purging("pruned", "a", 2), Some(7));
    assert_eq!(remove_purging("pruned", "b", 2), Some(8));
    assert_eq!(floor(&db, "pruned"), 0);

    // The third tombstone passes the limit of 2: the oldest goes.
    assert_eq!(remove_purging("pruned", "c", 2), Some(9));
    assert_eq!(tombstones(), vec![("b".into(), 8), ("c".into(), 9)]);
    assert_eq!(floor(&db, "pruned"), 7);
    assert_eq!(remove_purging("pruned", "d", 2), Some(10));
    assert_eq!(floor(&db, "pruned"), 8);
    // Further past the limit, the purge goes straight back down to it, and the floor only rises.
    assert_eq!(remove_purging("pruned", "e", 1), Some(11));
    assert_eq!(tombstones(), vec![("e".into(), 11)]);
    assert_eq!(floor(&db, "pruned"), 10);

    // Live rows and other spaces stay, and the newest tombstone keeps the head, so no revision is reissued.
    assert_eq!(stored("pruned"), vec![("f".into(), Some("f".into()), 6), ("e".into(), None, 11)]);
    assert_eq!(stored("kept"), vec![("a".into(), None, 2)]);
    assert_eq!(floor(&db, "kept"), 0);
    assert_eq!(head(&db, "pruned"), 11);
    assert_eq!(set(&db, "pruned", "a", "1"), 12);
    // A new epoch leaves floors as they are.
    space::reset_epoch(&db).unwrap();
    assert_eq!(floor(&db, "pruned"), 10);
}

/// The epoch is created once in the empty space and kept; a reset replaces it.
#[test]
fn the_epoch_is_created_once_and_replaced_by_a_reset() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("opencode.db");
    let first = {
        let db = Database::open(&path, dir.path()).unwrap();
        let epoch = space::epoch(&db).unwrap();
        assert_eq!(space::epoch(&db).unwrap(), epoch);
        epoch
    };
    assert!(uuid_like(&first), "{first}");
    let db = Database::open(&path, dir.path()).unwrap();
    assert_eq!(space::epoch(&db).unwrap(), first);
    let reset = space::reset_epoch(&db).unwrap();
    assert_ne!(reset, first);
    assert!(uuid_like(&reset), "{reset}");
    assert_eq!(space::epoch(&db).unwrap(), reset);
    assert_eq!(all_rows(&db), vec![(String::new(), "epoch".into(), Some(reset), 0)]);
}

fn uuid_like(s: &str) -> bool {
    s.len() == 36 && s.chars().all(|c| c.is_ascii_hexdigit() || c == '-') && s.as_bytes()[14] == b'4'
}

/// Each read is one statement: its head is one search at the end of the space's revision index and its floor one
/// primary key lookup; its rows are one range of the revision or live index, never a scan of the table.
#[test]
fn reads_a_space_through_its_indexes() {
    let db = Database::memory().unwrap();
    for key in ["a", "b", "c"] {
        set(&db, "app", key, key);
    }
    set(&db, "other", "a", "1");
    remove(&db, "app", "c");
    let plans: Vec<Vec<String>> = [
        ReadFrom::Snapshot { since: 0, until: None },
        ReadFrom::Snapshot { since: 1, until: Some(5) },
        ReadFrom::Delta { since: 2, snapshot: false },
        ReadFrom::Delta { since: 2, snapshot: true },
    ]
    .iter()
    .map(|from| {
        let (since, until) = match *from {
            ReadFrom::Delta { since, .. } => (since, None),
            ReadFrom::Snapshot { since, until } => (since, until),
        };
        db.with(|c| {
            let mut s = c.prepare(&format!("EXPLAIN QUERY PLAN {}", space::read_sql(from)))?;
            let r = s
                .query_map(rusqlite::params!["app", "floor:app", since, until, 501i64], |r| r.get::<_, String>(3))?
                .collect::<rusqlite::Result<Vec<String>>>();
            r
        })
        .unwrap()
        .into_iter()
        .filter(|detail| detail.starts_with("SEARCH space") || detail.starts_with("SCAN space"))
        .collect()
    })
    .collect();
    let revision_index = "SEARCH space USING COVERING INDEX space_revision_idx (space=?)";
    let primary_key = "SEARCH space USING INDEX sqlite_autoindex_space_1 (space=? AND key=?)";
    let live = "SEARCH space USING INDEX space_live_idx (space=? AND revision>? AND revision<?)";
    let delta = "SEARCH space USING INDEX space_revision_idx (space=? AND revision>?)";
    assert_eq!(
        plans,
        vec![
            vec![revision_index, live],
            vec![revision_index, live],
            vec![revision_index, primary_key, delta],
            vec![revision_index, primary_key, delta, live],
        ]
    );
}
