//! `SessionSearchIndex` (`core/src/session/search-index.ts`, 2.4.5): a full-text index of session titles and message
//! text that SQLite maintains itself. Triggers on the source tables reindex changed rows from the
//! `session_search_source` view, so no process has to keep up. The `compact` layout is a contentless FTS5 table that
//! removes entries by rowid (contentless_delete, SQLite 3.43+); the `text` layout keeps the indexed text in
//! `session_search_document`, for an SQLite without it.
//!
//! The SQL here is upstream's, byte for byte: a database stays usable by both, and an index either built is reused by
//! the other (the tests pin it with upstream's hashes).

use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Map, Value};

use oc_storage::Database;

/// Bump when the columns, tokenizer, triggers or extracted text change, so [`ensure`] rebuilds.
pub const VERSION: i64 = 1;

/// Whether each message type's text is indexed.
pub const MESSAGE_TYPES: &[(&str, bool)] = &[
    ("user", true),
    ("assistant", true),
    ("compaction", true),
    ("agent-switched", false),
    ("model-switched", false),
    ("location-switched", false),
    ("synthetic", false),
    ("system", false),
    ("skill", false),
    ("shell", false),
    ("idle", false),
];

/// Characters indexed per column. Longer text is nearly always a pasted log or file; its start is enough to find it.
pub const MAX_TEXT: usize = 64 * 1024;
/// Stored bytes a build chunk reads at most, beyond its first message.
pub const MAX_CHUNK_BYTES: i64 = 1024 * 1024;
pub const CHUNK_LIMIT: usize = 50;

const STATE_KEY: &str = "session.search";
const COLUMNS: &str = "title, summary, user_text, assistant_text";
const TOKENIZER: &str = "tokenize='porter unicode61 remove_diacritics 2'";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    Compact,
    Text,
}

impl Layout {
    pub fn as_str(self) -> &'static str {
        match self {
            Layout::Compact => "compact",
            Layout::Text => "text",
        }
    }

    fn parse(s: &str) -> Option<Layout> {
        match s {
            "compact" => Some(Layout::Compact),
            "text" => Some(Layout::Text),
            _ => None,
        }
    }
}

/// `SessionSearchIndex.State`, as stored in `kv['session.search']`.
#[derive(Debug, Clone, PartialEq)]
pub struct State {
    pub version: i64,
    pub layout: Layout,
    /// `building`, `done` or `failed`.
    pub status: String,
    /// Titles go first, ascending ID (newest first); then messages, descending ID (newest first).
    pub phase: String,
    pub after: Option<String>,
    /// Sessions and messages visited, of `total` counted when the build started.
    pub processed: i64,
    pub total: i64,
    pub skipped: i64,
    pub error: Option<String>,
}

impl State {
    /// `Schema.encodeSync(State)`: keys in schema order, optional ones left out.
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("version".into(), json!(self.version));
        m.insert("layout".into(), json!(self.layout.as_str()));
        m.insert("status".into(), json!(self.status));
        m.insert("phase".into(), json!(self.phase));
        if let Some(after) = &self.after {
            m.insert("after".into(), json!(after));
        }
        m.insert("processed".into(), json!(self.processed));
        m.insert("total".into(), json!(self.total));
        m.insert("skipped".into(), json!(self.skipped));
        if let Some(error) = &self.error {
            m.insert("error".into(), json!(error));
        }
        Value::Object(m)
    }

    fn from_value(v: &Value) -> Option<State> {
        let o = v.as_object()?;
        let num = |k: &str| o.get(k).and_then(Value::as_f64).map(|n| n as i64);
        let status = o.get("status")?.as_str().filter(|s| matches!(*s, "building" | "done" | "failed"))?;
        let phase = o.get("phase")?.as_str().filter(|s| matches!(*s, "titles" | "messages"))?;
        let opt_str = |k: &str| -> Option<Option<String>> {
            match o.get(k) {
                None => Some(None),
                Some(Value::String(s)) => Some(Some(s.clone())),
                Some(_) => None,
            }
        };
        Some(State {
            version: num("version")?,
            layout: Layout::parse(o.get("layout")?.as_str()?)?,
            status: status.into(),
            phase: phase.into(),
            after: opt_str("after")?,
            processed: num("processed")?,
            total: num("total")?,
            skipped: num("skipped")?,
            error: opt_str("error")?,
        })
    }
}

/// What `kv['session.search']` holds: a state this version decodes, or only a version (a newer index).
#[derive(Debug, Clone, PartialEq)]
pub enum Stored {
    State(State),
    Version(i64),
}

impl Stored {
    fn version(&self) -> i64 {
        match self {
            Stored::State(s) => s.version,
            Stored::Version(v) => *v,
        }
    }
}

/// A state this version wrote and can read.
fn current(stored: Option<&Stored>) -> Option<&State> {
    match stored {
        Some(Stored::State(s)) if s.version == VERSION => Some(s),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Ensured {
    Newer,
    Unsupported(String),
    Ready(State),
}

/// An SQLite failure: a generic `SQLITE_ERROR` (syntax, unknown function, option, table or module) means the
/// feature is unsupported or the query malformed; anything else (locks, corruption) is a defect.
pub fn is_query_error(error: &anyhow::Error) -> bool {
    error.chain().any(|e| match e.downcast_ref::<rusqlite::Error>() {
        Some(rusqlite::Error::SqliteFailure(f, _)) => (f.extended_code & 0xff) == 1,
        Some(rusqlite::Error::SqlInputError { error, .. }) => (error.extended_code & 0xff) == 1,
        _ => false,
    })
}

/// SQLITE_BUSY or SQLITE_LOCKED: another connection held the write lock past busy_timeout.
pub fn is_busy(error: &anyhow::Error) -> bool {
    error.chain().any(|e| match e.downcast_ref::<rusqlite::Error>() {
        Some(rusqlite::Error::SqliteFailure(f, _)) => matches!(f.extended_code & 0xff, 5 | 6),
        _ => false,
    })
}

fn sqlite_message(error: &anyhow::Error) -> String {
    for e in error.chain() {
        match e.downcast_ref::<rusqlite::Error>() {
            Some(rusqlite::Error::SqliteFailure(f, message)) => return message.clone().unwrap_or_else(|| f.to_string()),
            Some(rusqlite::Error::SqlInputError { msg, .. }) => return msg.clone(),
            _ => {}
        }
    }
    error.to_string()
}

fn indexed() -> String {
    MESSAGE_TYPES.iter().filter(|(_, on)| *on).map(|(t, _)| format!("'{t}'")).collect::<Vec<_>>().join(", ")
}

/// Letters the tokenizer's remove_diacritics leaves alone because they aren't a base letter plus a mark, as in
/// Lucene's ASCII folding: "hóa đơn" is indexed as "hoa don". A search has to fold its words the same way.
pub const FOLDS: &[(&str, &str)] = &[
    ("đ", "d"),
    ("Đ", "D"),
    ("ð", "d"),
    ("Ð", "D"),
    ("ł", "l"),
    ("Ł", "L"),
    ("ø", "o"),
    ("Ø", "O"),
    ("ħ", "h"),
    ("Ħ", "H"),
    ("ı", "i"),
    ("ŋ", "n"),
    ("Ŋ", "N"),
    ("ß", "ss"),
    ("æ", "ae"),
    ("Æ", "AE"),
    ("œ", "oe"),
    ("Œ", "OE"),
    ("þ", "th"),
    ("Þ", "TH"),
];

fn fold(column: &str) -> String {
    let text = FOLDS.iter().fold(column.to_string(), |text, (from, to)| format!("replace({text}, '{from}', '{to}')"));
    format!("{text} AS {column}")
}

/// `foldText`: the same extra-letter ASCII folds the source view indexes.
pub fn fold_text(value: &str) -> String {
    FOLDS.iter().fold(value.to_string(), |text, (from, to)| text.replace(from, to))
}

/// One row per title or message with text to index: user text, a finished assistant's text (part rows, then inline
/// content), a completed compaction's summary.
fn source_view() -> String {
    let m = MAX_TEXT;
    let indexed = indexed();
    format!(
        "CREATE VIEW session_search_source AS
SELECT source_id, session_id, {}, {}, {}, {} FROM (
  SELECT id AS source_id, id AS session_id, substr(title, 1, {m}) AS title, NULL AS summary, NULL AS user_text, NULL AS assistant_text
  FROM session_v2 WHERE trim(coalesce(title, '')) <> ''
  UNION ALL
  SELECT m.id, m.session_id, NULL,
    CASE WHEN m.type = 'compaction' AND json_extract(m.data, '$.status') = 'completed'
      THEN nullif(substr(json_extract(m.data, '$.summary'), 1, {m}), '') END,
    CASE WHEN m.type = 'user' THEN nullif(substr(json_extract(m.data, '$.text'), 1, {m}), '') END,
    CASE WHEN m.type = 'assistant' AND json_extract(m.data, '$.time.completed') IS NOT NULL THEN substr((
      SELECT group_concat(t, char(10) || char(10)) FROM (
        SELECT 0 AS o, p.ordinal AS k, substr(json_extract(p.data, '$.text'), 1, {m}) AS t
        FROM session_part AS p WHERE p.message_id = m.id AND p.type = 'text' AND json_valid(p.data)
        UNION ALL
        SELECT 1, c.key, substr(json_extract(m.data, c.fullkey || '.text'), 1, {m})
        FROM json_each(m.data, '$.content') AS c WHERE json_extract(m.data, c.fullkey || '.type') = 'text'
        ORDER BY 1, 2
      ) WHERE trim(t) <> ''
    ), 1, {m}) END
  FROM session_message AS m
  WHERE m.type IN ({indexed}) AND json_valid(m.data) AND json_type(m.data) = 'object'
) WHERE coalesce(title, summary, user_text, assistant_text) IS NOT NULL",
        fold("title"),
        fold("summary"),
        fold("user_text"),
        fold("assistant_text"),
    )
}

// OR and CASE short-circuit, so json_extract never sees invalid JSON.
fn finished(row: &str) -> String {
    format!("({row}.type <> 'assistant' OR NOT json_valid({row}.data) OR json_extract({row}.data, '$.time.completed') IS NOT NULL)")
}

fn parent_finished(row: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM session_message AS m WHERE m.id = {row}.message_id AND m.type = 'assistant' AND json_valid(m.data) AND json_extract(m.data, '$.time.completed') IS NOT NULL)"
    )
}

fn remove(layout: Layout, id: &str) -> String {
    match layout {
        Layout::Compact => format!(
            "DELETE FROM session_search WHERE rowid = (SELECT id FROM session_search_document WHERE source_id = {id});\n       DELETE FROM session_search_document WHERE source_id = {id};"
        ),
        Layout::Text => format!("DELETE FROM session_search_document WHERE source_id = {id};"),
    }
}

fn reindex(layout: Layout, id: &str, session: &str) -> String {
    match layout {
        Layout::Compact => format!(
            "{}\n       INSERT INTO session_search_document (source_id, session_id) VALUES ({id}, {session});\n       INSERT INTO session_search (rowid, {COLUMNS})\n         SELECT document.id, source.title, source.summary, source.user_text, source.assistant_text\n         FROM session_search_source AS source, session_search_document AS document\n         WHERE source.source_id = {id} AND document.source_id = {id};",
            remove(Layout::Compact, id)
        ),
        Layout::Text => format!(
            "DELETE FROM session_search_document WHERE source_id = {id};\n       INSERT INTO session_search_document (source_id, session_id, {COLUMNS})\n         SELECT source_id, session_id, {COLUMNS} FROM session_search_source WHERE source_id = {id};"
        ),
    }
}

/// A streaming assistant is not indexed until it finishes, so it keeps its last finished text meanwhile.
fn source_triggers(layout: Layout) -> Vec<(&'static str, String)> {
    let indexed = indexed();
    vec![
        (
            "session_search_message_insert",
            format!("AFTER INSERT ON session_message WHEN NEW.type IN ({indexed}) AND {} BEGIN {} END", finished("NEW"), reindex(layout, "NEW.id", "NEW.session_id")),
        ),
        (
            "session_search_message_update",
            format!(
                "AFTER UPDATE OF type, data ON session_message WHEN (NEW.type IN ({indexed}) AND {}) OR (OLD.type IN ({indexed}) AND NEW.type NOT IN ({indexed})) BEGIN {} END",
                finished("NEW"),
                reindex(layout, "NEW.id", "NEW.session_id")
            ),
        ),
        ("session_search_message_delete", format!("AFTER DELETE ON session_message WHEN OLD.type IN ({indexed}) BEGIN {} END", remove(layout, "OLD.id"))),
        (
            "session_search_part_insert",
            format!("AFTER INSERT ON session_part WHEN NEW.type = 'text' AND {} BEGIN {} END", parent_finished("NEW"), reindex(layout, "NEW.message_id", "NEW.session_id")),
        ),
        (
            "session_search_part_update",
            format!(
                "AFTER UPDATE OF type, data, ordinal ON session_part WHEN (NEW.type = 'text' OR OLD.type = 'text') AND {} BEGIN {} END",
                parent_finished("NEW"),
                reindex(layout, "NEW.message_id", "NEW.session_id")
            ),
        ),
        // In a cascade from session_message or session_v2, the parent row is already gone, so this is skipped and the
        // message's own trigger removes the entry.
        (
            "session_search_part_delete",
            format!(
                "AFTER DELETE ON session_part WHEN OLD.type = 'text' AND EXISTS (SELECT 1 FROM session_v2 AS s WHERE s.id = OLD.session_id) AND {} BEGIN {} END",
                parent_finished("OLD"),
                reindex(layout, "OLD.message_id", "OLD.session_id")
            ),
        ),
        (
            "session_search_session_insert",
            format!("AFTER INSERT ON session_v2 WHEN trim(coalesce(NEW.title, '')) <> '' BEGIN {} END", reindex(layout, "NEW.id", "NEW.id")),
        ),
        (
            "session_search_session_update",
            format!("AFTER UPDATE OF title ON session_v2 WHEN NEW.title IS NOT OLD.title BEGIN {} END", reindex(layout, "NEW.id", "NEW.id")),
        ),
        ("session_search_session_delete", format!("AFTER DELETE ON session_v2 BEGIN {} END", remove(layout, "OLD.id"))),
    ]
}

fn fts(name: &str, layout: Layout) -> String {
    match layout {
        Layout::Compact => format!("CREATE VIRTUAL TABLE {name} USING fts5({COLUMNS}, content='', contentless_delete=1, {TOKENIZER})"),
        Layout::Text => format!(
            "CREATE VIRTUAL TABLE {name} USING fts5({COLUMNS}, content='session_search_document', content_rowid='id', {TOKENIZER})"
        ),
    }
}

fn document_table(layout: Layout) -> String {
    match layout {
        Layout::Compact => {
            "CREATE TABLE session_search_document (id INTEGER PRIMARY KEY, source_id TEXT NOT NULL UNIQUE, session_id TEXT NOT NULL)".into()
        }
        Layout::Text => format!(
            "CREATE TABLE session_search_document (id INTEGER PRIMARY KEY, source_id TEXT NOT NULL UNIQUE, session_id TEXT NOT NULL, {COLUMNS})"
        ),
    }
}

/// The document table's own triggers: external content needs the indexed text to remove an entry.
fn layout_triggers(layout: Layout) -> Vec<(&'static str, String)> {
    match layout {
        Layout::Compact => vec![],
        Layout::Text => vec![
            (
                "session_search_document_insert",
                format!(
                    "AFTER INSERT ON session_search_document BEGIN\n        INSERT INTO session_search (rowid, {COLUMNS}) VALUES (NEW.id, NEW.title, NEW.summary, NEW.user_text, NEW.assistant_text);\n      END"
                ),
            ),
            (
                "session_search_document_delete",
                format!(
                    "AFTER DELETE ON session_search_document BEGIN\n        INSERT INTO session_search (session_search, rowid, {COLUMNS}) VALUES ('delete', OLD.id, OLD.title, OLD.summary, OLD.user_text, OLD.assistant_text);\n      END"
                ),
            ),
        ],
    }
}

const TABLES: [&str; 2] = ["session_search", "session_search_document"];

fn expected(layout: Layout) -> Vec<String> {
    let mut names: Vec<String> = TABLES.iter().map(|s| s.to_string()).collect();
    names.push("session_search_source".into());
    names.extend(source_triggers(layout).into_iter().map(|(n, _)| n.to_string()));
    names.extend(layout_triggers(layout).into_iter().map(|(n, _)| n.to_string()));
    names
}

fn names(c: &Connection, sql: &str) -> rusqlite::Result<std::collections::HashSet<String>> {
    let mut s = c.prepare(sql)?;
    s.query_map([], |r| r.get::<_, String>(0))?.collect()
}

fn read_state(c: &Connection) -> rusqlite::Result<Option<Stored>> {
    let raw: Option<String> = c.query_row("SELECT value FROM kv WHERE key = ?", [STATE_KEY], |r| r.get(0)).optional()?;
    Ok(raw.and_then(|raw| {
        let v: Value = serde_json::from_str(&raw).ok()?;
        if let Some(state) = State::from_value(&v) {
            return Some(Stored::State(state));
        }
        v.get("version").and_then(Value::as_f64).map(|n| Stored::Version(n as i64))
    }))
}

fn write_state(c: &Connection, state: &State) -> rusqlite::Result<()> {
    let value = state.to_value().to_string();
    let now = oc_storage::db::now_ms();
    c.execute(
        "INSERT INTO kv (key, value, time_created, time_updated) VALUES (?1, ?2, ?3, ?3) ON CONFLICT(key) DO UPDATE SET value = ?2, time_updated = ?3",
        rusqlite::params![STATE_KEY, value, now],
    )?;
    Ok(())
}

/// Only a generic SQLITE_ERROR means unsupported; returns why. Other failures are errors.
fn capability(result: anyhow::Result<()>) -> anyhow::Result<Option<String>> {
    match result {
        Ok(()) => Ok(None),
        Err(e) if is_query_error(&e) => Ok(Some(sqlite_message(&e))),
        Err(e) => Err(e),
    }
}

/// The triggers read sources with the JSON functions, and the index must open.
fn probe(db: &Database, index: bool) -> anyhow::Result<Option<String>> {
    let json = capability(db.with(|c| {
        c.query_row(
            r#"SELECT json_extract('{"a":[1]}', '$.a'), json_valid('{}'), json_type('{}'), (SELECT count(*) FROM json_each('[1]'))"#,
            [],
            |_| Ok(()),
        )
    }))?;
    if json.is_some() || !index {
        return Ok(json);
    }
    capability(db.with(|c| {
        let mut s = c.prepare("SELECT rowid FROM session_search WHERE rowid = 0")?;
        let _ = s.query_map([], |_| Ok(()))?.count();
        Ok(())
    }))
}

/// `None` when this SQLite can create the layout's FTS table.
fn creatable(db: &Database, layout: Layout) -> anyhow::Result<Option<String>> {
    capability(db.immediate(|c| {
        c.execute_batch(&fts("session_search_probe", layout))?;
        c.execute_batch("DROP TABLE session_search_probe")?;
        Ok(())
    }))
}

fn pick(db: &Database) -> anyhow::Result<Result<Layout, String>> {
    if creatable(db, Layout::Compact)?.is_none() {
        return Ok(Ok(Layout::Compact));
    }
    Ok(match creatable(db, Layout::Text)? {
        Some(reason) => Err(reason),
        None => Ok(Layout::Text),
    })
}

/// Drops the view and every search trigger.
fn unlink(c: &Connection) -> rusqlite::Result<()> {
    let triggers: Vec<String> = {
        let mut s = c.prepare("SELECT name FROM sqlite_master WHERE type = 'trigger' AND name GLOB 'session_search*'")?;
        s.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
    };
    for name in triggers {
        c.execute_batch(&format!("DROP TRIGGER {name}"))?;
    }
    c.execute_batch("DROP VIEW IF EXISTS session_search_source")
}

fn link(c: &Connection, layout: Layout) -> rusqlite::Result<()> {
    c.execute_batch(&source_view())?;
    for (name, body) in layout_triggers(layout).into_iter().chain(source_triggers(layout)) {
        c.execute_batch(&format!("CREATE TRIGGER {name} {body}"))?;
    }
    Ok(())
}

fn reset(c: &Connection, layout: Layout) -> rusqlite::Result<()> {
    unlink(c)?;
    for name in TABLES {
        c.execute_batch(&format!("DROP TABLE IF EXISTS {name}"))?;
    }
    c.execute_batch(&document_table(layout))?;
    c.execute_batch(&fts("session_search", layout))?;
    link(c, layout)
}

fn total(c: &Connection) -> rusqlite::Result<i64> {
    c.query_row("SELECT (SELECT count(*) FROM session_v2) + (SELECT count(*) FROM session_message) AS count", [], |r| r.get(0))
}

/// Creates the index and its triggers, or recreates them when the version is older or an object is gone, and starts a
/// build. An index from a newer version is left alone so two versions sharing a database don't keep rebuilding it.
pub fn ensure(db: &Database) -> anyhow::Result<Ensured> {
    let present = db.with(|c| {
        names(c, "SELECT name FROM sqlite_master WHERE name GLOB 'session_search*' AND type IN ('table', 'view', 'trigger')")
    })?;
    if let Some(reason) = probe(db, present.contains("session_search"))? {
        return Ok(Ensured::Unsupported(reason));
    }
    let before = db.with(read_state)?;
    if before.as_ref().is_some_and(|s| s.version() > VERSION) {
        return Ok(Ensured::Newer);
    }
    if let Some(state) = current(before.as_ref())
        && expected(state.layout).iter().all(|n| present.contains(n))
    {
        return Ok(Ensured::Ready(state.clone()));
    }
    // An index this version built keeps its layout while this SQLite can still create it.
    let kept = match current(before.as_ref()) {
        Some(state) if creatable(db, state.layout)?.is_none() => Some(state.layout),
        _ => None,
    };
    let layout = match kept {
        Some(layout) => layout,
        None => match pick(db)? {
            Ok(layout) => layout,
            Err(reason) => return Ok(Ensured::Unsupported(reason)),
        },
    };
    db.immediate(|c| {
        // Another server may have rebuilt it meanwhile.
        let state = read_state(c)?;
        if state.as_ref().is_some_and(|s| s.version() > VERSION) {
            return Ok(Ensured::Newer);
        }
        let present = names(c, "SELECT name FROM sqlite_master WHERE name GLOB 'session_search*'")?;
        if let Some(state) = current(state.as_ref())
            && state.layout == layout
            && expected(layout).iter().all(|n| present.contains(n))
        {
            return Ok(Ensured::Ready(state.clone()));
        }
        reset(c, layout)?;
        let next = State {
            version: VERSION,
            layout,
            status: "building".into(),
            phase: "titles".into(),
            after: None,
            processed: 0,
            total: total(c)?,
            skipped: 0,
            error: None,
        };
        write_state(c, &next)?;
        Ok(Ensured::Ready(next))
    })
}

/// Bulk-reindexes a batch of sources using bound `IN (?, ...)` lists on `source.source_id`.
fn reindex_batch(c: &Connection, layout: Layout, rows: &[(String, String)]) -> rusqlite::Result<()> {
    for batch in rows.chunks(CHUNK_LIMIT) {
        let marks = vec!["?"; batch.len()].join(", ");
        let ids: Vec<&str> = batch.iter().map(|(id, _)| id.as_str()).collect();
        let ids = rusqlite::params_from_iter(ids);
        if layout == Layout::Text {
            c.execute(&format!("DELETE FROM session_search_document WHERE source_id IN ({marks})"), ids.clone())?;
            c.execute(
                &format!(
                    "INSERT INTO session_search_document (source_id, session_id, {COLUMNS}) SELECT source_id, session_id, {COLUMNS} FROM session_search_source WHERE source_id IN ({marks})"
                ),
                ids,
            )?;
            continue;
        }
        c.execute(
            &format!("DELETE FROM session_search WHERE rowid IN (SELECT id FROM session_search_document WHERE source_id IN ({marks}))"),
            ids.clone(),
        )?;
        c.execute(&format!("DELETE FROM session_search_document WHERE source_id IN ({marks})"), ids.clone())?;
        let values = vec!["(?, ?)"; batch.len()].join(", ");
        let pairs: Vec<&str> = batch.iter().flat_map(|(id, session)| [id.as_str(), session.as_str()]).collect();
        c.execute(&format!("INSERT INTO session_search_document (source_id, session_id) VALUES {values}"), rusqlite::params_from_iter(pairs))?;
        c.execute(
            &format!(
                "INSERT INTO session_search (rowid, {COLUMNS}) SELECT document.id, source.title, source.summary, source.user_text, source.assistant_text FROM session_search_source AS source JOIN session_search_document AS document ON document.source_id = source.source_id WHERE source.source_id IN ({marks})"
            ),
            ids,
        )?;
    }
    Ok(())
}

/// The first message always fits, so a larger one still progresses.
fn budget<T>(rows: Vec<(T, i64)>) -> Vec<T> {
    let mut picked = Vec::new();
    let mut bytes = 0;
    for (row, size) in rows {
        if !picked.is_empty() && bytes + size > MAX_CHUNK_BYTES {
            break;
        }
        picked.push(row);
        bytes += size;
    }
    picked
}

/// Indexes the next chunk of the build and advances the cursor in the same IMMEDIATE transaction. Titles are indexed
/// `limit` at a time; messages also stop at [`MAX_CHUNK_BYTES`] of stored rows, the first always fitting. `skip`
/// passes the next rows without indexing them, for a row that fails on its own. Returns whether the build is done.
pub fn build_chunk(db: &Database, limit: Option<usize>, skip: bool) -> anyhow::Result<bool> {
    let limit = limit.unwrap_or(CHUNK_LIMIT);
    db.immediate(|c| {
        let stored = read_state(c)?;
        let Some(state) = current(stored.as_ref()).filter(|s| s.status == "building").cloned() else { return Ok(true) };
        let counted = |state: &mut State, visited: usize| {
            state.processed += visited as i64;
            if skip {
                state.skipped += visited as i64;
            }
        };
        if state.phase == "titles" {
            // Session IDs descend over time, so ascending order is newest first.
            let rows: Vec<String> = {
                let mut s = c.prepare(match &state.after {
                    None => "SELECT id FROM session_v2 WHERE 1 = 1 ORDER BY id LIMIT ?2",
                    Some(_) => "SELECT id FROM session_v2 WHERE id > ?1 ORDER BY id LIMIT ?2",
                })?;
                s.query_map(rusqlite::params![state.after, limit as i64], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
            };
            if !rows.is_empty() && !skip {
                let pairs: Vec<(String, String)> = rows.iter().map(|id| (id.clone(), id.clone())).collect();
                reindex_batch(c, state.layout, &pairs)?;
            }
            let mut next = state.clone();
            counted(&mut next, rows.len());
            if rows.len() < limit {
                next.phase = "messages".into();
                next.after = None;
            } else {
                next.after = rows.last().cloned();
            }
            write_state(c, &next)?;
            return Ok(false);
        }
        // Message IDs ascend over time, so descending order is newest first. `octet_length` reads only the record
        // header but needs SQLite 3.43+, like the compact layout.
        let size = if state.layout == Layout::Compact { "octet_length" } else { "length" };
        let indexed = indexed();
        let before = if state.after.is_some() { "id < ?1" } else { "1 = 1 OR ?1 IS NULL" };
        let query = format!(
            "SELECT message.id, message.session_id AS session,
          CASE WHEN message.type IN ({indexed}) THEN 1 ELSE 0 END AS indexed,
          CASE WHEN message.type IN ({indexed}) THEN {size}(message.data) + coalesce((
            SELECT sum({size}(part.data)) FROM session_part AS part WHERE part.message_id = message.id
          ), 0) ELSE 0 END AS bytes
        FROM session_message AS message WHERE {before}
        ORDER BY message.id DESC LIMIT ?2"
        );
        let candidates: Vec<((String, String, bool), i64)> = {
            let mut s = c.prepare(&query)?;
            s
                .query_map(rusqlite::params![state.after, limit as i64], |r| {
                    Ok(((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)? == 1), r.get::<_, Option<i64>>(3)?.unwrap_or(0)))
                })?
                .collect::<rusqlite::Result<_>>()?
        };
        let count = candidates.len();
        let picked = budget(candidates);
        let last = picked.last().map(|(id, _, _)| id.clone());
        let indexed: Vec<(String, String)> = picked.iter().filter(|(_, _, i)| *i).map(|(id, s, _)| (id.clone(), s.clone())).collect();
        if !indexed.is_empty() && !skip {
            reindex_batch(c, state.layout, &indexed)?;
        }
        let done = last.is_none() || (count < limit && picked.len() == count);
        let mut next = state.clone();
        counted(&mut next, picked.len());
        if done {
            next.status = "done".into();
        } else {
            next.after = last;
        }
        write_state(c, &next)?;
        Ok(done)
    })
}

fn update(db: &Database, change: impl FnOnce(&State) -> Option<State>) -> anyhow::Result<()> {
    db.immediate(|c| {
        let stored = read_state(c)?;
        if let Some(next) = current(stored.as_ref()).and_then(change) {
            write_state(c, &next)?;
        }
        Ok(())
    })
}

/// Marks the build failed for this version, so it is not retried until the version changes or [`retry`].
pub fn fail(db: &Database, error: &str) -> anyhow::Result<()> {
    update(db, |state| {
        (state.status == "building").then(|| State { status: "failed".into(), error: Some(error.to_string()), ..state.clone() })
    })
}

/// Restarts a failed build from the beginning. Reindexing replaces existing entries, so the index stays usable
/// meanwhile.
pub fn retry(db: &Database) -> anyhow::Result<()> {
    update(db, |state| {
        (state.status == "failed").then(|| State {
            status: "building".into(),
            phase: "titles".into(),
            after: None,
            processed: 0,
            skipped: 0,
            error: None,
            ..state.clone()
        })
    })
}

/// The stored state, if any.
pub fn state(db: &Database) -> anyhow::Result<Option<Stored>> {
    db.with(read_state)
}
