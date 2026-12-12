//! Write-only environment secrets (`core/src/env-secret.ts`, `env-secret/redact.ts`,
//! `env-secret/instructions.ts` and `tool/plugin/env-secret.ts`, 2.5.1 #68325): secrets a user stores
//! once and the server injects into shell commands while scrubbing them from tool output. Values never
//! leave through [`Summary`]s or the `env_secret.updated` event; only [`EnvSecretService::resolve`]
//! (shell injection) and [`Redactor`]s built from it see them inside the process.
//!
//! The service is gated by the opt-in-only `env_secrets` flag at its call sites (the API handlers, the
//! shell injection and the `request_secret` tool registration); the store itself always works.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use base64::Engine;
use indexmap::IndexMap;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use oc_schema::Metadata;
use oc_storage::Database;
use oc_storage::env_secret::{EnvSecretRow, scope_key as storage_scope_key};
use oc_tools::tool::{DefinitionContext, Tool, ToolContext, ToolDefinition, ToolError, ToolOptions, ToolResult};

use crate::bus::Bus;
use crate::form::Forms;
use crate::instructions::EnvSecretEntry;

/// `EnvSecret.Scope` (`schema/src/env-secret.ts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    Global,
    Project,
}

impl Scope {
    pub fn as_str(&self) -> &'static str {
        match self {
            Scope::Global => "global",
            Scope::Project => "project",
        }
    }

    pub fn parse(value: &str) -> Option<Scope> {
        match value {
            "global" => Some(Scope::Global),
            "project" => Some(Scope::Project),
            _ => None,
        }
    }
}

impl std::fmt::Display for Scope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

fn scope_of(stored: &str) -> Scope {
    if stored == "global" { Scope::Global } else { Scope::Project }
}

/// `EnvSecret.Summary`: write-only metadata. Never carries the value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    pub id: String,
    pub name: String,
    pub scope: Scope,
    #[serde(rename = "projectID", default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(rename = "timeCreated")]
    pub time_created: i64,
    #[serde(rename = "timeUpdated")]
    pub time_updated: i64,
}

impl Summary {
    fn from_row(row: &EnvSecretRow) -> Summary {
        Summary {
            id: row.id.clone(),
            name: row.name.clone(),
            scope: scope_of(&row.scope),
            project_id: row.project_id.clone(),
            time_created: row.time_created,
            time_updated: row.time_updated,
        }
    }
}

/// `EnvSecret.SetInput`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetInput {
    pub name: String,
    pub value: String,
    pub scope: Scope,
    #[serde(rename = "projectID", default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
}

/// `EnvSecret.RemoveInput`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoveInput {
    pub name: String,
    pub scope: Scope,
    #[serde(rename = "projectID", default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
}

/// `EnvSecret.ListInput`: an optional project (globals listed beside its rows) and an optional scope filter.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListInput {
    pub project_id: Option<String>,
    pub scope: Option<Scope>,
}

/// `EnvSecret.InvalidError`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct InvalidError {
    pub message: String,
    pub field: Option<String>,
}

impl InvalidError {
    pub fn new(field: impl Into<String>, message: impl Into<String>) -> InvalidError {
        InvalidError { message: message.into(), field: Some(field.into()) }
    }
}

/// A service failure: either a validation error the API reports as `env_secret_invalid`, or storage.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Invalid(#[from] InvalidError),
    #[error(transparent)]
    Storage(#[from] anyhow::Error),
}

const RESERVED_NAMES: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "SHELL",
    "IFS",
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "DYLD_INSERT_LIBRARIES",
    "DYLD_LIBRARY_PATH",
    "NODE_OPTIONS",
    "BUN_OPTIONS",
    "OPENCODE_SESSION_ID",
    "OPENCODE_PASSWORD",
    "OPENCODE_FLAGS",
    "OPENCODE_CONFIG",
];

/// `EnvSecret.Name`: a POSIX-style uppercase identifier of 1..=128 chars.
fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_uppercase() || first == '_' => {}
        _ => return false,
    }
    name.chars().count() <= 128 && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

fn validate_scope(scope: Scope, project_id: Option<&str>) -> Result<(), InvalidError> {
    match (scope, project_id) {
        (Scope::Project, None) => {
            Err(InvalidError::new("projectID", "projectID is required for project-scoped secrets"))
        }
        (Scope::Global, Some(_)) => {
            Err(InvalidError::new("projectID", "projectID must be omitted for global secrets"))
        }
        _ => Ok(()),
    }
}

/// `EnvSecret.Service`: the write-only store over the `env_secret` table, with a per-project redactor
/// cache and the values retired by rotation/removal in this process's lifetime (so retained shell
/// output files stay scrubbed, like upstream's `retired` map).
pub struct EnvSecretService {
    db: Database,
    bus: Bus,
    redactors: Mutex<HashMap<String, Arc<Redactor>>>,
    retired: Mutex<HashMap<String, Vec<(String, String)>>>,
}

impl EnvSecretService {
    pub fn new(db: Database, bus: Bus) -> EnvSecretService {
        EnvSecretService { db, bus, redactors: Mutex::new(HashMap::new()), retired: Mutex::new(HashMap::new()) }
    }

    /// Write-only metadata summaries for stored secrets; never exposes values. With a `project_id` the
    /// globals are listed beside that project's rows; a `scope` filter narrows to one scope (project
    /// scope with a project lists only its rows, without one every project's).
    pub fn list(&self, input: &ListInput) -> Result<Vec<Summary>, Error> {
        let rows = self.db.env_secret_list(input.scope.map(|scope| scope.as_str()), input.project_id.as_deref())?;
        Ok(rows.iter().map(Summary::from_row).collect())
    }

    /// [`Self::list`] for a session's project: global and project-scoped summaries, no scope filter.
    pub fn list_project(&self, project_id: Option<&str>) -> Result<Vec<Summary>, Error> {
        self.list(&ListInput { project_id: project_id.map(str::to_string), scope: None })
    }

    /// Creates or rotates a stored secret and publishes `env_secret.updated` (without the value).
    /// Rotation keeps the stored id; the previous value is retired into the redactors.
    pub fn set(&self, input: SetInput) -> Result<Summary, Error> {
        validate_scope(input.scope, input.project_id.as_deref())?;
        if !valid_name(&input.name) {
            return Err(InvalidError::new(
                "name",
                format!("Invalid environment variable name: {}", input.name),
            )
            .into());
        }
        if RESERVED_NAMES.contains(&input.name.as_str()) {
            return Err(InvalidError::new("name", format!("Environment variable name is reserved: {}", input.name)).into());
        }
        if input.value.is_empty()
            || input.value.contains('\0')
            || js_len(&input.value) > 65536
            || js_len(&input.value) < MIN_SECRET_LENGTH
        {
            return Err(InvalidError::new("value", "Secret value is invalid").into());
        }
        if input.scope == Scope::Project {
            let project_id = input.project_id.as_deref().expect("validate_scope");
            if !self.project_exists(project_id)? {
                return Err(InvalidError::new("projectID", format!("Unknown project: {project_id}")).into());
            }
        }
        let key = storage_scope_key(input.scope.as_str(), input.project_id.as_deref());
        if let Some(previous) = self.db.env_secret_get(&key, &input.name)? {
            if previous.value != input.value {
                self.remember_retired(&key, &input.name, &previous.value);
            }
        }
        let now = oc_storage::db::now_ms();
        let row = EnvSecretRow {
            id: oc_schema::id::ascending("sec"),
            name: input.name.clone(),
            scope: input.scope.as_str().to_string(),
            scope_key: key,
            project_id: if input.scope == Scope::Project { input.project_id.clone() } else { None },
            value: input.value.clone(),
            time_created: now,
            time_updated: now,
        };
        let row = self.db.env_secret_upsert(&row)?;
        self.invalidate(scope_of(&row.scope), row.project_id.as_deref());
        tracing::info!(name = %row.name, scope = %row.scope, "env secret stored");
        self.publish(&row);
        Ok(Summary::from_row(&row))
    }

    /// Removes the secret named by `input` if present (publishing `env_secret.updated` and retiring
    /// its value); `Ok(false)` when nothing was stored under it.
    pub fn remove(&self, input: RemoveInput) -> Result<bool, Error> {
        validate_scope(input.scope, input.project_id.as_deref())?;
        let key = storage_scope_key(input.scope.as_str(), input.project_id.as_deref());
        let Some(row) = self.db.env_secret_remove(&key, &input.name)? else { return Ok(false) };
        self.retire(&row);
        Ok(true)
    }

    /// Removes a secret by its `sec_` id if present; see [`Self::remove`].
    pub fn remove_by_id(&self, id: &str) -> Result<bool, Error> {
        let Some(row) = self.db.env_secret_remove_by_id(id)? else { return Ok(false) };
        self.retire(&row);
        Ok(true)
    }

    /// Internal-only runtime resolver for shell injection: the globals, overwritten by the project's
    /// secrets of the same name.
    pub fn resolve(&self, project_id: &str) -> Result<IndexMap<String, String>, Error> {
        let rows = self.db.env_secret_resolve_rows(project_id)?;
        let mut resolved: IndexMap<String, String> = IndexMap::new();
        for scope in [Scope::Global, Scope::Project] {
            for row in rows.iter().filter(|row| scope_of(&row.scope) == scope) {
                resolved.insert(row.name.clone(), row.value.clone());
            }
        }
        Ok(resolved)
    }

    /// The cached per-project redactor covering active and recently rotated/removed secrets.
    pub fn redactor(&self, project_id: &str) -> Result<Arc<Redactor>, Error> {
        if let Some(cached) = self.redactors.lock().get(project_id) {
            return Ok(cached.clone());
        }
        let active = self.resolve(project_id)?;
        let retired = {
            let retired = self.retired.lock();
            let project_key = storage_scope_key("project", Some(project_id));
            let mut entries = retired.get("global").cloned().unwrap_or_default();
            entries.extend(retired.get(&project_key).cloned().unwrap_or_default());
            entries
        };
        let built = Arc::new(Redactor::create(&active, &retired));
        self.redactors.lock().insert(project_id.to_string(), built.clone());
        Ok(built)
    }

    /// The effective `(name, scope)` entries a session's instructions list: globals overwritten by the
    /// project's same-named secrets.
    pub fn effective_entries(&self, project_id: &str) -> Result<Vec<EnvSecretEntry>, Error> {
        let listed = self.list_project(Some(project_id))?;
        let mut effective: IndexMap<String, Scope> = IndexMap::new();
        for summary in listed.iter().filter(|item| item.scope == Scope::Global) {
            effective.insert(summary.name.clone(), Scope::Global);
        }
        for summary in listed.iter().filter(|item| item.scope == Scope::Project) {
            effective.insert(summary.name.clone(), Scope::Project);
        }
        Ok(effective
            .into_iter()
            .map(|(name, scope)| EnvSecretEntry { name, scope: scope.as_str().to_string() })
            .collect())
    }

    /// The `core/secrets` instruction source (`env-secret/instructions.ts`): `removed` while the flag
    /// is off or nothing is configured, otherwise the effective entries for this project.
    pub fn instructions_source(&self, enabled: bool, project_id: &str) -> crate::instructions::Source {
        if !enabled {
            return crate::instructions::env_secret_source(Vec::new());
        }
        match self.effective_entries(project_id) {
            Ok(entries) => crate::instructions::env_secret_source(entries),
            Err(error) => {
                tracing::warn!(%error, "env secret instructions unavailable");
                crate::instructions::env_secret_source(Vec::new())
            }
        }
    }

    fn project_exists(&self, project_id: &str) -> Result<bool, Error> {
        use rusqlite::OptionalExtension;
        Ok(self.db.with(|c| {
            let found: Option<i64> = c.query_row("SELECT 1 FROM project WHERE id = ?", [project_id], |r| r.get(0)).optional()?;
            Ok(found.is_some())
        })?)
    }

    fn remember_retired(&self, key: &str, name: &str, value: &str) {
        let mut retired = self.retired.lock();
        let entries = retired.entry(key.to_string()).or_default();
        if !entries.iter().any(|(n, v)| n == name && v == value) {
            entries.push((name.to_string(), value.to_string()));
        }
    }

    fn invalidate(&self, scope: Scope, project_id: Option<&str>) {
        match scope {
            Scope::Global => self.redactors.lock().clear(),
            Scope::Project => {
                if let Some(project_id) = project_id {
                    self.redactors.lock().remove(project_id);
                }
            }
        }
    }

    fn retire(&self, row: &EnvSecretRow) {
        self.remember_retired(&row.scope_key, &row.name, &row.value);
        self.invalidate(scope_of(&row.scope), row.project_id.as_deref());
        tracing::info!(name = %row.name, scope = %row.scope, "env secret removed");
        self.publish(row);
    }

    fn publish(&self, row: &EnvSecretRow) {
        let mut data = Map::new();
        data.insert("name".into(), json!(row.name));
        data.insert("scope".into(), json!(row.scope));
        if let Some(project_id) = &row.project_id {
            data.insert("projectID".into(), json!(project_id));
        }
        self.bus.publish("env_secret.updated", Value::Object(data), None);
    }
}

// -------------------------------------------------------------------------------------------------
// Redaction (`env-secret/redact.ts`)

/// Values shorter than this (JS string length) are never scrubbed, so ports/booleans are not mangled.
pub const MIN_SECRET_LENGTH: usize = 6;

fn js_len(value: &str) -> usize {
    value.encode_utf16().count()
}

struct Needle {
    text: String,
    replacement: String,
}

/// Scrubs secret values (and their base64/base64url/JSON-escaped/URL-encoded variants) out of text.
/// Built from the active secrets plus the retired ones, so rotated-away values stay hidden.
#[derive(Default)]
pub struct Redactor {
    needles: Vec<Needle>,
    by_first_byte: HashMap<u8, Vec<usize>>,
    max_needle_length: usize,
}

impl Redactor {
    /// `EnvSecretRedact.create(secrets, retired)`: the first name registered for a candidate wins;
    /// longer needles match before shorter ones that contain them.
    pub fn create(secrets: &IndexMap<String, String>, retired: &[(String, String)]) -> Redactor {
        let mut lookup: IndexMap<String, String> = IndexMap::new();
        for (name, raw) in secrets {
            register(&mut lookup, name, raw);
        }
        for (name, value) in retired {
            register(&mut lookup, name, value);
        }
        let mut entries: Vec<(String, String)> = lookup.into_iter().collect();
        // Stable, longest first: `toSorted` upstream, so ties keep registration order.
        entries.sort_by(|a, b| js_len(&b.0).cmp(&js_len(&a.0)));
        let max_needle_length = entries.first().map(|(needle, _)| needle.len()).unwrap_or(0);
        let mut by_first_byte: HashMap<u8, Vec<usize>> = HashMap::new();
        let needles = entries
            .into_iter()
            .enumerate()
            .map(|(index, (text, replacement))| {
                by_first_byte.entry(text.as_bytes()[0]).or_default().push(index);
                Needle { text, replacement }
            })
            .collect();
        Redactor { needles, by_first_byte, max_needle_length }
    }

    /// Whether any needle is registered.
    pub fn active(&self) -> bool {
        !self.needles.is_empty()
    }

    /// The length (JS string length) of the longest registered needle; `0` while inactive. Callers
    /// hold back this many trailing bytes of streamed output so a secret split across chunks is caught.
    pub fn max_needle_length(&self) -> usize {
        self.max_needle_length
    }

    fn needle_at(&self, input: &str, at: usize) -> Option<&Needle> {
        let first = *input.as_bytes().get(at)?;
        self.by_first_byte.get(&first)?.iter().map(|index| &self.needles[*index]).find(|needle| input[at..].starts_with(needle.text.as_str()))
    }

    /// Non-overlapping matches in `input`, longest needle first at each position: `(start, end, replacement)`.
    fn find_matches(&self, input: &str) -> Vec<(usize, usize, String)> {
        let mut matches = Vec::new();
        let mut at = 0;
        while at < input.len() {
            match self.needle_at(input, at) {
                Some(needle) => {
                    matches.push((at, at + needle.text.len(), needle.replacement.clone()));
                    at += needle.text.len();
                }
                None => {
                    at += input[at..].chars().next().map(char::len_utf8).unwrap_or(1);
                }
            }
        }
        matches
    }

    /// Scrubs every registered variant in `input`.
    pub fn text(&self, input: &str) -> String {
        if !self.active() || js_len(input) < MIN_SECRET_LENGTH {
            return input.to_string();
        }
        let matches = self.find_matches(input);
        if matches.is_empty() {
            return input.to_string();
        }
        let mut out = String::with_capacity(input.len());
        let mut cursor = 0;
        for (start, end, replacement) in matches {
            out.push_str(&input[cursor..start]);
            out.push_str(&replacement);
            cursor = end;
        }
        out.push_str(&input[cursor..]);
        out
    }

    /// Scrubs `body` using `prefix`/`suffix` context so secrets straddling chunk boundaries are still
    /// redacted. When `emit_leading` is false (streaming/paginated reads), a secret that began inside
    /// `prefix` was already redacted in the preceding chunk so only its tail in `body` is dropped;
    /// when true (tail-only windows) its tail is replaced with `[REDACTED:<NAME>]`.
    pub fn window(&self, prefix: &str, body: &str, suffix: &str, emit_leading: bool) -> String {
        if body.is_empty() {
            return body.to_string();
        }
        let full = format!("{prefix}{body}{suffix}");
        if !self.active() || js_len(&full) < MIN_SECRET_LENGTH {
            return body.to_string();
        }
        let body_start = prefix.len();
        let body_end = body_start + body.len();
        let mut out = String::new();
        let mut cursor = body_start;
        for (start, end, replacement) in self.find_matches(&full) {
            if end <= body_start {
                continue;
            }
            if start >= body_end {
                break;
            }
            let clamped_start = start.max(cursor);
            let clamped_end = end.min(body_end);
            if clamped_start > cursor {
                out.push_str(&full[cursor..clamped_start]);
            }
            if start >= body_start || emit_leading {
                out.push_str(&replacement);
            }
            cursor = cursor.max(clamped_end);
        }
        if cursor < body_end {
            out.push_str(&full[cursor..body_end]);
        }
        out
    }

    /// Scrubs strings, object keys and array items recursively; scalars pass through unchanged.
    pub fn value(&self, input: &Value) -> Value {
        if !self.active() {
            return input.clone();
        }
        match input {
            Value::String(text) => Value::String(self.text(text)),
            Value::Array(items) => Value::Array(items.iter().map(|item| self.value(item)).collect()),
            Value::Object(map) => {
                Value::Object(map.iter().map(|(key, item)| (self.text(key), self.value(item))).collect())
            }
            other => other.clone(),
        }
    }
}

fn register(lookup: &mut IndexMap<String, String>, name: &str, raw: &str) {
    let replacement = format!("[REDACTED:{name}]");
    for candidate in variants(raw) {
        if js_len(&candidate) < MIN_SECRET_LENGTH {
            continue;
        }
        lookup.entry(candidate).or_insert_with(|| replacement.clone());
    }
}

fn push_variant(variants: &mut Vec<String>, candidate: String) {
    if js_len(&candidate) >= MIN_SECRET_LENGTH && !variants.contains(&candidate) {
        variants.push(candidate);
    }
}

/// `variants(raw)` in redact.ts: the raw value, its trim, base64, base64url, the base64 of the
/// newline-terminated form (`echo "$KEY" | base64`), the JSON-escaped form and `encodeURIComponent`
/// (plus its lowercase-hex form).
fn variants(raw: &str) -> Vec<String> {
    let mut result: Vec<String> = Vec::new();
    push_variant(&mut result, raw.to_string());
    let trimmed = raw.trim();
    if trimmed != raw {
        push_variant(&mut result, trimmed.to_string());
    }
    let standard = &base64::engine::general_purpose::STANDARD;
    push_variant(&mut result, standard.encode(raw.as_bytes()));
    push_variant(&mut result, base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw.as_bytes()));
    push_variant(&mut result, standard.encode(format!("{raw}\n").as_bytes()));
    push_variant(&mut result, base64::engine::general_purpose::URL_SAFE.encode(raw.as_bytes()));
    if trimmed != raw {
        push_variant(&mut result, standard.encode(trimmed.as_bytes()));
    }
    let hex: String = raw.as_bytes().iter().map(|b| format!("{b:02x}")).collect();
    push_variant(&mut result, hex);
    let quoted = serde_json::to_string(raw).unwrap_or_default();
    if quoted.len() >= 2 {
        let escaped = &quoted[1..quoted.len() - 1];
        if escaped != raw {
            push_variant(&mut result, escaped.to_string());
        }
    }
    let encoded = percent_encoding::utf8_percent_encode(raw, URI_COMPONENT).to_string();
    if encoded != raw {
        push_variant(&mut result, encoded.clone());
        let lower = lower_percent_hex(&encoded);
        if lower != encoded {
            push_variant(&mut result, lower);
        }
    }
    result
}

/// `encodeURIComponent`'s unreserved set.
const URI_COMPONENT: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');

fn lower_percent_hex(encoded: &str) -> String {
    let bytes = encoded.as_bytes();
    let mut out = String::with_capacity(encoded.len());
    let mut at = 0;
    while at < encoded.len() {
        if bytes[at] == b'%' && at + 2 < encoded.len() && bytes[at + 1].is_ascii_hexdigit() && bytes[at + 2].is_ascii_hexdigit() {
            out.push('%');
            out.push((bytes[at + 1] as char).to_ascii_lowercase());
            out.push((bytes[at + 2] as char).to_ascii_lowercase());
            at += 3;
        } else {
            let ch = encoded[at..].chars().next().expect("at < len");
            out.push(ch);
            at += ch.len_utf8();
        }
    }
    out
}

// -------------------------------------------------------------------------------------------------
// The `request_secret` tool (`tool/plugin/env-secret.ts`, plugin `opencode.tool.env-secret`)

pub const PLUGIN_ID: &str = "opencode.tool.env-secret";
pub const NAME: &str = "request_secret";
pub const DESCRIPTION: &str = "Request a named environment secret (such as an API key) from the user via a masked, write-only UI prompt.\nUse this tool when a command or task requires an environment variable secret (e.g. ELEVENLABS_API_KEY) that is not currently configured.\nThe user enters the secret directly into OpenCode's local secret store; this tool returns only confirmation that it is set and injected into shell commands (outputs are best-effort scrubbed).";

/// `request_secret`: asks the user to store a named secret through the client's write-only secret UI
/// (the WebUI's inline card / Settings › Secrets; other clients see the generic form, whose message
/// says where to add the value — secret values never travel through a form answer).
pub struct RequestSecretTool {
    secrets: Arc<EnvSecretService>,
    forms: Forms,
}

impl RequestSecretTool {
    pub fn new(secrets: Arc<EnvSecretService>, forms: Forms) -> Arc<dyn Tool> {
        Arc::new(RequestSecretTool { secrets, forms })
    }

    /// The same tool over an [`App`](crate::app::App)'s shared service and forms.
    pub fn from_app(app: &Arc<crate::app::App>) -> Arc<dyn Tool> {
        Self::new(app.env_secrets.clone(), app.forms.clone())
    }
}

fn find_effective(items: &[Summary], name: &str) -> Option<Summary> {
    items
        .iter()
        .find(|item| item.name == name && item.scope == Scope::Project)
        .or_else(|| items.iter().find(|item| item.name == name && item.scope == Scope::Global))
        .cloned()
}

fn fallback_message(name: &str, reason: Option<&str>) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(reason) = reason {
        parts.push(reason.to_string());
    }
    parts.push(format!(
        "Add {name} in OpenCode Secrets: in the desktop app, open Settings › Secrets or type /secret {name} in the composer. Don't paste the value here."
    ));
    parts.join("\n\n")
}

fn meta_map(value: Value) -> Metadata {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

fn failure(message: String, metadata: Value) -> ToolError {
    ToolError::new(message).with_metadata(meta_map(metadata))
}

#[async_trait]
impl Tool for RequestSecretTool {
    fn name(&self) -> &str {
        NAME
    }

    fn options(&self) -> ToolOptions {
        ToolOptions::direct()
    }

    fn definition(&self, _ctx: &DefinitionContext) -> ToolDefinition {
        let mut definition = ToolDefinition::new(
            NAME,
            DESCRIPTION,
            json!({
                "type": "object",
                "properties": {
                    "name": {
                        "type": "string",
                        "pattern": "^[A-Z_][A-Z0-9_]*$",
                        "minLength": 1,
                        "maxLength": 128,
                        "description": "Environment variable name to request (uppercase POSIX identifier, e.g. ELEVENLABS_API_KEY)",
                    },
                    "reason": {
                        "type": "string",
                        "description": "Short explanation shown to the user describing why this secret is needed",
                    },
                    "scope": {
                        "type": "string",
                        "enum": ["global", "project"],
                        "description": "Suggested scope for storing the secret: project (default) or global",
                    },
                },
                "required": ["name"],
                "additionalProperties": false,
            }),
        );
        definition.output_schema = Some(json!({
            "type": "object",
            "properties": {
                "name": { "type": "string", "pattern": "^[A-Z_][A-Z0-9_]*$" },
                "status": { "type": "string", "enum": ["already_set", "set"] },
                "scope": { "type": "string", "enum": ["global", "project"] },
            },
            "required": ["name", "status", "scope"],
            "additionalProperties": false,
        }));
        definition
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let name = input.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
        if !valid_name(&name) {
            return Err(ToolError::new(format!("Invalid environment variable name: {name}")));
        }
        let reason = input.get("reason").and_then(Value::as_str).map(str::to_string);
        let suggested_scope = match input.get("scope").and_then(Value::as_str) {
            None => None,
            Some(value) => Some(Scope::parse(value).ok_or_else(|| ToolError::new(format!("Invalid scope: {value}")))?),
        };

        let request = ctx.permission(NAME, vec![name.clone()], Some(vec![name.clone()]), None);
        if let Err(error) = ctx.host.ask_permission(request).await {
            return Err(error.into_tool_error(format!("Permission denied: {NAME}")));
        }

        let project_id = ctx.project_id.clone();
        let listed = self
            .secrets
            .list_project(Some(&project_id))
            .map_err(|error| ToolError::new(error.to_string()))?;
        if let Some(existing) = find_effective(&listed, &name) {
            let output = json!({ "name": existing.name, "status": "already_set", "scope": existing.scope.as_str() });
            return Ok(ToolResult {
                content: vec![oc_schema::ToolContent::Text {
                    text: format!(
                        "{} is already set ({} scope) and available in shell commands.",
                        existing.name,
                        existing.scope.as_str()
                    ),
                }],
                output: Some(output),
                metadata: Some(meta_map(json!({
                    "name": existing.name,
                    "scope": existing.scope.as_str(),
                    "status": "already_set",
                }))),
            });
        }

        let default_scope = suggested_scope.unwrap_or(Scope::Project);
        let mut form_metadata = Map::new();
        form_metadata.insert("kind".into(), json!("env-secret"));
        form_metadata.insert("message".into(), json!(fallback_message(&name, reason.as_deref())));
        form_metadata.insert("name".into(), json!(name));
        if let Some(reason) = &reason {
            form_metadata.insert("reason".into(), json!(reason));
        }
        form_metadata.insert("defaultScope".into(), json!(default_scope.as_str()));
        form_metadata.insert("projectID".into(), json!(project_id));
        form_metadata.insert("tool".into(), json!({ "messageID": ctx.message_id, "id": ctx.call_id }));
        let form_input = json!({
            "sessionID": ctx.session_id,
            "title": format!("Provide {name}"),
            "metadata": Value::Object(form_metadata),
            "fields": [
                {
                    "key": "status",
                    "title": "Status",
                    "description": format!("Choose Done once {name} is added in OpenCode Secrets."),
                    "type": "string",
                    "required": true,
                    "custom": false,
                    "options": [
                        { "value": "saved", "label": "Done, it is added" },
                        { "value": "skipped", "label": "Not now" },
                    ],
                },
                {
                    "key": "scope",
                    "title": "Scope",
                    "type": "string",
                    "required": false,
                    "custom": false,
                    "default": default_scope.as_str(),
                    "options": [
                        { "value": "project", "label": "Project" },
                        { "value": "global", "label": "Global" },
                    ],
                },
            ],
        });
        let location = oc_schema::types::LocationRef {
            directory: ctx.directory.display().to_string(),
            workspace_id: ctx.workspace_id.clone(),
        };
        let state = self
            .forms
            .ask_at(&form_input, Some(location))
            .await
            .map_err(|error| ToolError::new(error.to_string()))?;

        let answer = match &state {
            crate::form::State::Cancelled(message) => {
                let message = message.clone().unwrap_or_else(|| {
                    format!("The secret request for {name} was cancelled before a value was provided.")
                });
                return Err(failure(message, json!({ "name": name, "cancelled": true })));
            }
            crate::form::State::Answered(answer) => answer,
            crate::form::State::Pending => {
                return Err(failure(
                    format!("The secret request for {name} was cancelled before a value was provided."),
                    json!({ "name": name, "cancelled": true }),
                ));
            }
        };
        if answer.get("status").and_then(Value::as_str) == Some("skipped") {
            return Err(failure(
                format!("The user chose not to provide {name} now."),
                json!({ "name": name, "skipped": true }),
            ));
        }

        // Re-read the store to verify the secret was actually persisted via the write-only API.
        let listed = self
            .secrets
            .list_project(Some(&project_id))
            .map_err(|error| ToolError::new(error.to_string()))?;
        let Some(saved) = find_effective(&listed, &name) else {
            return Err(ToolError::new(format!(
                "{name} is still not set. The user has to add it in OpenCode Secrets (the desktop app's Settings › Secrets, or /secret {name} in its composer) before shell commands can use it."
            )));
        };
        let output = json!({ "name": saved.name, "status": "set", "scope": saved.scope.as_str() });
        Ok(ToolResult {
            content: vec![oc_schema::ToolContent::Text {
                text: format!(
                    "{} is now set ({} scope) and available in shell commands.",
                    saved.name,
                    saved.scope.as_str()
                ),
            }],
            output: Some(output),
            metadata: Some(meta_map(json!({
                "name": saved.name,
                "scope": saved.scope.as_str(),
                "status": "set",
            }))),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::Duration;

    use oc_tools::host::{PermissionError, PermissionRequest, ToolHost};
    use oc_tools::tool::{Tool as _, ToolConfig};

    fn indexmap(pairs: &[(&str, &str)]) -> IndexMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    /// `env-secret.test.ts` "scrubs exact, base64, base64+newline, base64url, JSON-escaped, and
    /// URL-encoded secret values" + the MIN_SECRET_LENGTH skip.
    #[test]
    fn redactor_scrubs_the_value_variants_and_skips_short_values() {
        let raw = "sk_live+abc/123=\"xyz\"";
        let encoded = percent_encoding::utf8_percent_encode(raw, URI_COMPONENT).to_string();
        let lower = lower_percent_hex(&encoded);
        let redactor = Redactor::create(
            &indexmap(&[("ELEVENLABS_API_KEY", raw), ("TINY", "8080")]),
            &[],
        );
        assert!(redactor.active());
        assert!(redactor.max_needle_length() >= raw.len());
        let standard = &base64::engine::general_purpose::STANDARD;
        let cases = [
            format!("raw={raw}"),
            format!("b64={}", standard.encode(raw.as_bytes())),
            format!("b64nl={}", standard.encode(format!("{raw}\n").as_bytes())),
            format!("b64url={}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw.as_bytes())),
            format!("json={}", &serde_json::to_string(raw).unwrap()[1..serde_json::to_string(raw).unwrap().len() - 1]),
            format!("url={encoded}"),
            format!("urlLower={lower}"),
        ];
        for case in cases {
            let scrubbed = redactor.text(&case);
            assert!(scrubbed.contains("[REDACTED:ELEVENLABS_API_KEY]"), "{case} -> {scrubbed}");
            assert!(!scrubbed.contains(raw), "{case} leaked");
        }
        assert_eq!(redactor.text("port 8080 stays"), "port 8080 stays");
        // A value whose versions (raw/base64/hex/...) are all below MIN is never registered; one
        // with longer derived forms (e.g. "8080") legitimately activates the redactor.
        assert!(!Redactor::create(&indexmap(&[("TINY", "aa")]), &[]).active());
        assert_eq!(Redactor::default().text("nothing to scrub"), "nothing to scrub");
    }

    /// `env-secret.test.ts` "replaces longest match first, scrubs object keys & retired values, and
    /// handles chunk boundaries".
    #[test]
    fn redactor_prefers_longest_scrubs_keys_and_retired_and_spans_chunks() {
        let redactor = Redactor::create(
            &indexmap(&[("SHORT_KEY", "secret_token"), ("LONG_KEY", "secret_token_extended_999")]),
            &[("OLD_KEY".to_string(), "retired_secret_value_123".to_string())],
        );
        assert_eq!(redactor.text("value=secret_token_extended_999"), "value=[REDACTED:LONG_KEY]");
        assert_eq!(redactor.text("old=retired_secret_value_123"), "old=[REDACTED:OLD_KEY]");

        let nested = json!({
            "ok": true,
            "secret_token": { "header": "Bearer secret_token", "list": ["clean", "secret_token_extended_999"] },
        });
        assert_eq!(
            redactor.value(&nested),
            json!({
                "ok": true,
                "[REDACTED:SHORT_KEY]": { "header": "Bearer [REDACTED:SHORT_KEY]", "list": ["clean", "[REDACTED:LONG_KEY]"] },
            })
        );

        let chunk1 = redactor.window("", "pre secret_", "token post", false);
        let chunk2 = redactor.window("pre secret_", "token post", "", false);
        assert_eq!(format!("{chunk1}{chunk2}"), "pre [REDACTED:SHORT_KEY] post");
        assert_eq!(redactor.window("pre secret_", "token post", "", true), "[REDACTED:SHORT_KEY] post");
        // A secret wholly in the suffix never reaches this body; a body shorter than the minimum passes.
        assert_eq!(redactor.window("", "ab", "", true), "ab");
        assert_eq!(redactor.window("", "", "secret_token", true), "");
    }

    fn setup() -> (Database, Bus, Arc<EnvSecretService>) {
        let db = Database::memory().unwrap();
        db.with(|c| {
            c.execute(
                "INSERT INTO project (id, worktree, time_created, time_updated, sandboxes) VALUES ('prj_1', '/tmp/x', 0, 0, '[]')",
                [],
            )
        })
        .unwrap();
        let bus = Bus::new(db.clone());
        let service = Arc::new(EnvSecretService::new(db.clone(), bus.clone()));
        (db, bus, service)
    }

    fn set_global(service: &EnvSecretService, name: &str, value: &str) -> Summary {
        service
            .set(SetInput { name: name.into(), value: value.into(), scope: Scope::Global, project_id: None })
            .unwrap()
    }

    fn set_project(service: &EnvSecretService, name: &str, value: &str) -> Summary {
        service
            .set(SetInput {
                name: name.into(),
                value: value.into(),
                scope: Scope::Project,
                project_id: Some("prj_1".into()),
            })
            .unwrap()
    }

    /// `env-secret.test.ts` "stores, rotates, cascades on project delete, retains retired redaction,
    /// and never leaks values" (the cascade itself lives in the storage tests).
    #[test]
    fn service_stores_rotates_resolves_and_retires_without_leaking_values() {
        let (db, bus, service) = setup();
        let mut events = bus.subscribe();

        let created_global = set_global(&service, "ELEVENLABS_API_KEY", "sk_global_111111");
        assert_eq!(created_global.scope, Scope::Global);
        assert_eq!(created_global.project_id, None);
        assert!(created_global.id.starts_with("sec_"));
        let created_project = set_project(&service, "ELEVENLABS_API_KEY", "sk_project_222222");
        assert_eq!(created_project.project_id.as_deref(), Some("prj_1"));

        assert_eq!(service.resolve("prj_1").unwrap()["ELEVENLABS_API_KEY"], "sk_project_222222");

        let rotated = set_project(&service, "ELEVENLABS_API_KEY", "sk_project_333333");
        assert_eq!(rotated.id, created_project.id);
        let redactor = service.redactor("prj_1").unwrap();
        assert_eq!(
            redactor.text("sk_project_222222 and sk_project_333333"),
            "[REDACTED:ELEVENLABS_API_KEY] and [REDACTED:ELEVENLABS_API_KEY]"
        );
        // The cache hands back the same redactor until a write invalidates it.
        assert!(Arc::ptr_eq(&redactor, &service.redactor("prj_1").unwrap()));

        let listed = service.list_project(Some("prj_1")).unwrap();
        assert_eq!(listed.len(), 2);
        let wire = serde_json::to_string(&listed).unwrap();
        assert!(!wire.contains("sk_global_111111") && !wire.contains("sk_project_333333"), "{wire}");

        // The first `env_secret.updated` carries name/scope only.
        let event = events.try_recv().expect("an update event");
        assert_eq!(event.kind, "env_secret.updated");
        assert_eq!(event.data, json!({ "name": "ELEVENLABS_API_KEY", "scope": "global" }));
        assert!(!serde_json::to_string(&event.data).unwrap().contains("sk_global"));

        // Removal by (scope, name) retires the value too; a second removal reports false.
        assert!(service
            .remove(RemoveInput { name: "ELEVENLABS_API_KEY".into(), scope: Scope::Project, project_id: Some("prj_1".into()) })
            .unwrap());
        assert!(!service
            .remove(RemoveInput { name: "ELEVENLABS_API_KEY".into(), scope: Scope::Project, project_id: Some("prj_1".into()) })
            .unwrap());
        let redactor = service.redactor("prj_1").unwrap();
        assert_eq!(redactor.text("gone sk_project_333333"), "gone [REDACTED:ELEVENLABS_API_KEY]");
        assert_eq!(service.resolve("prj_1").unwrap()["ELEVENLABS_API_KEY"], "sk_global_111111");
        drop(db);
    }

    #[test]
    fn service_remove_by_id_and_scope_filters() {
        let (_db, _bus, service) = setup();
        let global = set_global(&service, "GLOBAL_KEY", "global-value-1");
        set_project(&service, "PROJECT_KEY", "project-value-1");
        assert_eq!(service.list(&ListInput::default()).unwrap().len(), 2);
        assert_eq!(service.list(&ListInput { project_id: None, scope: Some(Scope::Global) }).unwrap().len(), 1);
        assert_eq!(
            service.list(&ListInput { project_id: Some("prj_1".into()), scope: Some(Scope::Project) }).unwrap().len(),
            1
        );
        assert!(service.remove_by_id(&global.id).unwrap());
        assert!(!service.remove_by_id(&global.id).unwrap());
        assert_eq!(service.list_project(None).unwrap().len(), 1);
    }

    fn invalid(error: &Error) -> &InvalidError {
        match error {
            Error::Invalid(error) => error,
            Error::Storage(error) => panic!("storage error: {error}"),
        }
    }

    /// `env-secret.test.ts` "validates scope, projectID, and reserved env var names".
    #[test]
    fn service_validates_scope_names_values_and_project() {
        let (_db, _bus, service) = setup();
        let missing = service
            .set(SetInput { name: "MY_KEY".into(), value: "secret_value_1234".into(), scope: Scope::Project, project_id: None })
            .unwrap_err();
        assert_eq!(invalid(&missing).field.as_deref(), Some("projectID"));

        let extra = service
            .set(SetInput {
                name: "MY_KEY".into(),
                value: "secret_value_1234".into(),
                scope: Scope::Global,
                project_id: Some("prj_1".into()),
            })
            .unwrap_err();
        assert_eq!(invalid(&extra).field.as_deref(), Some("projectID"));

        let reserved = service
            .set(SetInput { name: "PATH".into(), value: "/evil/bin".into(), scope: Scope::Global, project_id: None })
            .unwrap_err();
        assert_eq!(invalid(&reserved).field.as_deref(), Some("name"));
        assert_eq!(invalid(&reserved).message, "Environment variable name is reserved: PATH");

        let bad_name = service
            .set(SetInput { name: "lower-case".into(), value: "secret_value_1234".into(), scope: Scope::Global, project_id: None })
            .unwrap_err();
        assert_eq!(invalid(&bad_name).field.as_deref(), Some("name"));

        let empty = service
            .set(SetInput { name: "MY_KEY".into(), value: String::new(), scope: Scope::Global, project_id: None })
            .unwrap_err();
        assert_eq!(invalid(&empty).field.as_deref(), Some("value"));

        let unknown = service
            .set(SetInput {
                name: "MY_KEY".into(),
                value: "secret_value_1234".into(),
                scope: Scope::Project,
                project_id: Some("prj_missing".into()),
            })
            .unwrap_err();
        assert_eq!(invalid(&unknown).message, "Unknown project: prj_missing");

        let bad_remove = service
            .remove(RemoveInput { name: "MY_KEY".into(), scope: Scope::Project, project_id: None })
            .unwrap_err();
        assert_eq!(invalid(&bad_remove).field.as_deref(), Some("projectID"));
    }

    #[test]
    fn instructions_entries_prefer_the_project_scope_and_source_hides_values() {
        let (_db, _bus, service) = setup();
        let off = service.instructions_source(false, "prj_1");
        assert_eq!(off.key, "core/secrets");
        assert!(matches!(off.read, crate::instructions::Read::Removed));

        set_global(&service, "SHARED_KEY", "shared-global-value");
        set_project(&service, "SHARED_KEY", "shared-project-value");
        set_global(&service, "GLOBAL_ONLY", "global-only-value");
        let source = service.instructions_source(true, "prj_1");
        let crate::instructions::Read::Value(value) = &source.read else { panic!("a secrets source") };
        assert_eq!(
            *value,
            json!([
                { "name": "GLOBAL_ONLY", "scope": "global" },
                { "name": "SHARED_KEY", "scope": "project" },
            ])
        );
        let rendered = (source.initial)(value).unwrap();
        assert!(rendered.contains("  - SHARED_KEY (project)"), "{rendered}");
        assert!(rendered.contains("values are hidden"), "{rendered}");
        assert!(!rendered.contains("shared-"), "{rendered}");
        assert_eq!(
            (source.changed)(value, value).unwrap(),
            format!("The available environment secrets have been updated:\n{rendered}")
        );
        assert_eq!((source.removed)(value).unwrap(), "No environment secrets are currently configured.");
    }

    // -------------------------------------------------------------------------------------------------
    // The `request_secret` tool, with a fake client answering its form over the bus.

    struct AllowHost;

    #[async_trait]
    impl ToolHost for AllowHost {
        async fn ask_permission(&self, _request: PermissionRequest) -> Result<(), PermissionError> {
            Ok(())
        }
    }

    struct DenyHost;

    #[async_trait]
    impl ToolHost for DenyHost {
        async fn ask_permission(&self, _request: PermissionRequest) -> Result<(), PermissionError> {
            Err(PermissionError::Blocked { message: "denied by rules".into() })
        }
    }

    fn context(host: Arc<dyn ToolHost>) -> ToolContext {
        ToolContext {
            codemode: false,
            parent_call_id: None,
            calls: None,
            session_id: "ses_secret".into(),
            message_id: "msg_secret".into(),
            call_id: "call_secret".into(),
            agent: "build".into(),
            directory: PathBuf::from("/tmp/x"),
            worktree: PathBuf::from("/tmp/x"),
            project_id: "prj_1".into(),
            workspace_id: None,
            global: Arc::new(oc_util::Global::resolve()),
            cancel: tokio_util::sync::CancellationToken::new(),
            stop: Default::default(),
            progress: Arc::new(|_| {}),
            config: Arc::new(ToolConfig::default()),
            host,
        }
    }

    enum Reply {
        Save(String),
        Skip,
        Cancel,
        Unfulfilled,
    }

    /// A fake client: captures the created form, optionally stores the secret through the service
    /// (as the write-only API would), then replies or cancels.
    fn fake_client(
        bus: &Bus,
        forms: Forms,
        service: Arc<EnvSecretService>,
        reply: Reply,
    ) -> (tokio::task::JoinHandle<()>, Arc<Mutex<Option<Value>>>) {
        let mut rx = bus.subscribe();
        let owner = service.clone();
        let captured = Arc::new(Mutex::new(None));
        let seen = captured.clone();
        let handle = tokio::spawn(async move {
            loop {
                let Ok(event) = rx.recv().await else { return };
                if event.kind != "form.created" {
                    continue;
                }
                let form = event.data["form"].clone();
                let id = form["id"].as_str().unwrap_or_default().to_string();
                match &reply {
                    Reply::Save(value) => {
                        let name = form["metadata"]["name"].as_str().unwrap_or_default().to_string();
                        let _ = owner.set(SetInput {
                            name,
                            value: value.clone(),
                            scope: Scope::Project,
                            project_id: Some("prj_1".into()),
                        });
                        let mut answer = Map::new();
                        answer.insert("status".into(), json!("saved"));
                        answer.insert("scope".into(), json!("project"));
                        let _ = forms.reply(&id, answer);
                    }
                    Reply::Skip => {
                        let mut answer = Map::new();
                        answer.insert("status".into(), json!("skipped"));
                        answer.insert("scope".into(), json!("project"));
                        let _ = forms.reply(&id, answer);
                    }
                    Reply::Unfulfilled => {
                        let mut answer = Map::new();
                        answer.insert("status".into(), json!("saved"));
                        answer.insert("scope".into(), json!("project"));
                        let _ = forms.reply(&id, answer);
                    }
                    Reply::Cancel => {
                        let _ = forms.cancel(&id, None);
                    }
                }
                *seen.lock() = Some(form);
                return;
            }
        });
        (handle, captured)
    }

    fn tool_env() -> (Database, Bus, Arc<EnvSecretService>, Forms, Arc<dyn Tool>) {
        let (db, bus, service) = setup();
        let forms = Forms::new(bus.clone());
        let tool = RequestSecretTool::new(service.clone(), forms.clone());
        (db, bus, service, forms, tool)
    }

    async fn run(tool: &Arc<dyn Tool>, input: Value, host: Arc<dyn ToolHost>) -> Result<ToolResult, ToolError> {
        tokio::time::timeout(Duration::from_secs(10), tool.execute(input, context(host)))
            .await
            .expect("request_secret settles")
    }

    #[test]
    fn request_secret_definition_is_direct_with_upstream_text() {
        let (_db, _bus, _service, _forms, tool) = tool_env();
        assert_eq!(tool.name(), "request_secret");
        assert!(!tool.options().codemode);
        let definition = tool.definition(&DefinitionContext::default());
        assert_eq!(definition.description, DESCRIPTION);
        assert!(DESCRIPTION.starts_with("Request a named environment secret"));
        assert_eq!(definition.input_schema["required"], json!(["name"]));
        assert_eq!(definition.input_schema["properties"]["name"]["pattern"], json!("^[A-Z_][A-Z0-9_]*$"));
        assert_eq!(definition.output_schema.unwrap()["properties"]["status"]["enum"], json!(["already_set", "set"]));
    }

    #[tokio::test]
    async fn request_secret_reports_already_set_without_asking() {
        let (_db, _bus, service, _forms, tool) = tool_env();
        set_project(&service, "ELEVENLABS_API_KEY", "sk_eleven_live_9876543210");
        let result = run(&tool, json!({ "name": "ELEVENLABS_API_KEY" }), Arc::new(AllowHost)).await.unwrap();
        assert_eq!(result.output, Some(json!({ "name": "ELEVENLABS_API_KEY", "status": "already_set", "scope": "project" })));
        assert_eq!(
            result.text_content(),
            "ELEVENLABS_API_KEY is already set (project scope) and available in shell commands."
        );
        assert_eq!(result.metadata.unwrap()["status"], json!("already_set"));
    }

    #[tokio::test]
    async fn request_secret_asks_and_reports_set_once_stored() {
        let (_db, bus, service, forms, tool) = tool_env();
        let (client, captured) = fake_client(&bus, forms.clone(), service.clone(), Reply::Save("sk_stripe_live_5555555555".into()));
        let result = run(
            &tool,
            json!({ "name": "STRIPE_API_KEY", "reason": "Needed for Stripe CLI" }),
            Arc::new(AllowHost),
        )
        .await
        .unwrap();
        client.await.unwrap();
        assert_eq!(result.output, Some(json!({ "name": "STRIPE_API_KEY", "status": "set", "scope": "project" })));
        assert!(!serde_json::to_string(&result.output).unwrap().contains("sk_stripe"));

        let form = captured.lock().clone().expect("the form was asked");
        assert_eq!(form["title"], json!("Provide STRIPE_API_KEY"));
        assert_eq!(form["metadata"]["kind"], json!("env-secret"));
        assert!(form["metadata"]["message"].as_str().unwrap().contains("Settings › Secrets"));
        assert!(form["metadata"]["message"].as_str().unwrap().starts_with("Needed for Stripe CLI\n\n"));
        assert_eq!(form["metadata"]["defaultScope"], json!("project"));
        assert_eq!(form["metadata"]["projectID"], json!("prj_1"));
        assert_eq!(form["metadata"]["tool"], json!({ "messageID": "msg_secret", "id": "call_secret" }));
        let fields = form["fields"].as_array().unwrap();
        assert_eq!(fields[0]["key"], json!("status"));
        assert_eq!(fields[0]["options"][0]["value"], json!("saved"));
        assert_eq!(fields[1]["key"], json!("scope"));
        assert_eq!(fields[1]["default"], json!("project"));
    }

    #[tokio::test]
    async fn request_secret_skip_cancel_and_unfulfilled_fail() {
        let (_db, bus, service, forms, tool) = tool_env();

        let (client, _) = fake_client(&bus, forms.clone(), service.clone(), Reply::Skip);
        let skipped = run(&tool, json!({ "name": "SKIPPED_KEY" }), Arc::new(AllowHost)).await.unwrap_err();
        client.await.unwrap();
        assert!(skipped.message.contains("chose not to provide SKIPPED_KEY"), "{}", skipped.message);
        assert_eq!(skipped.metadata.unwrap()["skipped"], json!(true));

        let (client, _) = fake_client(&bus, forms.clone(), service.clone(), Reply::Cancel);
        let cancelled = run(&tool, json!({ "name": "CANCELLED_KEY" }), Arc::new(AllowHost)).await.unwrap_err();
        client.await.unwrap();
        assert!(cancelled.message.contains("was cancelled before a value was provided"), "{}", cancelled.message);
        assert_eq!(cancelled.metadata.unwrap()["cancelled"], json!(true));

        let (client, _) = fake_client(&bus, forms.clone(), service.clone(), Reply::Unfulfilled);
        let unfulfilled = run(&tool, json!({ "name": "UNSAVED_KEY" }), Arc::new(AllowHost)).await.unwrap_err();
        client.await.unwrap();
        assert!(unfulfilled.message.contains("UNSAVED_KEY is still not set"), "{}", unfulfilled.message);
    }

    #[tokio::test]
    async fn request_secret_denied_permission_fails_before_asking() {
        let (_db, _bus, _service, _forms, tool) = tool_env();
        let denied = run(&tool, json!({ "name": "STRIPE_API_KEY" }), Arc::new(DenyHost)).await.unwrap_err();
        assert_eq!(denied.message, "Permission denied: request_secret");
    }
}
