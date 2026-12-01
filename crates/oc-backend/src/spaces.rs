//! Experimental spaces (2.4.3 `server/src/space-store.ts`): client-defined state synced in pages and followed on an
//! event stream. Writes number each space's changes; `sync` reads a snapshot or a delta after a cursor; `subscribe`
//! sends a stream the changes since a cursor and then every later change as `experimental.space.updated` and
//! `experimental.space.deleted` events, or `experimental.space.resync` when it cannot. These events go only to the
//! subscribed stream, never through the bus, so plugins do not see them.
//!
//! Upstream holds a lock per space from a write's commit until listeners have its changes, and lets a subscribe's
//! catch-up queue the changes that arrive while it goes out. Here the database is one connection and sending to a
//! stream never waits (its own events go to an unbounded channel the response drains into its 4096-frame queue), so
//! one store lock held across a write and its sends, and across a subscribe's catch-up, gives the same order: each
//! space's changes in revision order, none missed or repeated.

use std::collections::HashMap;
use std::sync::{Arc, Weak};

use oc_server::generated::{LitDelta, LitSnapshot, SpaceDelta, SpaceEntry, SpacePage, SpaceSnapshot};
use oc_storage::Database;
use oc_storage::space::{self as rows, Change, ReadFrom, Row};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::mpsc;

/// Rows one sync, or one subscribe's catch-up, reads at most across all its spaces.
pub const BATCH_SIZE: usize = 500;

/// Tombstone-creating deletes in a space between two checks of its tombstones against [`rows::TOMBSTONE_LIMIT`].
pub const PURGE_INTERVAL: i64 = 64;

/// A value always goes out as one event, so a write's values are capped at 1 MiB of UTF-8 in total.
pub const MAX_VALUE_BYTES: usize = 1024 * 1024;

/// Changes one write commits at most, across all its spaces (checked by the request schema).
pub const MAX_CHANGES: usize = 1024;

/// Spaces one sync, subscribe or unsubscribe names at most (checked by the request schema).
pub const MAX_SPACES: usize = 100;

/// A space's head after a write, with its cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Head {
    pub space: String,
    pub revision: i64,
    pub cursor: String,
}

struct Attached {
    send: mpsc::UnboundedSender<Value>,
    /// Gone once the stream's response is.
    alive: Weak<()>,
    /// Each subscribed space with the revision its catch-up covered: later changes above it go out.
    spaces: HashMap<String, i64>,
}

impl Attached {
    fn open(&self) -> bool {
        !self.send.is_closed() && self.alive.strong_count() > 0
    }
}

struct Inner {
    epoch: String,
    /// Tombstone-creating deletes per space since its last purge check. A space missing here, as after a restart, is
    /// checked on its next one, so between commits a space holds at most `PURGE_INTERVAL - 1` tombstones past the
    /// limit.
    deletes: HashMap<String, i64>,
    streams: HashMap<String, Attached>,
}

pub struct SpaceStore {
    db: Database,
    inner: Mutex<Inner>,
}

impl SpaceStore {
    pub fn new(db: Database) -> SpaceStore {
        // Without a stored epoch, this process's own one still keeps cursors safe: they only fall back to snapshots.
        let epoch = rows::epoch(&db).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "Could not read the space epoch");
            uuid::Uuid::new_v4().to_string()
        });
        SpaceStore { db, inner: Mutex::new(Inner { epoch, deletes: HashMap::new(), streams: HashMap::new() }) }
    }

    /// This database's epoch, created once and kept, so revisions from another server or database are never used.
    pub fn epoch(&self) -> String {
        self.inner.lock().epoch.clone()
    }

    /// Replaces the epoch: every client's next sync starts from a snapshot, e.g. after a database restore.
    pub fn reset_epoch(&self) -> anyhow::Result<()> {
        let mut inner = self.inner.lock();
        inner.epoch = rows::reset_epoch(&self.db)?;
        Ok(())
    }

    /// Commits the changes in one transaction, as [`rows::write`] applies them, then sends each one that changed a row
    /// in revision order. Returns each space's head after them, with its cursor, in the order the spaces first appear.
    pub fn write(&self, changes: &[Change]) -> anyhow::Result<Vec<Head>> {
        let mut inner = self.inner.lock();
        let result = rows::write(&self.db, changes)?;
        let mut tombstones: Vec<(&str, i64)> = Vec::new();
        for row in result.written.iter().filter(|row| row.value.is_none()) {
            match tombstones.iter_mut().find(|(space, _)| *space == row.space) {
                Some((_, count)) => *count += 1,
                None => tombstones.push((&row.space, 1)),
            }
        }
        for (space, count) in tombstones {
            self.tombstoned(&mut inner, space, count);
        }
        let created = oc_schema::id::now_ms() as i64;
        let Inner { streams, .. } = &mut *inner;
        streams.retain(|_, stream| stream.open());
        for row in &result.written {
            let event = change(&row.space, &row.key, row.value.as_deref(), row.revision, created);
            for stream in streams.values() {
                if stream.spaces.get(&row.space).is_some_and(|covered| row.revision > *covered) {
                    let _ = stream.send.send(event.clone());
                }
            }
        }
        let epoch = &inner.epoch;
        Ok(result
            .heads
            .into_iter()
            .map(|(space, revision)| Head { space, revision, cursor: format!("{epoch}.{revision}") })
            .collect())
    }

    fn tombstoned(&self, inner: &mut Inner, space: &str, count: i64) {
        if count == 0 {
            return;
        }
        let since = inner.deletes.get(space).copied().unwrap_or(PURGE_INTERVAL - 1) + count;
        if since < PURGE_INTERVAL {
            inner.deletes.insert(space.to_string(), since);
            return;
        }
        // The deletes are committed already, so a failed purge must not keep streams from hearing of them.
        match rows::purge(&self.db, space, rows::TOMBSTONE_LIMIT) {
            Ok(()) => {
                inner.deletes.insert(space.to_string(), 0);
            }
            Err(e) => tracing::warn!(space, error = %e, "Could not purge space tombstones"),
        }
    }

    /// One page per space after its cursor, in order, of [`BATCH_SIZE`] rows in total: a delta when this database
    /// issued the cursor and still holds every deletion after it, else a snapshot; `next` continues it. Once the rows
    /// are used up, the remaining spaces are not read and get no page.
    pub fn sync(&self, requests: &[(String, Option<String>)]) -> anyhow::Result<Vec<SpacePage>> {
        let epoch = self.epoch();
        let mut pages = Vec::new();
        let mut budget = BATCH_SIZE;
        for (space, cursor) in requests {
            if budget == 0 {
                break;
            }
            let next = self.page(&epoch, space, cursor.as_deref(), budget)?;
            let used = match &next {
                SpacePage::Snapshot(page) => page.entries.len(),
                SpacePage::Delta(page) => page.entries.len() + page.deleted.len(),
            };
            budget = budget.saturating_sub(used);
            pages.push(next);
        }
        Ok(pages)
    }

    // One page of at most `limit` rows. A snapshot reads live rows only, up to the head it started from, and its last
    // page reports that head; a key written meanwhile moves above it, and `next` continues with a delta from there.
    // A delta reads every row after its cursor, so a key rewritten meanwhile moves to a later page.
    fn page(&self, epoch: &str, space: &str, cursor: Option<&str>, limit: usize) -> anyhow::Result<SpacePage> {
        let position = cursor.and_then(|cursor| parse(epoch, cursor));
        let from = match position {
            None => ReadFrom::Snapshot { since: 0, until: None },
            Some((since, None)) => ReadFrom::Delta { since, snapshot: true },
            Some((since, Some(head))) if since > head => ReadFrom::Snapshot { since: 0, until: None },
            Some((since, Some(head))) => ReadFrom::Snapshot { since, until: Some(head) },
        };
        let read = self.db.with(|conn| rows::read(conn, space, from, limit + 1))?;
        let more = read.rows.len() > limit;
        let kept = &read.rows[..read.rows.len().min(limit)];
        if read.continued
            && let ReadFrom::Delta { since, .. } = from
        {
            let revision = kept.last().map(|row| row.revision).unwrap_or(since);
            return Ok(SpacePage::Delta(SpaceDelta {
                r#type: LitDelta,
                space: space.to_string(),
                epoch: epoch.to_string(),
                revision,
                entries: entries(kept),
                cursor: format!("{epoch}.{revision}"),
                next: more.then(|| format!("{epoch}.{revision}")),
                deleted: deleted(kept),
            }));
        }
        let (since, until) = match from {
            ReadFrom::Snapshot { since, until } if read.continued => (since, until.unwrap_or(read.head)),
            _ => (0, read.head),
        };
        let revision = if more { kept.last().map(|row| row.revision).unwrap_or(since) } else { until };
        let next = if more {
            Some(format!("{epoch}.{revision}.{until}"))
        } else if read.head > until {
            Some(format!("{epoch}.{until}"))
        } else {
            None
        };
        Ok(SpacePage::Snapshot(SpaceSnapshot {
            r#type: LitSnapshot,
            space: space.to_string(),
            epoch: epoch.to_string(),
            revision,
            entries: entries(kept),
            cursor: format!("{epoch}.{revision}"),
            next,
        }))
    }

    /// Lets [`SpaceStore::subscribe`] address an event stream by its ID; the stream gets what it is sent on the
    /// returned channel and leaves the store once the receiver or the returned token is dropped.
    pub fn attach(&self, stream: &str) -> (mpsc::UnboundedReceiver<Value>, Arc<()>) {
        let (send, receive) = mpsc::unbounded_channel();
        let alive = Arc::new(());
        let mut inner = self.inner.lock();
        inner.streams.retain(|_, stream| stream.open());
        inner.streams.insert(stream.to_string(), Attached { send, alive: Arc::downgrade(&alive), spaces: HashMap::new() });
        (receive, alive)
    }

    /// Sends each space's changes since its cursor to the stream as single updated and deleted events, then its live
    /// changes, none missed or repeated. The spaces' catch-ups read [`BATCH_SIZE`] rows in total, in order: a space
    /// whose changes do not fit what is left, every space after the rows are used up, and one with an unusable cursor
    /// get `resync` instead. Replaces earlier subscriptions of those spaces on the stream; false when no such stream
    /// is attached.
    pub fn subscribe(&self, stream: &str, requests: &[(String, String)]) -> anyhow::Result<bool> {
        let mut inner = self.inner.lock();
        let epoch = inner.epoch.clone();
        let Some(attached) = open(&mut inner, stream) else { return Ok(false) };
        let send = attached.send.clone();
        let mut budget = BATCH_SIZE;
        for (space, _) in requests {
            // Until its catch-up has gone out, a space follows nothing on this stream.
            attached.spaces.remove(space);
        }
        for (space, cursor) in requests {
            let (covered, read, events) = self.catch_up(&epoch, space, cursor, budget)?;
            budget = budget.saturating_sub(read);
            for event in events {
                let _ = send.send(event);
            }
            attached.spaces.insert(space.clone(), covered);
        }
        Ok(true)
    }

    // The changes since the subscription's cursor, one event per row in revision order, with the revision they cover
    // and the rows read; `resync` instead when they do not fit `budget` or the cursor is unusable.
    fn catch_up(&self, epoch: &str, space: &str, cursor: &str, budget: usize) -> anyhow::Result<(i64, usize, Vec<Value>)> {
        let created = oc_schema::id::now_ms() as i64;
        let resync = |read: usize| {
            let event = json!({ "id": oc_schema::id::event(), "created": created, "type": "experimental.space.resync", "data": { "space": space } });
            (0, read, vec![event])
        };
        let since = match parse(epoch, cursor) {
            Some((since, None)) if budget > 0 => since,
            _ => return Ok(resync(0)),
        };
        let read = self.db.with(|conn| rows::read(conn, space, ReadFrom::Delta { since, snapshot: false }, budget + 1))?;
        if !read.continued || read.rows.len() > budget {
            return Ok(resync(read.rows.len()));
        }
        let covered = read.rows.last().map(|row| row.revision).unwrap_or(since);
        let events = read.rows.iter().map(|row| change(space, &row.key, row.value.as_deref(), row.revision, created)).collect();
        Ok((covered, read.rows.len(), events))
    }

    /// Stops sending those spaces to the stream; false when no such stream is attached.
    pub fn unsubscribe(&self, stream: &str, spaces: &[String]) -> bool {
        let mut inner = self.inner.lock();
        let Some(attached) = open(&mut inner, stream) else { return false };
        for space in spaces {
            attached.spaces.remove(space);
        }
        true
    }
}

/// The attached stream with this ID, unless its response has ended.
fn open<'a>(inner: &'a mut Inner, stream: &str) -> Option<&'a mut Attached> {
    if inner.streams.get(stream).is_some_and(|attached| !attached.open()) {
        inner.streams.remove(stream);
    }
    inner.streams.get_mut(stream)
}

fn change(space: &str, key: &str, value: Option<&str>, revision: i64, created: i64) -> Value {
    match value {
        None => json!({
            "id": oc_schema::id::event(),
            "created": created,
            "type": "experimental.space.deleted",
            "data": { "space": space, "key": key, "revision": revision },
        }),
        Some(value) => json!({
            "id": oc_schema::id::event(),
            "created": created,
            "type": "experimental.space.updated",
            "data": { "space": space, "key": key, "value": value, "revision": revision },
        }),
    }
}

fn entries(rows: &[Row]) -> Vec<SpaceEntry> {
    rows.iter()
        .filter_map(|row| row.value.as_ref().map(|value| SpaceEntry { key: row.key.clone(), value: value.clone() }))
        .collect()
}

fn deleted(rows: &[Row]) -> Vec<String> {
    rows.iter().filter(|row| row.value.is_none()).map(|row| row.key.clone()).collect()
}

/// `epoch.revision`, or `epoch.revision.head` while a snapshot goes out. A cursor from another epoch, or one that does
/// not parse, is unusable.
pub fn parse(epoch: &str, cursor: &str) -> Option<(i64, Option<i64>)> {
    let rest = cursor.strip_prefix(epoch)?.strip_prefix('.')?;
    let parts: Vec<&str> = rest.split('.').collect();
    if parts.len() > 2 {
        return None;
    }
    // `/^\d+$/` and `Number.isSafeInteger`.
    let number = |part: &str| -> Option<i64> {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let trimmed = part.trim_start_matches('0');
        if trimmed.len() > 16 {
            return None;
        }
        let n: i64 = if trimmed.is_empty() { 0 } else { trimmed.parse().ok()? };
        (n <= 9_007_199_254_740_991).then_some(n)
    };
    let since = number(parts[0])?;
    let head = match parts.get(1) {
        Some(part) => Some(number(part)?),
        None => None,
    };
    Some((since, head))
}
