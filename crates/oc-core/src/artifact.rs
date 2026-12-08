//! Opt-in artifacts (`core/src/artifact.ts`, `experimental.artifacts`, #60351; the `artifact` table and the
//! provider interface of #66209/#66227).
//!
//! An artifact is a set of files published through a provider. Its record lives in the `artifact` table
//! (`session_id` has no foreign key, so deleting the session that published it keeps the artifact), scoped to
//! the project of the location that created it. The last published files of every artifact are also saved as a
//! snapshot under `<data>/artifacts/<id>/`: the built-in `local` provider serves that snapshot from
//! `/api/experimental/artifacts/<id>/view/`, and a read falls back to it when the provider has no live copy.
//! Plugins add providers through `ctx.experimental.artifact.transform` (the sidecar's `artifact` transform
//! domain), which may also replace `local` or pick another default.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::app::App;
use crate::location::Location;

pub mod tools;

/// `Artifact.LocalProviderID`.
pub const LOCAL: &str = "local";
const LOCAL_NAME: &str = "Local";
const LOCAL_PROMPT: &str =
    "Artifacts are served as HTML by this OpenCode server. Only people who can reach this server can open them.";
/// The `manifest` column's default (`20261125002931_artifact-provider`): without an `artifact.json` bundle every
/// file is a public static asset.
const DEFAULT_MANIFEST: &str = r#"{"spa":false,"bindings":[],"crons":[]}"#;
/// `Artifact.Content`: a file inlines only up to this many bytes.
const MAX_INLINE_FILE: usize = 64 * 1024;
/// `Artifact.Content`: files inline only up to this many bytes in all.
const MAX_INLINE_TOTAL: usize = 256 * 1024;

/// The transform domain plugin providers register in.
pub const DOMAIN: &str = "artifact";

/// `/api/experimental/artifacts/<id>/view/`: where the local provider serves an artifact.
pub fn view_url(id: &str) -> String {
    format!("/api/experimental/artifacts/{}/view/", encode_uri_component(id))
}

fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

// ---- errors ---------------------------------------------------------------------------------

/// The service's failures (`Artifact.*Error`, plus `Session.NotFoundError`).
#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    Disabled,
    NotFound(String),
    FileMissing { artifact_id: String, path: String },
    ProviderNotFound(String),
    Invalid { reason: String, field: Option<&'static str> },
    /// A provider failed; `message` is the cause's message when it was an Error with one.
    Provider { provider_id: String, message: Option<String> },
    SessionNotFound(String),
    /// Not a typed failure (a provider that died, the database).
    Defect(String),
}

impl Error {
    pub fn message(&self) -> String {
        match self {
            Error::Disabled => "Artifacts are disabled; set experimental.artifacts in config".into(),
            Error::NotFound(id) => format!("Artifact not found: {id}"),
            Error::FileMissing { path, .. } => format!("Artifact file not found: {path}"),
            Error::ProviderNotFound(id) => format!("Artifact provider not found: {id}"),
            Error::Invalid { reason, .. } => reason.clone(),
            Error::Provider { provider_id, message: Some(m) } => format!("Artifact provider {provider_id} failed: {m}"),
            Error::Provider { provider_id, message: None } => format!("Artifact provider {provider_id} failed"),
            Error::SessionNotFound(id) => format!("Session not found: {id}"),
            Error::Defect(m) => m.clone(),
        }
    }

    fn invalid(reason: impl Into<String>, field: &'static str) -> Self {
        Error::Invalid { reason: reason.into(), field: Some(field) }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl From<anyhow::Error> for Error {
    fn from(e: anyhow::Error) -> Self {
        Error::Defect(format!("{e:#}"))
    }
}

// ---- schema ---------------------------------------------------------------------------------

/// `Artifact.Time`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Time {
    pub created: f64,
    pub updated: f64,
}

/// `Artifact.Visibility`: who can open an artifact — people who reach this server (`local`), the provider's
/// signed-in members (`private`), or anyone (`public`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Visibility {
    #[serde(rename = "local")]
    Local,
    #[serde(rename = "private")]
    Private,
    #[serde(rename = "public")]
    Public,
}

impl Visibility {
    pub fn as_str(&self) -> &'static str {
        match self {
            Visibility::Local => "local",
            Visibility::Private => "private",
            Visibility::Public => "public",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "local" => Some(Visibility::Local),
            "private" => Some(Visibility::Private),
            "public" => Some(Visibility::Public),
            _ => None,
        }
    }
}

impl std::fmt::Display for Visibility {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// `Artifact.Info` (field order as upstream encodes it).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Info {
    pub id: String,
    pub provider: String,
    #[serde(rename = "sessionID", default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub title: String,
    pub entry: String,
    pub url: String,
    /// Unknown for an artifact published before providers declared their audiences.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<Visibility>,
    pub time: Time,
}

/// One `artifact` table row (`core/src/artifact/sql.ts`).
#[derive(Debug, Clone)]
struct Row {
    id: String,
    project_id: String,
    session_id: Option<String>,
    directory: String,
    provider: String,
    title: String,
    entry: String,
    url: String,
    visibility: Option<Visibility>,
    destination: Option<String>,
    manifest: String,
    receipt: Option<String>,
    time_created: i64,
    time_updated: i64,
}

const ROW_COLUMNS: &str =
    "id, project_id, session_id, directory, provider, title, entry, url, visibility, destination, manifest, receipt, time_created, time_updated";

fn read_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    let visibility: Option<String> = row.get("visibility")?;
    Ok(Row {
        id: row.get("id")?,
        project_id: row.get("project_id")?,
        session_id: row.get("session_id")?,
        directory: row.get("directory")?,
        provider: row.get("provider")?,
        title: row.get("title")?,
        entry: row.get("entry")?,
        url: row.get("url")?,
        visibility: visibility.as_deref().and_then(Visibility::parse),
        destination: row.get("destination")?,
        manifest: row.get("manifest")?,
        receipt: row.get("receipt")?,
        time_created: row.get("time_created")?,
        time_updated: row.get("time_updated")?,
    })
}

impl Row {
    fn to_info(&self) -> Info {
        Info {
            id: self.id.clone(),
            provider: self.provider.clone(),
            session_id: self.session_id.clone(),
            title: self.title.clone(),
            entry: self.entry.clone(),
            url: self.url.clone(),
            visibility: self.visibility,
            time: Time { created: self.time_created as f64, updated: self.time_updated as f64 },
        }
    }
}

/// `Artifact.CreateInput`.
#[derive(Debug, Clone, Default)]
pub struct CreateInput {
    pub title: String,
    /// The file map in the order a JS object enumerates it.
    pub files: Vec<(String, String)>,
    pub entry: Option<String>,
    pub provider: Option<String>,
    /// Defaults to the provider's default audience. Updates keep it.
    pub visibility: Option<Visibility>,
    pub session_id: Option<String>,
}

/// `Artifact.UpdateInput`.
#[derive(Debug, Clone, Default)]
pub struct UpdateInput {
    pub title: Option<String>,
    pub files: Vec<(String, String)>,
    pub entry: Option<String>,
    pub session_id: Option<String>,
}

/// A JSON object's entries in the order a JS object enumerates them: integer-like keys first,
/// ascending, then the others in insertion order (a repeated key keeps its first position).
pub fn js_entries<T>(entries: impl IntoIterator<Item = (String, T)>) -> Vec<(String, T)> {
    let mut ordered: indexmap::IndexMap<String, T> = indexmap::IndexMap::new();
    for (key, value) in entries {
        ordered.insert(key, value);
    }
    let index = |k: &str| -> Option<u64> {
        let n: u64 = k.parse().ok()?;
        (n.to_string() == k && n < u32::MAX as u64).then_some(n)
    };
    let mut integers: Vec<(u64, String, T)> = Vec::new();
    let mut others: Vec<(String, T)> = Vec::new();
    for (k, v) in ordered {
        match index(&k) {
            Some(n) => integers.push((n, k, v)),
            None => others.push((k, v)),
        }
    }
    integers.sort_by_key(|(n, _, _)| *n);
    integers.into_iter().map(|(_, k, v)| (k, v)).chain(others).collect()
}

/// A JSON object's string entries (`Schema.Record(String, String)` input).
pub fn string_entries(value: &Value) -> Vec<(String, String)> {
    js_entries(
        value
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string())),
    )
}

// ---- providers ------------------------------------------------------------------------------

/// A registered provider: a native one (no handles: the local provider, or the OpenCode Console plugin's `console`
/// provider) or a plugin's (function handles).
#[derive(Debug, Clone, PartialEq)]
pub struct Provider {
    pub id: String,
    pub name: String,
    pub capabilities: Vec<String>,
    /// The visibilities this provider can publish to (`Artifact.Provider.audiences`).
    pub audiences: Vec<Visibility>,
    /// The visibility a new artifact gets when its create names none.
    pub default_audience: Visibility,
    pub prompt: String,
    handles: Option<Handles>,
}

#[derive(Debug, Clone, PartialEq)]
struct Handles {
    create: String,
    read: String,
    update: String,
    delete: String,
}

impl Provider {
    fn local() -> Self {
        Provider {
            id: LOCAL.into(),
            name: LOCAL_NAME.into(),
            capabilities: vec!["static".into()],
            audiences: vec![Visibility::Local],
            default_audience: Visibility::Local,
            prompt: LOCAL_PROMPT.into(),
            handles: None,
        }
    }

    /// The OpenCode Console plugin's provider (`opencode-artifacts.ts`), offered with `prompt`. Its artifacts are
    /// its members', so its audience is `private` (the migration's backfill for pre-audience rows).
    fn console(prompt: String) -> Self {
        Provider {
            id: crate::console_artifacts::PROVIDER_ID.into(),
            name: crate::console_artifacts::NAME.into(),
            capabilities: vec!["static".into()],
            audiences: vec![Visibility::Private],
            default_audience: Visibility::Private,
            prompt,
            handles: None,
        }
    }

    /// Whether this is the native `console` provider.
    fn is_console(&self) -> bool {
        self.handles.is_none() && self.id == crate::console_artifacts::PROVIDER_ID
    }

    fn native_json(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "capabilities": self.capabilities,
            "audiences": self.audiences.iter().map(|a| a.as_str()).collect::<Vec<_>>(),
            "defaultAudience": self.default_audience.as_str(),
            "prompt": self.prompt,
            "native": true,
        })
    }

    fn from_json(value: &Value) -> Option<Self> {
        let id = value.get("id")?.as_str()?.to_string();
        let name = value.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
        let capabilities = value
            .get("capabilities")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|c| c.as_str().map(String::from)).collect())
            .unwrap_or_default();
        // Providers that predate declared audiences (or an older plugin host that does not pass them through yet)
        // publish to `private` only.
        let mut audiences: Vec<Visibility> = value
            .get("audiences")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|v| v.as_str().and_then(Visibility::parse)).collect())
            .unwrap_or_default();
        let default_audience = value
            .get("defaultAudience")
            .and_then(Value::as_str)
            .and_then(Visibility::parse)
            .unwrap_or_else(|| audiences.first().copied().unwrap_or(Visibility::Private));
        if audiences.is_empty() {
            audiences.push(default_audience);
        }
        let prompt = value.get("prompt").and_then(Value::as_str).unwrap_or_default().to_string();
        let handles = if value.get("native").and_then(Value::as_bool) == Some(true) {
            None
        } else {
            let handle = |k: &str| value.get(k).and_then(oc_plugin::protocol::function_handle).map(str::to_string);
            Some(Handles { create: handle("create")?, read: handle("read")?, update: handle("update")?, delete: handle("delete")? })
        };
        Some(Provider { id, name, capabilities, audiences, default_audience, prompt, handles })
    }
}

/// The provider registry of a location (`State<Data>`): providers in registration order, `local` first.
#[derive(Debug, Clone, PartialEq)]
pub struct Providers {
    pub list: Vec<Provider>,
    pub selection: Option<String>,
}

impl Default for Providers {
    fn default() -> Self {
        Providers { list: vec![Provider::local()], selection: None }
    }
}

impl Providers {
    pub fn get(&self, id: &str) -> Option<&Provider> {
        self.list.iter().find(|p| p.id == id)
    }

    /// `activeDefaultID`: the selection while it names a provider, else `local`.
    pub fn default_id(&self) -> &str {
        match &self.selection {
            Some(s) if self.get(s).is_some() => s,
            _ => LOCAL,
        }
    }

    /// `snapshotProviders`: what `artifact.updated` compares, sorted by id.
    pub fn snapshot(&self) -> Value {
        let mut list: Vec<&Provider> = self.list.iter().collect();
        list.sort_by(|a, b| locale_compare(&a.id, &b.id));
        Value::Array(
            list.into_iter()
                .map(|p| {
                    let mut m = Map::new();
                    m.insert("id".into(), json!(p.id));
                    m.insert("name".into(), json!(p.name));
                    m.insert("capabilities".into(), json!(p.capabilities));
                    m.insert("audiences".into(), json!(p.audiences.iter().map(|a| a.as_str()).collect::<Vec<_>>()));
                    if let Some(s) = &self.selection {
                        m.insert("selection".into(), json!(s));
                    }
                    Value::Object(m)
                })
                .collect(),
        )
    }

    /// `prompts()`: the default provider and the others sorted by name.
    pub fn prompts(&self) -> (Provider, Vec<Provider>) {
        let default = self.get(self.default_id()).cloned().unwrap_or_else(Provider::local);
        let mut others: Vec<Provider> = self.list.iter().filter(|p| p.id != default.id).cloned().collect();
        others.sort_by(|a, b| locale_compare(&a.name, &b.name));
        (default, others)
    }
}

fn locale_compare(a: &str, b: &str) -> Ordering {
    oc_schema::collate::locale_compare(a, b)
}

/// The providers of location `key`: the local one, the OpenCode Console plugin's `console` provider (the default)
/// while the Console offers it, then what plugin `artifact` transforms make of them.
pub async fn providers(plugins: &crate::plugins::Plugins, key: &str) -> Providers {
    let mut native = Providers::default();
    if plugins.builtin_enabled(key, crate::console_config::PLUGIN_ID)
        && let Some(prompt) = crate::console_artifacts::offered(key)
    {
        native.list.push(Provider::console(prompt));
        native.selection = Some(crate::console_artifacts::PROVIDER_ID.into());
    }
    if !plugins.transforms(key, DOMAIN) {
        return native;
    }
    let mut input = json!({ "providers": native.list.iter().map(Provider::native_json).collect::<Vec<_>>() });
    if let Some(selection) = &native.selection {
        input["selection"] = json!(selection);
    }
    let out = plugins.transform(key, DOMAIN, input).await;
    let list: Vec<Provider> =
        out.get("providers").and_then(Value::as_array).into_iter().flatten().filter_map(Provider::from_json).collect();
    let selection = out.get("selection").and_then(Value::as_str).map(str::to_string);
    if list.is_empty() {
        return Providers { selection, ..Providers::default() };
    }
    Providers { list, selection }
}

/// The `create_description` of `artifact_create` (`renderCreateDescription`).
pub fn create_description(providers: &Providers) -> String {
    let (default, others) = providers.prompts();
    let mut lines = vec![
        "Publish a new artifact to the default artifact provider or a named override.".to_string(),
        format!("Default provider ({} [{}]): {}", default.id, default.capabilities.join(", "), default.prompt),
    ];
    if !others.is_empty() {
        let list: Vec<String> = others.iter().map(|p| format!("{} [{}]", p.id, p.capabilities.join(", "))).collect();
        lines.push(format!("Other active providers (pass provider to override): {}.", list.join(", ")));
    }
    lines.join("\n")
}

// ---- service --------------------------------------------------------------------------------

/// A local file the view route serves.
#[derive(Debug, Clone)]
pub struct LocalFile {
    pub bytes: Vec<u8>,
    pub mime: String,
}

/// The artifact service of one location (`Artifact.Service` in its `Location` layer).
pub struct Service<'a> {
    pub app: &'a App,
    pub location: &'a Location,
}

/// `<data>/artifacts`.
pub fn root(app: &App) -> PathBuf {
    app.global.data.join("artifacts")
}

/// `Flag.enabled("artifacts")` for the location's config (2.2.7 flag registry).
pub fn enabled(location: &Location) -> bool {
    oc_config::flag::enabled(&location.entries, "artifacts")
}

/// `Artifact.locate`: the directory an artifact was created in, for routes without an explicit location.
pub fn locate(db: &oc_storage::Database, id: &str) -> Option<String> {
    use rusqlite::OptionalExtension as _;
    db.with(|c| c.query_row("SELECT directory FROM artifact WHERE id = ?1", [id], |r| r.get::<_, String>(0)).optional())
        .ok()
        .flatten()
}

impl<'a> Service<'a> {
    pub fn new(app: &'a App, location: &'a Location) -> Self {
        Service { app, location }
    }

    fn key(&self) -> &str {
        &self.location.key
    }

    fn project_id(&self) -> &str {
        &self.location.project.id
    }

    fn item_dir(&self, id: &str) -> PathBuf {
        root(self.app).join(id)
    }

    pub fn enabled(&self) -> bool {
        enabled(self.location)
    }

    fn require_enabled(&self) -> Result<(), Error> {
        if self.enabled() { Ok(()) } else { Err(Error::Disabled) }
    }

    pub async fn registry(&self) -> Providers {
        providers(&self.app.plugins, self.key()).await
    }

    fn check_session(&self, session_id: Option<&str>) -> Result<(), Error> {
        let Some(id) = session_id else { return Ok(()) };
        match self.app.db.session_get(id)? {
            Some(_) => Ok(()),
            None => Err(Error::SessionNotFound(id.to_string())),
        }
    }

    /// `providers()`: `[{id, name, capabilities, audiences, defaultAudience, default}]`, the default first, then
    /// by name.
    pub async fn providers(&self) -> Result<Vec<Value>, Error> {
        self.require_enabled()?;
        let registry = self.registry().await;
        let default = registry.default_id().to_string();
        let mut list: Vec<(bool, &Provider)> = registry.list.iter().map(|p| (p.id == default, p)).collect();
        list.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| locale_compare(&a.1.name, &b.1.name)));
        Ok(list
            .into_iter()
            .map(|(d, p)| {
                json!({
                    "id": p.id,
                    "name": p.name,
                    "capabilities": p.capabilities,
                    "audiences": p.audiences.iter().map(|a| a.as_str()).collect::<Vec<_>>(),
                    "defaultAudience": p.default_audience.as_str(),
                    "default": d,
                })
            })
            .collect())
    }

    /// `list({sessionID?, provider?})`: newest update first.
    pub fn list(&self, session_id: Option<&str>, provider: Option<&str>) -> Result<Vec<Info>, Error> {
        self.require_enabled()?;
        self.check_session(session_id)?;
        let mut sql = format!("SELECT {ROW_COLUMNS} FROM artifact WHERE project_id = ?1");
        if session_id.is_some() {
            sql.push_str(" AND session_id = ?2");
        }
        if provider.is_some() {
            sql.push_str(if session_id.is_some() { " AND provider = ?3" } else { " AND provider = ?2" });
        }
        sql.push_str(" ORDER BY time_updated DESC, id DESC");
        let project_id = self.project_id().to_string();
        let session_id = session_id.map(str::to_string);
        let provider = provider.map(str::to_string);
        let rows: Vec<Row> = self.app.db.with(|c| {
            let mut stmt = c.prepare(&sql)?;
            let params: Vec<&dyn rusqlite::ToSql> = match (&session_id, &provider) {
                (Some(s), Some(p)) => vec![&project_id, s, p],
                (Some(s), None) => vec![&project_id, s],
                (None, Some(p)) => vec![&project_id, p],
                (None, None) => vec![&project_id],
            };
            let mut rows = stmt.query(rusqlite::params_from_iter(params))?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                out.push(read_row(row)?);
            }
            Ok(out)
        })?;
        Ok(rows.iter().map(Row::to_info).collect())
    }

    /// `requireRecord`: this project's row for `id`, if any.
    fn load(&self, id: &str) -> Result<Option<Row>, Error> {
        use rusqlite::OptionalExtension as _;
        let project_id = self.project_id();
        Ok(self
            .app
            .db
            .with(|c| {
                c.query_row(
                    &format!("SELECT {ROW_COLUMNS} FROM artifact WHERE id = ?1 AND project_id = ?2"),
                    rusqlite::params![id, project_id],
                    read_row,
                )
                .optional()
            })?)
    }

    fn insert(&self, row: &Row) -> Result<(), Error> {
        self.app.db.with(|c| {
            c.execute(
                &format!("INSERT INTO artifact ({ROW_COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)"),
                rusqlite::params![
                    &row.id,
                    &row.project_id,
                    &row.session_id,
                    &row.directory,
                    &row.provider,
                    &row.title,
                    &row.entry,
                    &row.url,
                    row.visibility.map(|v| v.as_str()),
                    &row.destination,
                    &row.manifest,
                    &row.receipt,
                    &row.time_created,
                    &row.time_updated,
                ],
            )?;
            Ok(())
        })?;
        Ok(())
    }

    fn update_row(&self, row: &Row) -> Result<(), Error> {
        self.app.db.with(|c| {
            c.execute(
                "UPDATE artifact SET session_id = ?1, title = ?2, entry = ?3, url = ?4, visibility = ?5, destination = ?6, manifest = ?7, receipt = ?8, time_updated = ?9 WHERE id = ?10",
                rusqlite::params![
                    &row.session_id,
                    &row.title,
                    &row.entry,
                    &row.url,
                    row.visibility.map(|v| v.as_str()),
                    &row.destination,
                    &row.manifest,
                    &row.receipt,
                    &row.time_updated,
                    &row.id,
                ],
            )?;
            Ok(())
        })?;
        Ok(())
    }

    fn delete_row(&self, id: &str) -> Result<(), Error> {
        self.app.db.with(|c| c.execute("DELETE FROM artifact WHERE id = ?1", [id]))?;
        Ok(())
    }

    /// `saveSnapshot`: the last published files, whatever the provider. The local provider serves this snapshot,
    /// so publishing locally has nothing more to do.
    fn save_snapshot(&self, id: &str, files: &[(String, Vec<u8>)]) -> Result<(), Error> {
        let lock = write_lock(id);
        let _held = lock.lock();
        replace_directory_files(&self.item_dir(id), files).map_err(|e| Error::Defect(e.to_string()))
    }

    fn snapshot_exists(&self, id: &str) -> bool {
        std::fs::metadata(self.item_dir(id)).is_ok()
    }

    fn resolve_provider(&self, registry: &Providers, requested: Option<&str>) -> Result<Provider, Error> {
        let target = requested.unwrap_or(registry.default_id());
        registry.get(target).cloned().ok_or_else(|| Error::ProviderNotFound(target.to_string()))
    }

    pub async fn create(&self, input: CreateInput) -> Result<Info, Error> {
        self.require_enabled()?;
        self.check_session(input.session_id.as_deref())?;
        let title = js_trim(&input.title).to_string();
        if title.is_empty() {
            return Err(Error::invalid("Artifact title must not be empty", "title"));
        }
        let files = normalize_files(input.files)?;
        let entry = resolve_entry(&files, input.entry.as_deref())?;
        let registry = self.registry().await;
        let provider = self.resolve_provider(&registry, input.provider.as_deref())?;
        let visibility = input.visibility.unwrap_or(provider.default_audience);
        require_support(&registry, &provider, visibility, input.visibility)?;
        let id = oc_schema::id::ascending("art");
        let now = oc_schema::id::now_ms() as i64;
        let url = self
            .provider_write(&provider, &id, &title, &entry, &files, input.session_id.as_deref(), visibility, true)
            .await?;
        self.save_snapshot(&id, &files)?;
        let row = Row {
            id: id.clone(),
            project_id: self.project_id().to_string(),
            session_id: input.session_id.clone(),
            directory: self.key().to_string(),
            provider: provider.id.clone(),
            title,
            entry,
            url: url.unwrap_or_else(|| view_url(&id)),
            visibility: Some(visibility),
            // The local server's own destination is pinned `local` (the migration's backfill); other providers
            // are not pinned here (external providers are deferred, C6).
            destination: (provider.id == LOCAL).then(|| LOCAL.to_string()),
            manifest: DEFAULT_MANIFEST.to_string(),
            receipt: None,
            time_created: now,
            time_updated: now,
        };
        let info = row.to_info();
        self.insert(&row)?;
        Ok(info)
    }

    pub fn info(&self, id: &str) -> Result<Info, Error> {
        self.require_enabled()?;
        match self.load(id)? {
            Some(row) => Ok(row.to_info()),
            None => Err(Error::NotFound(id.to_string())),
        }
    }

    /// `get(id)`: metadata and file contents (`Artifact.Content`). A provider with a live read (Console, a
    /// plugin) serves its live files and the snapshot follows them; anyone else serves the snapshot — including
    /// a provider that is no longer registered, while its snapshot lasts. With neither, the provider is reported
    /// not found (an artifact migrated from KV has no snapshot unless its provider was local).
    pub async fn get(&self, id: &str) -> Result<Value, Error> {
        self.require_enabled()?;
        let existing = self.load(id)?.ok_or_else(|| Error::NotFound(id.to_string()))?;
        let registry = self.registry().await;
        let provider = registry.get(&existing.provider).cloned();
        let live = match &provider {
            Some(p) if p.is_console() => Some(
                crate::console_artifacts::read(&self.app.db, self.key(), id)
                    .await
                    .map_err(|m| provider_error(p, m))?,
            ),
            Some(p) => match &p.handles {
                Some(h) => {
                    let out = self.call(p, &h.read, vec![json!(id)]).await?;
                    Some(js_entries(out.as_object().into_iter().flatten().map(|(k, v)| {
                        let bytes = v.as_str().and_then(|s| STANDARD.decode(s).ok()).unwrap_or_default();
                        (k.clone(), bytes)
                    })))
                }
                None => None,
            },
            None => None,
        };
        let (files, source) = match live {
            Some(live) => {
                self.save_snapshot(id, &live)?;
                (live, "live")
            }
            None if self.snapshot_exists(id) => {
                let lock = write_lock(id);
                let _held = lock.lock();
                (read_directory_files(&self.item_dir(id)), "snapshot")
            }
            None => return Err(Error::ProviderNotFound(existing.provider.clone())),
        };
        let (files, omitted) = inline_files(&files, &existing.entry);
        let files: Map<String, Value> = files.into_iter().map(|(k, v)| (k, Value::String(v))).collect();
        let omitted: Map<String, Value> = omitted.into_iter().map(|(k, v)| (k, json!(v))).collect();
        Ok(json!({ "info": existing.to_info(), "files": files, "omitted": omitted, "source": source }))
    }

    pub async fn update(&self, id: &str, input: UpdateInput) -> Result<Info, Error> {
        self.require_enabled()?;
        self.check_session(input.session_id.as_deref())?;
        let existing = self.load(id)?.ok_or_else(|| Error::NotFound(id.to_string()))?;
        let title = match &input.title {
            None => existing.title.clone(),
            Some(t) => js_trim(t).to_string(),
        };
        if title.is_empty() {
            return Err(Error::invalid("Artifact title must not be empty", "title"));
        }
        let supplied = normalize_files(input.files)?;
        // Files a read leaves out (binary, or past its limits) can't be sent back, so they stay unless replaced.
        let previous = {
            let lock = write_lock(id);
            let _held = lock.lock();
            read_directory_files(&self.item_dir(id))
        };
        let omitted_files = inline_files(&previous, &existing.entry).1;
        let omitted: std::collections::HashSet<&str> = omitted_files.iter().map(|(k, _)| k.as_str()).collect();
        let kept: Vec<(String, Vec<u8>)> = previous.into_iter().filter(|(k, _)| omitted.contains(k.as_str())).collect();
        let files = js_entries(kept.into_iter().chain(supplied));
        let keep = files.iter().any(|(k, _)| *k == existing.entry).then(|| existing.entry.clone());
        let entry = resolve_entry(&files, input.entry.as_deref().or(keep.as_deref()))?;
        let registry = self.registry().await;
        let provider = self.resolve_provider(&registry, Some(&existing.provider))?;
        // Only a create picks the audience, so an update never publishes wider than the artifact was.
        let visibility = existing.visibility.unwrap_or(provider.default_audience);
        require_support(&registry, &provider, visibility, Some(visibility))?;
        let now = oc_schema::id::now_ms() as i64;
        let session_id = input.session_id.clone().or(existing.session_id.clone());
        let url = self.provider_write(&provider, id, &title, &entry, &files, session_id.as_deref(), visibility, false).await?;
        self.save_snapshot(id, &files)?;
        let row = Row {
            session_id,
            title,
            entry,
            url: url.unwrap_or(existing.url.clone()),
            visibility: Some(visibility),
            time_updated: now,
            ..existing
        };
        let info = row.to_info();
        self.update_row(&row)?;
        Ok(info)
    }

    /// Keeps the record unless its host deleted the artifact, so it is never lost while the host still serves it:
    /// an unknown provider (or a failing delete) leaves the row and the snapshot in place.
    pub async fn remove(&self, id: &str) -> Result<(), Error> {
        self.require_enabled()?;
        let existing = self.load(id)?.ok_or_else(|| Error::NotFound(id.to_string()))?;
        let registry = self.registry().await;
        let provider = self.resolve_provider(&registry, Some(&existing.provider))?;
        match &provider.handles {
            None if provider.is_console() => {
                crate::console_artifacts::delete(&self.app.db, self.key(), id).await.map_err(|m| provider_error(&provider, m))?;
            }
            None => {}
            Some(h) => {
                self.call(&provider, &h.delete, vec![json!(id)]).await?;
            }
        }
        {
            let lock = write_lock(id);
            let _held = lock.lock();
            let _ = std::fs::remove_dir_all(self.item_dir(id));
        }
        self.delete_row(id)
    }

    /// `readLocalFile(id, subpath?)`: a file of a local artifact (its entry without a subpath).
    pub fn read_local_file(&self, id: &str, subpath: Option<&str>) -> Result<LocalFile, Error> {
        self.require_enabled()?;
        let existing = self.load(id)?.ok_or_else(|| Error::NotFound(id.to_string()))?;
        if existing.provider != LOCAL {
            return Err(Error::invalid(
                format!("Artifact {id} is hosted by provider \"{}\", not the local server", existing.provider),
                "artifactID",
            ));
        }
        let requested = match subpath {
            Some(s) if !js_trim(s).is_empty() => normalize_path(s)?,
            _ => existing.entry.clone(),
        };
        let mut target = self.item_dir(id);
        for part in requested.split('/') {
            target.push(part);
        }
        if !std::fs::metadata(&target).is_ok_and(|m| m.is_file()) {
            return Err(Error::FileMissing { artifact_id: id.to_string(), path: requested });
        }
        let bytes = std::fs::read(&target).map_err(|e| Error::Defect(e.to_string()))?;
        let mime = detect_file_mime(&requested, &bytes);
        Ok(LocalFile { bytes, mime })
    }

    /// The provider's `create` (or `update`): the URL it reports, if any. The caller saves the snapshot next;
    /// for the local provider that snapshot is the whole publish.
    #[allow(clippy::too_many_arguments)]
    async fn provider_write(
        &self,
        provider: &Provider,
        id: &str,
        title: &str,
        entry: &str,
        files: &[(String, Vec<u8>)],
        session_id: Option<&str>,
        visibility: Visibility,
        create: bool,
    ) -> Result<Option<String>, Error> {
        match &provider.handles {
            None if provider.is_console() => {
                let url = if create {
                    crate::console_artifacts::create(&self.app.db, self.key(), id, title, files, session_id).await
                } else {
                    crate::console_artifacts::update(&self.app.db, self.key(), id, title, files, session_id).await
                };
                url.map(Some).map_err(|m| provider_error(provider, m))
            }
            None => Ok(Some(view_url(id))),
            Some(h) => {
                let mut input = Map::new();
                if create {
                    input.insert("id".into(), json!(id));
                }
                input.insert("title".into(), json!(title));
                input.insert("entry".into(), json!(entry));
                input.insert("visibility".into(), json!(visibility.as_str()));
                let encoded: Map<String, Value> = files.iter().map(|(k, v)| (k.clone(), Value::String(STANDARD.encode(v)))).collect();
                input.insert("files".into(), Value::Object(encoded));
                if let Some(s) = session_id {
                    input.insert("sessionID".into(), json!(s));
                }
                let out = if create {
                    self.call(provider, &h.create, vec![Value::Object(input)]).await?
                } else {
                    self.call(provider, &h.update, vec![json!(id), Value::Object(input)]).await?
                };
                Ok(out.get("url").and_then(Value::as_str).map(str::to_string))
            }
        }
    }

    /// Calls a plugin provider's wrapped function: `{ok}` or `{error}` (a typed failure).
    async fn call(&self, provider: &Provider, handle: &str, args: Vec<Value>) -> Result<Value, Error> {
        let out = self.app.plugins.call_handle(self.key(), handle, args).await.map_err(|e| Error::Defect(e.message))?;
        if let Some(ok) = out.get("ok") {
            return Ok(ok.clone());
        }
        if out.get("error").is_some() {
            let message = out.get("error").and_then(Value::as_str).map(str::to_string);
            return Err(Error::Provider { provider_id: provider.id.clone(), message });
        }
        Err(Error::Defect("artifact provider returned no result".into()))
    }
}

// ---- helpers --------------------------------------------------------------------------------

/// `ProviderError` of a native provider's failure (an Error with this message).
fn provider_error(provider: &Provider, message: String) -> Error {
    Error::Provider { provider_id: provider.id.clone(), message: (!message.is_empty()).then_some(message) }
}

fn js_trim(s: &str) -> &str {
    oc_tools::util::js::trim(s)
}

/// `normalizePath`: forward slashes, no leading `./` or `/`, no empty, `.` or `..` segment.
pub fn normalize_path(raw: &str) -> Result<String, Error> {
    let replaced = raw.replace('\\', "/");
    let mut rest = replaced.as_str();
    while let Some(r) = rest.strip_prefix("./") {
        rest = r;
    }
    let trimmed = rest.trim_start_matches('/');
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(Error::invalid(format!("Invalid artifact file path: {}", oc_tools::util::js::quote(raw)), "files"));
    }
    let segments: Vec<&str> = trimmed.split('/').collect();
    if segments.iter().any(|s| s.is_empty() || *s == "." || *s == "..") {
        return Err(Error::invalid(format!("Artifact file path must stay relative: {}", oc_tools::util::js::quote(raw)), "files"));
    }
    Ok(segments.join("/"))
}

/// `normalizeFiles(encodeStringFiles(files))`.
fn normalize_files(files: Vec<(String, String)>) -> Result<Vec<(String, Vec<u8>)>, Error> {
    if files.is_empty() {
        return Err(Error::invalid("Artifact must include at least one file", "files"));
    }
    let mut out: Vec<(String, Vec<u8>)> = Vec::with_capacity(files.len());
    for (raw, content) in files {
        let clean = normalize_path(&raw)?;
        out.push((clean, content.into_bytes()));
    }
    Ok(js_entries(out))
}

/// `resolveEntry`: the requested entry when it is one of the files, else `index.html`, `index.md`
/// or the only file.
fn resolve_entry(files: &[(String, Vec<u8>)], requested: Option<&str>) -> Result<String, Error> {
    let has = |k: &str| files.iter().any(|(f, _)| f == k);
    if let Some(requested) = requested {
        let clean = normalize_path(requested)?;
        if has(&clean) {
            return Ok(clean);
        }
        return Err(Error::invalid(format!("Entry file not found in files: {clean}"), "entry"));
    }
    if has("index.html") {
        return Ok("index.html".into());
    }
    if has("index.md") {
        return Ok("index.md".into());
    }
    if files.len() == 1 {
        return Ok(files[0].0.clone());
    }
    Err(Error::invalid("Include \"index.html\" or \"index.md\", or specify \"entry\" when publishing multiple files", "entry"))
}

/// `TextDecoder().decode`: lossy UTF-8 without a leading BOM.
fn decode_text(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    String::from_utf8_lossy(bytes).into_owned()
}

/// `inlineFiles`: UTF-8 text up to 64 KiB a file and 256 KiB in all, entry first, and the byte size of the rest
/// (binary, or past those limits) as `omitted`.
fn inline_files(files: &[(String, Vec<u8>)], entry: &str) -> (Vec<(String, String)>, Vec<(String, usize)>) {
    let mut ordered: Vec<&(String, Vec<u8>)> = files.iter().collect();
    ordered.sort_by(|a, b| (b.0 == entry).cmp(&(a.0 == entry)).then_with(|| locale_compare(&a.0, &b.0)));
    let mut inline = Vec::new();
    let mut omitted = Vec::new();
    let mut total = 0usize;
    for (path, bytes) in ordered {
        if bytes.len() > MAX_INLINE_FILE || total + bytes.len() > MAX_INLINE_TOTAL || std::str::from_utf8(bytes).is_err() {
            omitted.push((path.clone(), bytes.len()));
            continue;
        }
        inline.push((path.clone(), decode_text(bytes)));
        total += bytes.len();
    }
    (inline, omitted)
}

/// `requireSupport`: checked before any prompt or upload, so a provider never publishes what it can't serve to
/// whom it can't. The publishing here is static files only; the providers it suggests need the same audience
/// only when one was chosen (`chosen`).
fn require_support(registry: &Providers, provider: &Provider, visibility: Visibility, chosen: Option<Visibility>) -> Result<(), Error> {
    let fits = |item: &Provider, audience: Option<Visibility>| {
        audience.is_none_or(|a| item.audiences.contains(&a)) && item.capabilities.iter().any(|c| c == "static")
    };
    if fits(provider, Some(visibility)) {
        return Ok(());
    }
    let mut lacks: Vec<String> = Vec::new();
    if !provider.capabilities.iter().any(|c| c == "static") {
        lacks.push("static".into());
    }
    if !provider.audiences.contains(&visibility) {
        lacks.push(format!("{visibility} artifacts"));
    }
    let capable: Vec<&str> = registry.list.iter().filter(|item| fits(item, chosen)).map(|item| item.id.as_str()).collect();
    let remedy = if capable.is_empty() {
        "No active provider can.".to_string()
    } else {
        format!("Active providers that can: {}.", capable.join(", "))
    };
    Err(Error::invalid(
        format!("Provider {} can't publish this artifact: it doesn't support {}. {}", provider.id, lacks.join(", "), remedy),
        "provider",
    ))
}

/// `detectFileMime`: the extension's type (text, JavaScript and JSON with `; charset=utf-8`), else
/// the sniffed one.
fn detect_file_mime(path: &str, bytes: &[u8]) -> String {
    match oc_tools::mime::lookup_str(path) {
        Some(mime) if mime.starts_with("text/") || mime == "application/javascript" || mime == "application/json" => {
            format!("{mime}; charset=utf-8")
        }
        Some(mime) => mime.to_string(),
        None => oc_tools::mime::detect(bytes).to_string(),
    }
}

/// The service is location-scoped while artifact directories are global, so one lock per artifact is shared by every
/// location in this process (`lockFor`). It serializes directory swaps so two writes cannot move the same directory out
/// from under each other; the local provider's work under it is synchronous.
fn write_lock(id: &str) -> std::sync::Arc<parking_lot::Mutex<()>> {
    static LOCKS: std::sync::LazyLock<parking_lot::Mutex<std::collections::HashMap<String, std::sync::Arc<parking_lot::Mutex<()>>>>> =
        std::sync::LazyLock::new(Default::default);
    LOCKS.lock().entry(id.to_string()).or_default().clone()
}

/// `replaceDirectoryFiles`: writes the files into a staging directory, then swaps it in for `base`.
fn replace_directory_files(base: &Path, files: &[(String, Vec<u8>)]) -> std::io::Result<()> {
    let parent = base.parent().unwrap_or(base);
    std::fs::create_dir_all(parent)?;
    let nonce = uuid::Uuid::new_v4();
    let name = base.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let staging = parent.join(format!("{name}.staging-{nonce}"));
    let backup = parent.join(format!("{name}.backup-{nonce}"));
    let result = (|| {
        std::fs::create_dir_all(&staging)?;
        for (rel, bytes) in files {
            let mut dest = staging.clone();
            for part in rel.split('/') {
                dest.push(part);
            }
            if let Some(dir) = dest.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&dest, bytes)?;
        }
        let existed = std::fs::symlink_metadata(base).is_ok();
        if existed {
            std::fs::rename(base, &backup)?;
        }
        if let Err(e) = std::fs::rename(&staging, base) {
            if existed {
                let _ = std::fs::rename(&backup, base);
            }
            return Err(e);
        }
        if existed {
            let _ = std::fs::remove_dir_all(&backup);
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    result
}

/// `readDirectoryFiles`: every file under `base` keyed by its relative path. Upstream reads them
/// concurrently, so a directory's files arrive before its subdirectories' (breadth first, each
/// directory in the order the file system lists it). A missing directory has none.
fn read_directory_files(base: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut level: Vec<(PathBuf, String)> = vec![(base.to_path_buf(), String::new())];
    while !level.is_empty() {
        let mut next = Vec::new();
        for (dir, prefix) in level {
            let Ok(entries) = std::fs::read_dir(&dir) else { continue };
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let rel = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
                let Ok(kind) = entry.file_type() else { continue };
                if kind.is_dir() {
                    next.push((entry.path(), rel));
                } else if kind.is_file()
                    && let Ok(bytes) = std::fs::read(entry.path())
                {
                    out.push((rel, bytes));
                }
            }
        }
        level = next;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_paths_like_upstream() {
        assert_eq!(normalize_path("./a/b.html").unwrap(), "a/b.html");
        assert_eq!(normalize_path("/x\\y.js").unwrap(), "x/y.js");
        assert_eq!(normalize_path("././/a").unwrap(), "a");
        assert_eq!(
            normalize_path("a/../b").unwrap_err().message(),
            "Artifact file path must stay relative: \"a/../b\""
        );
        assert_eq!(normalize_path("").unwrap_err().message(), "Invalid artifact file path: \"\"");
        assert_eq!(normalize_path("a//b").unwrap_err().message(), "Artifact file path must stay relative: \"a//b\"");
    }

    #[test]
    fn resolves_entries() {
        let files = |names: &[&str]| names.iter().map(|n| (n.to_string(), vec![])).collect::<Vec<_>>();
        assert_eq!(resolve_entry(&files(&["a.css", "index.html"]), None).unwrap(), "index.html");
        assert_eq!(resolve_entry(&files(&["index.md", "x"]), None).unwrap(), "index.md");
        assert_eq!(resolve_entry(&files(&["only.txt"]), None).unwrap(), "only.txt");
        assert_eq!(
            resolve_entry(&files(&["a", "b"]), None).unwrap_err().message(),
            "Include \"index.html\" or \"index.md\", or specify \"entry\" when publishing multiple files"
        );
        assert_eq!(
            resolve_entry(&files(&["a"]), Some("./b")).unwrap_err().message(),
            "Entry file not found in files: b"
        );
    }

    #[test]
    fn orders_keys_like_js_objects() {
        let entries = js_entries(vec![("b".to_string(), 1), ("2".to_string(), 2), ("a".to_string(), 3), ("1".to_string(), 4), ("b".to_string(), 5)]);
        let keys: Vec<&str> = entries.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["1", "2", "b", "a"]);
        assert_eq!(entries[2].1, 5);
    }

    #[test]
    fn describes_create_with_other_providers() {
        let mut providers = Providers::default();
        providers.list.push(Provider {
            id: "pages".into(),
            name: "Pages".into(),
            capabilities: vec!["static".into(), "server-code".into()],
            audiences: vec![Visibility::Public],
            default_audience: Visibility::Public,
            prompt: "Pages prompt.".into(),
            handles: None,
        });
        assert_eq!(
            create_description(&providers),
            "Publish a new artifact to the default artifact provider or a named override.\nDefault provider (local [static]): Artifacts are served as HTML by this OpenCode server. Only people who can reach this server can open them.\nOther active providers (pass provider to override): pages [static, server-code]."
        );
        providers.selection = Some("pages".into());
        assert!(create_description(&providers).contains("Default provider (pages [static, server-code]): Pages prompt."));
        assert!(create_description(&providers).ends_with("Other active providers (pass provider to override): local [static]."));
    }

    #[test]
    fn inlines_files_up_to_the_caps_and_lists_the_rest() {
        // `core/test/artifact.test.ts`: 64 KiB a file and 256 KiB in all, entry first.
        let file = |name: &str, bytes: Vec<u8>| (name.to_string(), bytes);
        let files = vec![
            file("d.txt", vec![b'd'; 64 * 1024]),
            file("big.txt", vec![b'x'; 65 * 1024]),
            file("index.html", b"<h1>hi</h1>".to_vec()),
            file("b.txt", vec![b'b'; 64 * 1024]),
            file("a.txt", vec![b'a'; 64 * 1024]),
            file("c.txt", vec![b'c'; 64 * 1024]),
            file("logo.png", vec![0x89, 0x50, 0x4e, 0x47]),
        ];
        let (inline, omitted) = inline_files(&files, "index.html");
        assert_eq!(inline.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(), ["index.html", "a.txt", "b.txt", "c.txt"]);
        assert_eq!(omitted, [("big.txt".to_string(), 65 * 1024), ("d.txt".to_string(), 64 * 1024), ("logo.png".to_string(), 4)]);
    }

    #[test]
    fn refuses_an_audience_the_provider_cannot_serve() {
        let mut registry = Providers::default();
        registry.list.push(Provider {
            id: "cloud".into(),
            name: "Cloud".into(),
            capabilities: vec!["static".into()],
            audiences: vec![Visibility::Public, Visibility::Private],
            default_audience: Visibility::Public,
            prompt: "Cloud prompt.".into(),
            handles: None,
        });
        let local = registry.get(LOCAL).unwrap().clone();
        assert!(require_support(&registry, &local, Visibility::Local, Some(Visibility::Local)).is_ok());
        // A chosen public audience on the local provider names who can publish it instead.
        let error = require_support(&registry, &local, Visibility::Public, Some(Visibility::Public)).unwrap_err();
        assert_eq!(
            error.message(),
            "Provider local can't publish this artifact: it doesn't support public artifacts. Active providers that can: cloud."
        );
        assert_eq!(error, Error::Invalid { reason: error.message(), field: Some("provider") });
        // Without a chosen audience every fitting provider is suggested, local included.
        let error = require_support(&registry, &registry.get("cloud").unwrap().clone(), Visibility::Local, None).unwrap_err();
        assert_eq!(
            error.message(),
            "Provider cloud can't publish this artifact: it doesn't support local artifacts. Active providers that can: local, cloud."
        );
    }

    #[test]
    fn visibility_round_trips_by_its_wire_names() {
        for (visibility, name) in [(Visibility::Local, "local"), (Visibility::Private, "private"), (Visibility::Public, "public")] {
            assert_eq!(serde_json::to_value(visibility).unwrap(), json!(name));
            assert_eq!(Visibility::parse(name), Some(visibility));
        }
        assert_eq!(Visibility::parse("everyone"), None);
    }

    #[test]
    fn mime_of_local_files() {
        assert_eq!(detect_file_mime("index.html", b"<p>"), "text/html; charset=utf-8");
        assert_eq!(detect_file_mime("app.js", b""), "text/javascript; charset=utf-8");
        assert_eq!(detect_file_mime("data.json", b"{}"), "application/json; charset=utf-8");
        assert_eq!(detect_file_mime("a.png", b""), "image/png");
        assert_eq!(detect_file_mime("noext", b"hello"), "text/plain");
    }
}
