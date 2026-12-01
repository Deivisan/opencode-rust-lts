//! Space rows (`core/src/space.ts`, 2.4.3): client-defined state in the `space` table, separate from the server's own
//! `kv` table. One row per key with the revision of its last write; a deleted key keeps its row with a NULL value (a
//! tombstone), so catch-up can report the deletion. Each space keeps only its newest tombstones, so its highest
//! revision is never reissued.

use rusqlite::{Connection, OptionalExtension, params};

use crate::db::Database;

/// Client space names need at least one character, so the empty space can hold the server's own rows: the epoch and
/// each space's floor, a revision as decimal text.
const META: &str = "";

/// Tombstones a space keeps once [`purge`] runs.
pub const TOMBSTONE_LIMIT: i64 = 10_000;

fn floor_key(space: &str) -> String {
    format!("floor:{space}")
}

/// One change of a write: a value sets the space's key, `None` deletes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub space: String,
    pub key: String,
    pub value: Option<String>,
}

/// A row as read or written: `value` is `None` for a tombstone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub key: String,
    pub value: Option<String>,
    pub revision: i64,
}

/// A row a write changed, with its space.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    pub space: String,
    pub key: String,
    pub value: Option<String>,
    pub revision: i64,
}

/// What [`write`] returns: the changes that changed a row, and each space's head after them, in the order the spaces
/// first appear.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteResult {
    pub written: Vec<Written>,
    pub heads: Vec<(String, i64)>,
}

// One past the space's highest revision, read by the statement that writes the row. SQLite runs one write at a time,
// so revisions follow commit order, and purges keep the newest tombstone, so none is reissued after a restart.
const NEXT: &str = "(SELECT coalesce(max(\"revision\"), 0) + 1 FROM \"space\" WHERE \"space\" = ?1)";

/// Stores the value and returns the revision it was given.
pub fn set(conn: &Connection, space: &str, key: &str, value: &str) -> rusqlite::Result<i64> {
    conn.query_row(
        &format!(
            "INSERT INTO \"space\" (\"space\", \"key\", \"value\", \"revision\") VALUES (?1, ?2, ?3, {NEXT}) \
             ON CONFLICT (\"space\", \"key\") DO UPDATE SET \"value\" = ?3, \"revision\" = excluded.\"revision\" \
             RETURNING \"revision\""
        ),
        params![space, key, value],
        |r| r.get(0),
    )
}

/// Turns a stored value into a tombstone; returns its revision, or `None` when no value was stored.
pub fn remove(conn: &Connection, space: &str, key: &str) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        &format!(
            "UPDATE \"space\" SET \"value\" = NULL, \"revision\" = {NEXT} \
             WHERE (\"space\" = ?1 AND \"key\" = ?2 AND \"value\" IS NOT NULL) RETURNING \"revision\""
        ),
        params![space, key],
        |r| r.get(0),
    )
    .optional()
}

/// Applies the changes in order in one transaction, as if written one after another: each that changes a row takes
/// its space's next revision, so a key changed twice gets both and keeps the last. Returns those changes, and each
/// space's head after them, in the order the spaces first appear.
pub fn write(db: &Database, changes: &[Change]) -> anyhow::Result<WriteResult> {
    db.transaction(|tx| {
        let mut written = Vec::new();
        for change in changes {
            let revision = match &change.value {
                None => remove(tx, &change.space, &change.key)?,
                Some(value) => Some(set(tx, &change.space, &change.key, value)?),
            };
            if let Some(revision) = revision {
                written.push(Written {
                    space: change.space.clone(),
                    key: change.key.clone(),
                    value: change.value.clone(),
                    revision,
                });
            }
        }
        let mut heads: Vec<(String, i64)> = Vec::new();
        for change in changes {
            if heads.iter().any(|(space, _)| *space == change.space) {
                continue;
            }
            let last = written.iter().rev().find(|row| row.space == change.space).map(|row| row.revision);
            let revision = match last {
                Some(revision) => revision,
                None => head(tx, &change.space)?,
            };
            heads.push((change.space.clone(), revision));
        }
        Ok(WriteResult { written, heads })
    })
}

/// Purges the space's oldest tombstones past `limit` and raises its floor to the highest one purged.
pub fn purge(db: &Database, space: &str, limit: i64) -> anyhow::Result<()> {
    db.transaction(|tx| {
        let stored: i64 = tx.query_row(
            "SELECT count(*) FROM \"space\" WHERE (\"space\" = ?1 AND \"value\" IS NULL)",
            [space],
            |r| r.get(0),
        )?;
        if stored <= limit {
            return Ok(());
        }
        // The newest tombstones stay, so the space's highest revision does not move.
        let purged: Option<i64> = tx
            .query_row(
                "SELECT \"revision\" FROM \"space\" WHERE (\"space\" = ?1 AND \"value\" IS NULL) \
                 ORDER BY \"revision\" ASC LIMIT 1 OFFSET ?2",
                params![space, stored - limit - 1],
                |r| r.get(0),
            )
            .optional()?;
        let Some(purged) = purged else {
            anyhow::bail!("Space tombstones changed inside their transaction");
        };
        tx.execute(
            "DELETE FROM \"space\" WHERE ((\"space\" = ?1 AND \"value\" IS NULL) AND \"revision\" <= ?2)",
            params![space, purged],
        )?;
        tx.execute(
            "INSERT INTO \"space\" (\"space\", \"key\", \"value\", \"revision\") VALUES (?1, ?2, ?3, 0) \
             ON CONFLICT (\"space\", \"key\") DO UPDATE SET \"value\" = ?3",
            params![META, floor_key(space), purged.to_string()],
        )?;
        Ok(())
    })
}

/// The highest purged revision of the space, 0 before any: a delta needs a cursor at or above it.
pub fn floor(conn: &Connection, space: &str) -> rusqlite::Result<i64> {
    let value: Option<Option<String>> = conn
        .query_row(
            "SELECT \"value\" FROM \"space\" WHERE (\"space\" = ?1 AND \"key\" = ?2)",
            params![META, floor_key(space)],
            |r| r.get(0),
        )
        .optional()?;
    // `Number(row?.value ?? 0)`
    Ok(value.flatten().and_then(|v| v.trim().parse::<i64>().ok()).unwrap_or(0))
}

/// The space's highest revision, 0 before its first write.
pub fn head(conn: &Connection, space: &str) -> rusqlite::Result<i64> {
    let max: Option<i64> =
        conn.query_row("SELECT max(\"revision\") FROM \"space\" WHERE \"space\" = ?1", [space], |r| r.get(0))?;
    Ok(max.unwrap_or(0))
}

/// Where a read starts. A delta is every row after `since`, tombstones included; with `snapshot`, a space that never
/// reached `since` or no longer holds every deletion after it gives a snapshot instead. A snapshot is the live rows
/// after `since` up to `until`, or from 0 up to the head without `until` or when the head is below it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadFrom {
    Delta { since: i64, snapshot: bool },
    Snapshot { since: i64, until: Option<i64> },
}

/// What [`read`] returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Read {
    pub head: i64,
    pub continued: bool,
    pub rows: Vec<Row>,
}

/// The statement [`read`] runs, with `?1` the space, `?2` its floor key, `?3` `since`, `?4` `until` and `?5` the
/// limit.
pub fn read_sql(from: &ReadFrom) -> String {
    let continued = match from {
        ReadFrom::Delta { .. } => {
            "head >= ?3 AND coalesce((\
               SELECT CAST(\"value\" AS INTEGER) FROM \"space\" WHERE \"space\" = '' AND \"key\" = ?2\
             ), 0) <= ?3"
        }
        ReadFrom::Snapshot { until: None, .. } => "0",
        ReadFrom::Snapshot { until: Some(_), .. } => "head >= ?4",
    };
    // A branch that does not apply gets an empty range rather than a condition, which SQLite would check on every row.
    let live = |since: &str, until: &str| {
        format!(
            "SELECT \"key\", \"value\", \"revision\" FROM \"space\" \
             WHERE \"space\" = ?1 AND \"value\" IS NOT NULL AND \"revision\" > {since} AND \"revision\" <= {until} \
             ORDER BY \"revision\" LIMIT ?5"
        )
    };
    let delta = "SELECT \"key\", \"value\", \"revision\" FROM \"space\" \
                 WHERE \"space\" = ?1 AND \"revision\" > (SELECT CASE WHEN continued THEN ?3 ELSE head END FROM meta) \
                 ORDER BY \"revision\" LIMIT ?5";
    let rows = match from {
        ReadFrom::Snapshot { until, .. } => live(
            "(SELECT CASE WHEN continued THEN ?3 ELSE 0 END FROM meta)",
            if until.is_some() {
                "(SELECT CASE WHEN continued THEN ?4 ELSE head END FROM meta)"
            } else {
                "(SELECT CASE WHEN continued THEN 0 ELSE head END FROM meta)"
            },
        ),
        ReadFrom::Delta { snapshot: true, .. } => format!(
            "SELECT * FROM ({delta}) UNION ALL SELECT * FROM ({})",
            live("0", "(SELECT CASE WHEN continued THEN 0 ELSE head END FROM meta)")
        ),
        ReadFrom::Delta { snapshot: false, .. } => delta.to_string(),
    };
    format!(
        "WITH meta AS MATERIALIZED (\
           SELECT head, {continued} AS continued \
           FROM (SELECT coalesce((SELECT max(\"revision\") FROM \"space\" WHERE \"space\" = ?1), 0) AS head)\
         ) \
         SELECT meta.head, meta.continued, page.\"key\", page.\"value\", page.\"revision\" \
         FROM meta LEFT JOIN ({rows}) AS page \
         ORDER BY page.\"revision\""
    )
}

/// The space's head and up to `limit` rows from `from` in revision order, read by one statement and so from one
/// snapshot of the database. `continued` is false when the rows are a snapshot from 0 to the head instead, or none for
/// a delta without `snapshot`. Deltas read one range of the revision index, snapshots one of the live index.
pub fn read(conn: &Connection, space: &str, from: ReadFrom, limit: usize) -> rusqlite::Result<Read> {
    let (since, until) = match from {
        ReadFrom::Delta { since, .. } => (since, None),
        ReadFrom::Snapshot { since, until } => (since, until),
    };
    let mut stmt = conn.prepare_cached(&read_sql(&from))?;
    let mut head = 0;
    let mut continued = false;
    let mut rows = Vec::new();
    let mut first = true;
    let mut query = stmt.query(params![space, floor_key(space), since, until, limit as i64])?;
    while let Some(row) = query.next()? {
        if first {
            head = row.get::<_, Option<i64>>(0)?.unwrap_or(0);
            continued = row.get::<_, Option<i64>>(1)?.unwrap_or(0) == 1;
            first = false;
        }
        let key: Option<String> = row.get(2)?;
        let revision: Option<i64> = row.get(4)?;
        if let (Some(key), Some(revision)) = (key, revision) {
            rows.push(Row { key, value: row.get(3)?, revision });
        }
    }
    Ok(Read { head, continued, rows })
}

fn epoch_row(conn: &Connection) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT \"value\" FROM \"space\" WHERE (\"space\" = ?1 AND \"key\" = 'epoch')",
        [META],
        |r| r.get::<_, Option<String>>(0),
    )
    .optional()
    .map(Option::flatten)
}

/// This database's epoch: created once in the empty space, which no client can name, then kept.
pub fn epoch(db: &Database) -> anyhow::Result<String> {
    db.with(|conn| {
        conn.execute(
            "INSERT INTO \"space\" (\"space\", \"key\", \"value\", \"revision\") VALUES (?1, 'epoch', ?2, 0) \
             ON CONFLICT DO NOTHING",
            params![META, uuid::Uuid::new_v4().to_string()],
        )?;
        epoch_row(conn)
    })?
    .ok_or_else(|| anyhow::anyhow!("Space epoch is missing"))
}

/// Replaces the epoch, so every client's cursor becomes unusable and it reads a fresh snapshot, as after a restore.
pub fn reset_epoch(db: &Database) -> anyhow::Result<String> {
    let value = uuid::Uuid::new_v4().to_string();
    db.with(|conn| {
        conn.execute(
            "INSERT INTO \"space\" (\"space\", \"key\", \"value\", \"revision\") VALUES (?1, 'epoch', ?2, 0) \
             ON CONFLICT (\"space\", \"key\") DO UPDATE SET \"value\" = ?2",
            params![META, value],
        )
    })?;
    Ok(value)
}
