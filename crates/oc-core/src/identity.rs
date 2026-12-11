//! The identity service (`packages/core/src/identity.ts`, 2.5.1 M3.3): a location service parallel
//! to `models.rs`/`mcp.rs` that owns the current token of each configured `oidc` identity and the
//! `{identity:<id>}` fill of request headers.
//!
//! The sign-in itself is M3.2 (`oc_ai::credentials::flows::identity::IdentityOidcFlow`, registered on
//! every provider that names the identity; the credential persists once under `identity:<id>`). This
//! service reads that credential through the location's [`Integrations`] registry, so a renewal runs
//! the registered flow's `refresh` under the store's refresh lock (`refresh_locked`/`refresh_stored`
//! in `oc-ai`, shared across processes through the credential flock) — the same path a normal
//! connection resolution takes. It never talks to the network itself.
//!
//! Two deliberate hardenings/contracts on top of upstream (research `m3-identities-oidc.md` §2.3/§3):
//!
//! * **Fill is restricted to the named identity.** Upstream `headers()` replaces every
//!   `{identity:<id>}` it finds, so a provider naming `acme` with a stray `{identity:vault}` header
//!   would send both tokens to `acme`'s gateway. Here [`IdentityService::headers`] (and the pure
//!   [`fill`]) only substitute the identity the provider/MCP server actually names; placeholders for
//!   any other identity stay literal. With no named identity nothing is filled at all (the literal
//!   placeholder reaches the gateway and fails there, exactly like the upstream flag-off path).
//! * **Fail-closed.** A provider that names an identity uses only that identity's token: an
//!   undefined identity is [`IdentityError::NotFound`], a missing/rejected/mismatched sign-in is
//!   [`IdentityError::SignInRequired`], and no other credential (the provider's own key included)
//!   is ever resolved as a fallback. Callers gate the whole branch on the `identities` flag, so
//!   with the flag off (`resolve_named` returns `None`) the pre-M3 behaviour is untouched.
//!
//! * **`command` identities are origin-gated (M3.6, research §5).** A `command` identity runs a
//!   local program, so [`configured`] only admits one from a trusted config origin — the global
//!   config dir, the managed system dir / MDM preferences, or a virtual (content/in-memory)
//!   document this process supplied. A `command` from a project document (`.opencode/` or a bare
//!   `opencode.json` in a repository), a well-known (remote) document, or an
//!   integration-contributed document is omitted with a warning and never runs: a cloned repo or a
//!   remote org config must not be able to execute a program on this machine by naming a provider.
//!   An omitted command does not shadow an earlier trusted definition of the same id, and `oidc`
//!   identities are admitted from every origin, exactly as upstream.
//!
//! `command` tokens are spawned directly (no shell) with a scrubbed environment, a 60 s timeout and
//! a 1 MiB stdout cap; stdout/stderr never appear in errors. The token is cached per identity
//! (process-wide, because the service is rebuilt per resolve: see [`IdentityService`]) for 5 minutes
//! or until its `expires_at` comes within [`REFRESH_AHEAD_MS`]; a failed run is never cached.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use indexmap::IndexMap;
use oc_ai::credentials::flows::identity::{
    IdentityOidcConfig, is_rejected, jwt_expiry_ms, owns, storage_integration_id,
};
use oc_ai::credentials::integration::ConnectionInfo;
use oc_ai::credentials::{Clock, CredentialValue, Integrations, system_clock};
use oc_config::schema::{Entry, Identity, IdentityCommand, IdentityOidc};
use tokio::io::AsyncReadExt;

/// Renew this close to expiry (upstream `REFRESH_AHEAD`): short-lived tokens (Keycloak's 5-minute
/// default) are not renewed on every request, but a token is never sent within 30 s of dying.
pub const REFRESH_AHEAD_MS: u64 = 30_000;

/// How long a `command` token without `expires_at` is used before the command runs again
/// (upstream `COMMAND_TTL`).
pub const COMMAND_TTL_MS: u64 = 5 * 60_000;

/// How long a `command` identity program may run (upstream `COMMAND_TIMEOUT`).
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);

/// Maximum command stdout kept in memory (upstream `maxOutputBytes`): 1 MiB.
pub const COMMAND_MAX_OUTPUT_BYTES: usize = 1024 * 1024;

const PLACEHOLDER_PREFIX: &str = "{identity:";

/// Identity service errors — messages byte-identical to upstream `Identity.NotFound` /
/// `.SignInRequired` / `.Token` (`Display` is hand-written: the sign-in message composes an
/// optional reason prefix).
#[derive(Debug, Clone, PartialEq)]
pub enum IdentityError {
    NotFound { identity: String },
    SignInRequired { identity: String, name: String, reason: Option<String> },
    Token { identity: String, name: String, detail: String },
}

impl std::fmt::Display for IdentityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IdentityError::NotFound { identity } => {
                write!(f, "Identity \"{identity}\" isn't defined. Add it to \"identities\" in your config.")
            }
            IdentityError::SignInRequired { name, reason, .. } => {
                if let Some(reason) = reason {
                    write!(f, "{reason}. ")?;
                }
                write!(f, "Sign in to {name} in /connect.")
            }
            IdentityError::Token { name, detail, .. } => write!(f, "Could not get a token for {name}: {detail}"),
        }
    }
}

impl std::error::Error for IdentityError {}

impl IdentityError {
    /// Upstream `_tag`.
    pub fn tag(&self) -> &'static str {
        match self {
            IdentityError::NotFound { .. } => "Identity.NotFound",
            IdentityError::SignInRequired { .. } => "Identity.SignInRequired",
            IdentityError::Token { .. } => "Identity.Token",
        }
    }

    fn sign_in(identity: &str, name: &str, reason: Option<&str>) -> Self {
        IdentityError::SignInRequired { identity: identity.into(), name: name.into(), reason: reason.map(str::to_string) }
    }
}

/// The roots a `command` identity may come from: the global config dir (which also holds the
/// per-project personal overlay, `…/project/<id>`) and the managed system config dir. Computed on
/// demand from the process environment, like every other global-path read in this codebase.
fn command_trusted_roots() -> Vec<PathBuf> {
    vec![oc_util::global::Global::resolve().config, oc_config::discovery::platform_system_directory()]
}

/// Whether `entry` may supply a `command` identity (the M3.6 origin gate; see the module docs).
///
/// `Entry` carries exactly three origin fields — `path`, `wellknown` (the remote origin string) and
/// `integration` (the connection that contributed the document) — and this gate is built from them:
///
/// * `wellknown: Some(_)` — remote organization config: never trusted for execution.
/// * `integration: Some(_)` — a document an integration connection delivered (e.g. a workspace
///   config): remote-supplied, never trusted for execution.
/// * `path: None` (and neither of the above) — a virtual document this process supplied itself
///   (`OPENCODE_CONFIG_CONTENT`, an embedder's in-memory document): local by construction, trusted.
/// * `path: Some(p)` — trusted only under the global config dir or the managed system dir, or when
///   `p` is the MDM managed-preferences plist (`ai.opencode.managed.plist`, the only `.plist` the
///   loader ever turns into a config document). Everything else — a project's `.opencode/` dirs and
///   bare repo-root `opencode.json` files, an explicit `OPENCODE_CONFIG` file outside those roots —
///   is untrusted and fail-closed. `oidc` identities ignore this gate entirely.
fn command_origin_trusted(entry: &Entry, roots: &[PathBuf]) -> bool {
    let Entry::Document { path, wellknown, integration, .. } = entry else { return false };
    if wellknown.is_some() || integration.is_some() {
        return false;
    }
    match path {
        None => true,
        Some(path) => {
            roots.iter().any(|root| path.starts_with(root))
                || path.file_name().is_some_and(|name| name == "ai.opencode.managed.plist")
        }
    }
}

/// The identities from every config document, a later document replacing an earlier one's identity
/// of the same id (upstream `Identity.configured`; mirrors the identities fold of
/// `integrations::identity_sign_ins`, including integration-contributed documents).
///
/// Exception (M3.6 origin gate): a `command` identity from an untrusted origin is omitted — with a
/// warning naming the identity and origin — and does not replace an earlier definition of the same
/// id. Everything downstream (`token`, headers, MCP token source, provider resolution) reads through
/// this fold, so the gate is the single point where project/remote config loses the ability to run
/// a local program.
pub fn configured(entries: &[Entry]) -> IndexMap<String, Identity> {
    let mut out: IndexMap<String, Identity> = IndexMap::new();
    let mut roots: Option<Vec<PathBuf>> = None;
    for entry in entries {
        let Entry::Document { info, .. } = entry else { continue };
        for (id, identity) in info.identities.iter().flatten() {
            if identity.command().is_some() {
                let roots = roots.get_or_insert_with(command_trusted_roots);
                if !command_origin_trusted(entry, roots) {
                    tracing::warn!(
                        identity = %id,
                        path = ?entry.path(),
                        wellknown = ?entry.wellknown(),
                        "omitted `command` identity from an untrusted config origin: a command identity \
                         only runs from local/global or managed config, never from project or remote config"
                    );
                    continue;
                }
            }
            out.insert(id.clone(), identity.clone());
        }
    }
    out
}

/// The providers config names an identity for (upstream `Identity.providers`): later documents win
/// per provider; integration-contributed documents' providers are left out.
pub fn providers_named(entries: &[Entry]) -> IndexMap<String, String> {
    let mut out: IndexMap<String, String> = IndexMap::new();
    for entry in entries {
        let Entry::Document { info, integration: None, .. } = entry else { continue };
        for (id, provider) in info.providers.iter().flatten() {
            if let Some(identity) = &provider.identity {
                out.insert(id.clone(), identity.clone());
            }
        }
    }
    out
}

/// The identity `provider_id` names, when config names one.
pub fn named_for(entries: &[Entry], provider_id: &str) -> Option<String> {
    providers_named(entries).get(provider_id).cloned()
}

/// The identity a resolve must send for `provider_id`: the named one while the `identities` flag
/// is on, `None` otherwise (flag off: the provider keeps its own connection, upstream's
/// flag-off path; an identity named by a provider the flag does not cover yet never resolves).
pub fn resolve_named(entries: &[Entry], provider_id: &str, identities_enabled: bool) -> Option<String> {
    identities_enabled.then(|| named_for(entries, provider_id)).flatten()
}

/// Whether a token expiring at `expires` (epoch ms, `0` = never expires client-side) is due for
/// renewal at `now`: inside [`REFRESH_AHEAD_MS`] of expiry. An opaque token without an expiry
/// (`expires == 0`) is sent until the gateway refuses it (upstream `Credential.expiring`).
pub fn needs_refresh(expires: u64, now: u64) -> bool {
    expires != 0 && expires <= now.saturating_add(REFRESH_AHEAD_MS)
}

/// One placeholder occurrence found in a header value: byte range of the whole `{identity:<id>}`
/// and the id inside it.
fn placeholder_at(value: &str, start: usize) -> Option<(usize, &str)> {
    let rest = value.get(start + PLACEHOLDER_PREFIX.len()..)?;
    let close = rest.find('}')?;
    let id = &rest[..close];
    (!id.is_empty()).then_some((start + PLACEHOLDER_PREFIX.len() + close + 1, id))
}

/// The identities header values reference as `{identity:<id>}` (upstream `Identity.referenced`).
pub fn referenced(headers: &IndexMap<String, String>) -> HashSet<String> {
    let mut out = HashSet::new();
    for value in headers.values() {
        let mut from = 0;
        while let Some(rel) = value[from..].find(PLACEHOLDER_PREFIX) {
            let start = from + rel;
            match placeholder_at(value, start) {
                Some((end, id)) => {
                    out.insert(id.to_string());
                    from = end;
                }
                None => from = start + PLACEHOLDER_PREFIX.len(),
            }
        }
    }
    out
}

/// Sends `token` as the bearer token, replacing any `Authorization` header in `headers`
/// (upstream `Identity.bearer`: case-insensitive removal, `Authorization` appended last, so the
/// result never carries two `Authorization` entries).
pub fn bearer(headers: &IndexMap<String, String>, token: &str) -> IndexMap<String, String> {
    let mut out: IndexMap<String, String> =
        headers.iter().filter(|(k, _)| !k.eq_ignore_ascii_case("authorization")).map(|(k, v)| (k.clone(), v.clone())).collect();
    out.insert("Authorization".into(), format!("Bearer {token}"));
    out
}

/// Replaces every `{identity:<named>}` in the header values with `token` (the raw token, no
/// `Bearer` prefix — a referencing header chooses its own scheme, e.g.
/// `x-portkey-api-key: {identity:acme}`). Placeholders naming any other identity stay literal
/// (the hardening above).
pub fn fill(headers: &IndexMap<String, String>, named: &str, token: &str) -> IndexMap<String, String> {
    headers
        .iter()
        .map(|(key, value)| {
            let mut out = String::with_capacity(value.len());
            let mut from = 0;
            while let Some(rel) = value[from..].find(PLACEHOLDER_PREFIX) {
                let start = from + rel;
                match placeholder_at(value, start) {
                    Some((end, id)) => {
                        out.push_str(&value[from..start]);
                        if id == named {
                            out.push_str(token);
                        } else {
                            out.push_str(&value[start..end]);
                        }
                        from = end;
                    }
                    None => {
                        out.push_str(&value[from..start + PLACEHOLDER_PREFIX.len()]);
                        from = start + PLACEHOLDER_PREFIX.len();
                    }
                }
            }
            out.push_str(&value[from..]);
            (key.clone(), out)
        })
        .collect()
}

/// The `oc-ai` view of one configured identity (the conversion `integrations::identity_sign_ins`
/// does for registration; `oc-ai` does not depend on `oc-config`).
fn flow_config(oidc: &oc_config::schema::IdentityOidc) -> IdentityOidcConfig {
    IdentityOidcConfig {
        name: oidc.name.clone(),
        issuer: oidc.issuer.clone(),
        client_id: oidc.client_id.clone(),
        client_secret: oidc.client_secret.clone(),
        scope: oidc.scope.clone(),
        token: oidc.token.map(|t| t.as_str().to_string()),
        callback_port: oidc.callback_port,
        redirect_uri: oidc.redirect_uri.clone(),
    }
}

/// One parsed `command` stdout: the token and its expiry (epoch ms), when the command named one.
struct ParsedCommandOutput {
    token: String,
    expires_ms: Option<u64>,
}

/// The `expires_at` of a command's JSON output as epoch ms: a number is Unix seconds, a string is
/// Unix seconds or an RFC 3339 timestamp (upstream's `Date.parse` fallback); anything else is no
/// expiry (the 5-minute `COMMAND_TTL_MS` applies).
fn expires_at_ms(value: &serde_json::Value) -> Option<u64> {
    if let Some(seconds) = value.as_f64() {
        return seconds.is_finite().then_some(seconds).filter(|s| *s >= 0.0).map(|s| (s * 1000.0) as u64);
    }
    let text = value.as_str()?.trim();
    if let Ok(seconds) = text.parse::<f64>() {
        return seconds.is_finite().then_some(seconds).filter(|s| *s >= 0.0).map(|s| (s * 1000.0) as u64);
    }
    chrono::DateTime::parse_from_rfc3339(text).ok().map(|at| at.timestamp_millis().max(0) as u64)
}

/// Parse a `command` identity's stdout (upstream `parseOutput`): trimmed bare token, or JSON
/// `{"token": ..., "expires_at": ...}`. `None` means no usable token (empty output, malformed JSON
/// object, or an empty `token`).
fn parse_command_output(stdout: &str) -> Option<ParsedCommandOutput> {
    let text = stdout.trim();
    if text.is_empty() {
        return None;
    }
    if !text.starts_with('{') {
        return Some(ParsedCommandOutput { token: text.to_string(), expires_ms: None });
    }
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let token = value.get("token")?.as_str()?;
    if token.is_empty() {
        return None;
    }
    Some(ParsedCommandOutput {
        token: token.to_string(),
        expires_ms: value.get("expires_at").and_then(expires_at_ms),
    })
}

/// The minimal environment a `command` identity program runs with: the service's environment is
/// never inherited wholesale (research §5, the HOST's G4). `PATH` (so bare program names resolve,
/// with a platform default when the service itself has none), `HOME`, locale and `TMPDIR` — the
/// things a token helper (vault, az, gcloud) legitimately needs — and nothing secret-shaped.
fn minimal_command_env() -> Vec<(String, String)> {
    fn push(env: &mut Vec<(String, String)>, key: &str) {
        if let Ok(value) = std::env::var(key)
            && !env.iter().any(|(k, _)| k == key)
        {
            env.push((key.to_string(), value));
        }
    }
    let mut env: Vec<(String, String)> = Vec::new();
    push(&mut env, "PATH");
    if !env.iter().any(|(k, _)| k == "PATH") {
        env.push(("PATH".into(), default_path_env()));
    }
    push(&mut env, "HOME");
    push(&mut env, "LANG");
    push(&mut env, "LC_ALL");
    push(&mut env, "TMPDIR");
    #[cfg(windows)]
    {
        push(&mut env, "USERPROFILE");
        push("SystemRoot");
        push("TEMP");
        push("TMP");
        push("PATHEXT");
    }
    env
}

#[cfg(unix)]
fn default_path_env() -> String {
    "/usr/local/bin:/usr/bin:/bin".into()
}

#[cfg(not(unix))]
fn default_path_env() -> String {
    String::new()
}

/// Run a `command` identity program and parse its token. Direct spawn (no shell), scrubbed
/// environment, stdin closed, stderr discarded (never captured, so it cannot leak into an error or
/// a log), stdout capped at [`COMMAND_MAX_OUTPUT_BYTES`], killed when `timeout` elapses
/// (`kill_on_drop`). Every failure is a generic detail string — never program output:
///
/// * spawn failure / timeout / read failure: `"the command failed to start or did not finish in time"`
/// * non-zero exit: `"the command exited with status <code>"` (or "terminated by a signal")
/// * stdout over the cap: `"the command output exceeded 1 MiB"`
/// * success without a token: `"the command printed no token"`
async fn run_identity_command(argv: &[String], timeout: Duration) -> Result<ParsedCommandOutput, String> {
    let failed = "the command failed to start or did not finish in time".to_string();
    let Some((program, args)) = argv.split_first() else {
        return Err("the command is empty".into());
    };
    let mut command = tokio::process::Command::new(program);
    command
        .args(args)
        .env_clear()
        .envs(minimal_command_env())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = command.spawn().map_err(|_| failed.clone())?;
    let mut stdout = child.stdout.take().ok_or_else(|| failed.clone())?;

    enum ReadEnd {
        Eof(Vec<u8>),
        TooLarge,
        Failed,
    }
    let outcome = tokio::time::timeout(timeout, async move {
        let mut buf: Vec<u8> = Vec::new();
        let mut chunk = [0_u8; 8192];
        let end = loop {
            match stdout.read(&mut chunk).await {
                Ok(0) => break ReadEnd::Eof(buf),
                Ok(n) => {
                    if buf.len().saturating_add(n) > COMMAND_MAX_OUTPUT_BYTES {
                        break ReadEnd::TooLarge;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                Err(_) => break ReadEnd::Failed,
            }
        };
        match end {
            ReadEnd::Eof(bytes) => Ok((bytes, child.wait().await)),
            // Dropping the child kills it (kill_on_drop); no status is waited for.
            other => Err(other),
        }
    })
    .await;

    let (bytes, status) = match outcome {
        Err(_) => return Err(failed),
        Ok(Err(ReadEnd::TooLarge)) => return Err("the command output exceeded 1 MiB".into()),
        Ok(Err(_)) => return Err(failed),
        Ok(Ok(pair)) => pair,
    };
    let status = status.map_err(|_| failed)?;
    if !status.success() {
        return Err(match status.code() {
            Some(code) => format!("the command exited with status {code}"),
            None => "the command was terminated by a signal".into(),
        });
    }
    parse_command_output(&String::from_utf8_lossy(&bytes)).ok_or_else(|| "the command printed no token".into())
}

/// A cached `command` token. Process-wide on purpose: [`IdentityService`] is rebuilt per resolve
/// (a fresh token per request for `oidc`), so a per-instance cache would re-run the command on
/// every model request. Keyed by identity id and validated against the exact argv, like upstream's
/// `JSON.stringify(command)` cache key; a changed definition never serves the old token.
struct CommandCacheEntry {
    command: Vec<String>,
    token: String,
    expires: u64,
}

static COMMAND_CACHE: LazyLock<Mutex<HashMap<String, CommandCacheEntry>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static COMMAND_LOCKS: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn command_cache_get(id: &str, command: &[String], now: u64) -> Option<String> {
    let cache = COMMAND_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let entry = cache.get(id)?;
    (entry.command == command && entry.expires > now.saturating_add(REFRESH_AHEAD_MS)).then(|| entry.token.clone())
}

fn command_cache_put(id: &str, command: Vec<String>, token: String, expires: u64, now: u64) {
    let mut cache = COMMAND_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    // Do not retain expired tokens (review 2026-12-12): only live entries stay in the page.
    cache.retain(|_, entry| entry.expires > now.saturating_add(REFRESH_AHEAD_MS));
    cache.insert(id.to_string(), CommandCacheEntry { command, token, expires });
}

/// The per-identity run lock (upstream's keyed mutex): concurrent resolves for one identity share
/// one run instead of spawning the command twice.
fn command_lock(id: &str) -> Arc<tokio::sync::Mutex<()>> {
    COMMAND_LOCKS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(id.to_string())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

/// The identity service of one location: the configured identities plus the location's integration
/// registry (whose store holds the `identity:<id>` credentials and whose registered
/// `IdentityOidcFlow` renews them under lock). Built per resolve from the location's entries —
/// nothing token-shaped is cached on the instance, so a long session always sends a fresh `oidc`
/// token. (`command` tokens are the exception: their cache is process-wide, see
/// [`command_cache_get`], because re-running the program per request is the cost being avoided.)
pub struct IdentityService {
    configured: IndexMap<String, Identity>,
    integrations: Arc<Integrations>,
    clock: Clock,
    command_timeout: Duration,
}

impl IdentityService {
    pub fn new(configured: IndexMap<String, Identity>, integrations: Arc<Integrations>) -> Self {
        Self { configured, integrations, clock: system_clock(), command_timeout: COMMAND_TIMEOUT }
    }

    /// [`IdentityService::new`] over the identities of `entries` (see [`configured`]).
    pub fn for_entries(integrations: Arc<Integrations>, entries: &[Entry]) -> Self {
        Self::new(configured(entries), integrations)
    }

    /// Injectable clock (tests).
    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    /// How long a `command` identity program may run before it is killed (default
    /// [`COMMAND_TIMEOUT`]; tests use a short timeout instead of waiting a minute).
    pub fn with_command_timeout(mut self, timeout: Duration) -> Self {
        self.command_timeout = timeout;
        self
    }

    /// The identity configured under `id`, if any.
    pub fn get(&self, id: &str) -> Option<&Identity> {
        self.configured.get(id)
    }

    /// The `oc-ai` config of `id`, or [`IdentityError::NotFound`] when it isn't defined. A
    /// `command` identity has no OIDC sign-in to configure: [`IdentityError::Token`] by name.
    pub fn oidc_config(&self, id: &str) -> Result<IdentityOidcConfig, IdentityError> {
        let identity = self.configured.get(id).ok_or_else(|| IdentityError::NotFound { identity: id.into() })?;
        identity.oidc().map(flow_config).ok_or_else(|| IdentityError::Token {
            identity: id.into(),
            name: identity.name().into(),
            detail: "the identity is a command identity and has no OIDC sign-in".into(),
        })
    }

    /// A current token for `id`, renewed when it is about to expire (upstream `Identity.token`):
    /// the access token, or the ID token when the identity's `token` is `"id"` (reused only while
    /// unexpired). The saved sign-in must be `owns()`-ed by this definition — another
    /// issuer/client's credential is never sent and its refresh token never used; a refused
    /// renewal leaves the credential invalidated in place (M3.2) and surfaces as
    /// [`IdentityError::SignInRequired`], never as a fallback credential.
    ///
    /// The renewal itself goes through [`Integrations::resolve`] on the stored credential, i.e.
    /// the registered flow's `refresh` under the store's refresh lock (which re-reads the row and
    /// discards the result if the row changed meanwhile). That path re-checks expiry with the
    /// store's wider 5-minute window, which contains this service's 30 s decision, so a token
    /// this service considers due is always renewed there. Registration is part of the contract:
    /// catalog builds register the flow while the flag is on (`register_identity_sign_ins`), and
    /// resolution only runs against a built catalog.
    pub async fn token(&self, id: &str) -> Result<String, IdentityError> {
        let Some(identity) = self.configured.get(id) else {
            return Err(IdentityError::NotFound { identity: id.into() });
        };
        match identity {
            Identity::Command(command) => self.command_token(id, command).await,
            Identity::Oidc(oidc) => self.oidc_token(id, oidc).await,
        }
    }

    /// A `command` identity's token: run the program (no shell, scrubbed environment — see
    /// [`run_identity_command`]) unless a cached token for this exact argv is still comfortably
    /// valid. No credential store, no sign-in, no `owns` — the definition is the whole contract,
    /// and [`configured`] already applied the origin gate. A failed run is never cached, so the
    /// next request retries the program.
    async fn command_token(&self, id: &str, command: &IdentityCommand) -> Result<String, IdentityError> {
        let fail = |detail: String| IdentityError::Token { identity: id.into(), name: command.name.clone(), detail };
        if command.command.is_empty() {
            return Err(fail("the command is empty".into()));
        }
        let lock = command_lock(id);
        let _run = lock.lock().await;
        let now = (self.clock)();
        if let Some(token) = command_cache_get(id, &command.command, now) {
            return Ok(token);
        }
        let parsed = run_identity_command(&command.command, self.command_timeout).await.map_err(fail)?;
        let expires = parsed.expires_ms.unwrap_or_else(|| now.saturating_add(COMMAND_TTL_MS));
        command_cache_put(id, command.command.clone(), parsed.token.clone(), expires, now);
        Ok(parsed.token)
    }

    /// The `oidc` branch of [`IdentityService::token`].
    async fn oidc_token(&self, id: &str, oidc: &IdentityOidc) -> Result<String, IdentityError> {
        let config = flow_config(oidc);
        let name = config.name.clone();
        let sign_in = |reason: Option<&str>| IdentityError::sign_in(id, &name, reason);
        let storage_id = storage_integration_id(id);
        let saved = self
            .integrations
            .store()
            .list(&storage_id)
            .await
            .map_err(|e| IdentityError::Token { identity: id.into(), name: name.clone(), detail: e.to_string() })?
            .into_iter()
            .last();
        let Some(saved) = saved else { return Err(sign_in(None)) };
        let Some(oauth) = saved.value.as_oauth() else { return Err(sign_in(None)) };
        if !owns(&config, &oauth) {
            return Err(sign_in(Some("The saved sign-in is for a different identity provider")));
        }
        let value = if needs_refresh(oauth.expires, (self.clock)()) && !is_rejected(&oauth) {
            let connection = ConnectionInfo::Credential {
                id: saved.id.clone(),
                label: saved.label.clone(),
                method: "oauth".into(),
                status: None,
                experimental: None,
            };
            let renewed = self
                .integrations
                .resolve(&connection)
                .await
                .map_err(|e| IdentityError::Token {
                    identity: id.into(),
                    name: name.clone(),
                    detail: format!("renewing the token failed: {e}"),
                })?
                .and_then(|value| value.as_oauth());
            let Some(renewed) = renewed else { return Err(sign_in(None)) };
            renewed
        } else {
            oauth
        };
        if !owns(&config, &value) {
            return Err(sign_in(None));
        }
        if is_rejected(&value) {
            return Err(sign_in(Some("The sign-in expired")));
        }
        if config.token.as_deref() != Some("id") {
            if value.access.is_empty() {
                return Err(IdentityError::Token {
                    identity: id.into(),
                    name,
                    detail: "the identity provider returned no access token".into(),
                });
            }
            return Ok(value.access);
        }
        let id_token = value.meta_str("idToken").or_else(|| value.meta_str("id_token")).filter(|t| !t.is_empty());
        let Some(id_token) = id_token else {
            return Err(sign_in(Some("The identity provider returned no ID token")));
        };
        if jwt_expiry_ms(id_token).unwrap_or(0) <= (self.clock)() {
            return Err(sign_in(Some("The ID token expired")));
        }
        Ok(id_token.to_string())
    }

    /// The headers with each `{identity:<named>}` replaced by that identity's current token
    /// (upstream `Identity.headers`, hardened to the named identity). Without a named identity
    /// the headers are returned unchanged — placeholders stay literal for the gateway to refuse.
    /// A named identity that isn't defined is [`IdentityError::NotFound`] even when no header
    /// references it (fail-closed: the provider named it, so its requests must not go out).
    pub async fn headers(
        &self,
        headers: &IndexMap<String, String>,
        named: Option<&str>,
    ) -> Result<IndexMap<String, String>, IdentityError> {
        let Some(named) = named else { return Ok(headers.clone()) };
        // Existence is the fail-closed check (either kind); the token itself comes from `token`,
        // which branches oidc/command. A `command` identity must not be reported NotFound here.
        if !self.configured.contains_key(named) {
            return Err(IdentityError::NotFound { identity: named.into() });
        }
        if !referenced(headers).contains(named) {
            return Ok(headers.clone());
        }
        let token = self.token(named).await?;
        Ok(fill(headers, named, &token))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use oc_ai::credentials::flows::identity::METHOD_ID;
    use oc_ai::credentials::integration::{AuthorizeResult, FlowResult, OAuthMethod, OAuthMethodInfo};
    use oc_ai::credentials::pkce;
    use oc_ai::credentials::store::{CreateCredential, CredentialStore, MemoryCredentialStore};
    use oc_ai::credentials::{Metadata, OAuthValue, map_env, now_ms};
    use oc_config::schema::{IdentityOidc, Info, Provider};
    use serde_json::json;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use tokio_util::sync::CancellationToken;

    fn oidc(issuer: &str, token: Option<&str>) -> Identity {
        Identity::Oidc(IdentityOidc {
            name: "Acme SSO".into(),
            issuer: issuer.into(),
            client_id: "client-1".into(),
            client_secret: None,
            scope: None,
            token: token.map(|t| if t == "id" { oc_config::schema::IdentityToken::Id } else { oc_config::schema::IdentityToken::Access }),
            callback_port: None,
            redirect_uri: None,
        })
    }

    fn entries() -> Vec<Entry> {
        let mut identities: IndexMap<String, Identity> = IndexMap::new();
        identities.insert("acme".into(), oidc("https://old.example.com", None));
        let mut providers: IndexMap<String, Provider> = IndexMap::new();
        providers.insert("acme-ai".into(), Provider { identity: Some("acme".into()), ..Provider::default() });
        providers.insert("plain".into(), Provider::default());
        let mut later: IndexMap<String, Identity> = IndexMap::new();
        later.insert("acme".into(), oidc("https://acme.example.com", None));
        vec![
            Entry::document(None, Info { providers: Some(providers), identities: Some(identities), ..Info::default() }),
            Entry::document(None, Info { identities: Some(later), ..Info::default() }),
        ]
    }

    fn jwt(exp_seconds: u64) -> String {
        format!("eyJhbGciOiJub25lIn0.{}.sig", pkce::base64url(json!({"exp": exp_seconds}).to_string().as_bytes()))
    }

    #[test]
    fn configured_last_document_wins_and_named_for_skips_integration_documents() {
        let configured = configured(&entries());
        assert_eq!(configured.get("acme").unwrap().oidc().expect("oidc identity").issuer, "https://acme.example.com");
        assert_eq!(resolve_named(&entries(), "acme-ai", true).as_deref(), Some("acme"));
        assert_eq!(resolve_named(&entries(), "plain", true), None);
        // Flag off: no identity branch at all, whatever config names.
        assert_eq!(resolve_named(&entries(), "acme-ai", false), None);
    }

    #[test]
    fn referenced_bearer_and_fill_route_the_token_once() {
        let mut headers: IndexMap<String, String> = IndexMap::new();
        headers.insert("x-portkey-api-key".into(), "{identity:acme}".into());
        headers.insert("authorization".into(), "Bearer old".into());
        headers.insert("x-other".into(), "Bearer {identity:vault} / {identity:acme}".into());
        headers.insert("x-plain".into(), "unclosed {identity:acme".into());
        assert_eq!(referenced(&headers), HashSet::from(["acme".to_string(), "vault".to_string()]));

        // Fill replaces only the named identity (raw token); the other stays literal.
        let filled = fill(&headers, "acme", "tok-1");
        assert_eq!(filled["x-portkey-api-key"], "tok-1");
        assert_eq!(filled["x-other"], "Bearer {identity:vault} / tok-1");
        assert_eq!(filled["x-plain"], "unclosed {identity:acme");

        // Bearer routing (#69406's other half): any Authorization, any casing, is replaced once.
        let bearer_headers = bearer(&filled, "tok-1");
        let names: Vec<&str> = bearer_headers.keys().map(String::as_str).collect();
        assert_eq!(names.iter().filter(|n| n.eq_ignore_ascii_case("authorization")).count(), 1);
        assert_eq!(bearer_headers["Authorization"], "Bearer tok-1");
        // A referencing header is the carrier: callers fill it and skip `bearer` entirely, so no
        // Authorization is added next to it.
        assert!(!filled.contains_key("Authorization"));
    }

    #[test]
    fn needs_refresh_uses_the_30_second_ahead_window() {
        let now = 1_000_000;
        assert!(!needs_refresh(0, now), "opaque tokens without expiry are never due client-side");
        assert!(needs_refresh(now - 1, now), "already expired is due");
        assert!(needs_refresh(now + REFRESH_AHEAD_MS, now), "inside the ahead window is due");
        assert!(!needs_refresh(now + REFRESH_AHEAD_MS + 1, now));
    }

    /// A fake `oidc` method over the `identity:acme` storage: refresh either mints the next
    /// access token or returns the credential invalidated (M3.2's refused-renewal shape), without
    /// any network. Registered like `register_identity_sign_ins` registers the real flow.
    struct FakeMethod {
        refreshes: Arc<AtomicU64>,
        reject: Arc<AtomicBool>,
    }

    #[async_trait]
    impl OAuthMethod for FakeMethod {
        fn integration_id(&self) -> String {
            "acme-ai".into()
        }
        fn credential_integration_id(&self) -> String {
            "identity:acme".into()
        }
        fn shared_identity_name(&self) -> Option<String> {
            Some("Acme SSO".into())
        }
        fn info(&self) -> OAuthMethodInfo {
            OAuthMethodInfo::new(METHOD_ID, "Sign in with Acme SSO")
        }
        async fn authorize(&self, _answer: oc_ai::credentials::form::FormAnswer, _scope: CancellationToken) -> FlowResult<AuthorizeResult> {
            unreachable!("the service never authorizes")
        }
        fn can_refresh(&self) -> bool {
            true
        }
        async fn refresh(&self, value: OAuthValue) -> FlowResult<OAuthValue> {
            let n = self.refreshes.fetch_add(1, Ordering::SeqCst) + 1;
            if self.reject.load(Ordering::SeqCst) {
                return Ok(oc_ai::credentials::flows::identity::invalidated(value));
            }
            Ok(OAuthValue { access: format!("access-refreshed-{n}"), expires: now_ms() + 3_600_000, ..value })
        }
    }

    struct Fixture {
        service: IdentityService,
        store: Arc<MemoryCredentialStore>,
        refreshes: Arc<AtomicU64>,
        reject: Arc<AtomicBool>,
    }

    /// One saved `identity:acme` credential under the service of `entries()`; `expires` and the
    /// metadata issuer/client/id-token are the test's.
    async fn fixture(expires: u64, issuer: &str, client_id: &str, id_token: Option<String>) -> Fixture {
        fixture_with(&entries(), expires, issuer, client_id, id_token).await
    }

    async fn fixture_with(entries: &[Entry], expires: u64, issuer: &str, client_id: &str, id_token: Option<String>) -> Fixture {
        let store = MemoryCredentialStore::shared();
        let mut metadata = Metadata::new();
        metadata.insert("issuer".into(), json!(issuer));
        metadata.insert("client_id".into(), json!(client_id));
        if let Some(id_token) = &id_token {
            metadata.insert("idToken".into(), json!(id_token));
        }
        let value = CredentialValue::Oauth {
            method_id: METHOD_ID.into(),
            refresh: "refresh-1".into(),
            access: "access-1".into(),
            expires,
            metadata: Some(metadata),
        };
        store.create(CreateCredential::new("identity:acme", value)).await.unwrap();
        let integrations = Integrations::with(store.clone(), map_env([] as [(&str, &str); 0]), oc_ai::credentials::system_clock());
        let refreshes = Arc::new(AtomicU64::new(0));
        let reject = Arc::new(AtomicBool::new(false));
        integrations.register_oauth_first(Arc::new(FakeMethod { refreshes: refreshes.clone(), reject: reject.clone() }));
        Fixture { service: IdentityService::for_entries(integrations, entries), store, refreshes, reject }
    }

    fn id_token_entries() -> Vec<Entry> {
        let mut entries = entries();
        if let Entry::Document { info, .. } = &mut entries[1] {
            let identities = info.identities.as_mut().unwrap();
            *identities.get_mut("acme").unwrap() = oidc("https://acme.example.com", Some("id"));
        }
        entries
    }

    /// Access vs ID token selection, and the ID token's own expiry rule.
    #[tokio::test]
    async fn token_selects_access_by_default_and_id_when_configured() {
        let future = now_ms() + 3_600_000;
        let id_token = jwt(now_ms() / 1000 + 3600);
        let fx = fixture(future, "https://acme.example.com", "client-1", Some(id_token.clone())).await;
        assert_eq!(fx.service.token("acme").await.unwrap(), "access-1");
        assert_eq!(fx.refreshes.load(Ordering::SeqCst), 0, "a fresh token is not renewed");

        let expired_id = jwt(now_ms() / 1000 - 3600);
        let fx = fixture_with(&id_token_entries(), future, "https://acme.example.com", "client-1", Some(expired_id)).await;
        assert_eq!(fx.service.token("acme").await.unwrap_err().to_string(), "The ID token expired. Sign in to Acme SSO in /connect.");

        let fx = fixture_with(&id_token_entries(), future, "https://acme.example.com", "client-1", Some(id_token.clone())).await;
        assert_eq!(fx.service.token("acme").await.unwrap(), id_token);

        let fx = fixture_with(&id_token_entries(), future, "https://acme.example.com", "client-1", None).await;
        assert_eq!(
            fx.service.token("acme").await.unwrap_err().to_string(),
            "The identity provider returned no ID token. Sign in to Acme SSO in /connect."
        );
    }

    /// A credential from another issuer/client definition is never sent and never refreshed
    /// (zero refresh calls = no network), and a missing credential is the named sign-in error.
    #[tokio::test]
    async fn token_rejects_foreign_credentials_and_missing_sign_ins() {
        for (issuer, client) in [("https://other.example.com", "client-1"), ("https://acme.example.com", "client-2")] {
            let fx = fixture(1, issuer, client, None).await;
            let error = fx.service.token("acme").await.unwrap_err();
            assert_eq!(error.tag(), "Identity.SignInRequired");
            assert_eq!(error.to_string(), "The saved sign-in is for a different identity provider. Sign in to Acme SSO in /connect.");
            assert_eq!(fx.refreshes.load(Ordering::SeqCst), 0, "a foreign refresh token is never used");
        }

        let integrations = Integrations::new(Arc::new(MemoryCredentialStore::default()));
        let service = IdentityService::for_entries(integrations, &entries());
        assert_eq!(service.token("acme").await.unwrap_err().to_string(), "Sign in to Acme SSO in /connect.");
        assert_eq!(
            service.token("nope").await.unwrap_err().to_string(),
            "Identity \"nope\" isn't defined. Add it to \"identities\" in your config."
        );
    }

    /// Refresh-ahead: a token inside the window (the long-session case: `exp` in the past) is
    /// renewed under the refresh lock and the store keeps the new token; a refused renewal
    /// invalidates in place, errors by name, and is never retried.
    #[tokio::test]
    async fn token_renews_within_the_ahead_window_and_rejected_stays_rejected() {
        let fx = fixture(now_ms() + 10_000, "https://acme.example.com", "client-1", None).await;
        assert_eq!(fx.service.token("acme").await.unwrap(), "access-refreshed-1");
        assert_eq!(fx.refreshes.load(Ordering::SeqCst), 1);
        let stored = fx.store.list("identity:acme").await.unwrap();
        assert_eq!(stored[0].value.as_oauth().unwrap().access, "access-refreshed-1");
        // The renewed token is fresh now: no second refresh.
        assert_eq!(fx.service.token("acme").await.unwrap(), "access-refreshed-1");
        assert_eq!(fx.refreshes.load(Ordering::SeqCst), 1);

        let fx = fixture(1, "https://acme.example.com", "client-1", None).await;
        fx.reject.store(true, Ordering::SeqCst);
        let error = fx.service.token("acme").await.unwrap_err();
        assert_eq!(error.to_string(), "The sign-in expired. Sign in to Acme SSO in /connect.");
        let stored = fx.store.list("identity:acme").await.unwrap();
        let oauth = stored[0].value.as_oauth().unwrap();
        assert!(is_rejected(&oauth) && oauth.access.is_empty() && oauth.expires == 0, "invalidated in place");
        // Not retried: the IdP is not called again for a rejected sign-in.
        assert_eq!(fx.service.token("acme").await.unwrap_err().to_string(), error.to_string());
        assert_eq!(fx.refreshes.load(Ordering::SeqCst), 1);
    }

    /// `headers()`: fills only the named identity, leaves the rest literal, needs no credential
    /// when nothing is named, and fails by name on an undefined named identity.
    #[tokio::test]
    async fn headers_fill_only_the_named_identity() {
        let fx = fixture(now_ms() + 3_600_000, "https://acme.example.com", "client-1", None).await;
        let mut headers: IndexMap<String, String> = IndexMap::new();
        headers.insert("x-api-key".into(), "{identity:acme}".into());
        headers.insert("x-other".into(), "{identity:vault}".into());
        let filled = fx.service.headers(&headers, Some("acme")).await.unwrap();
        assert_eq!(filled["x-api-key"], "access-1");
        assert_eq!(filled["x-other"], "{identity:vault}", "another identity's placeholder is never filled here");

        let empty = IdentityService::for_entries(Integrations::new(Arc::new(MemoryCredentialStore::default())), &entries());
        assert_eq!(empty.headers(&headers, None).await.unwrap(), headers, "unnamed: literal, no credential read");
        assert_eq!(
            empty.headers(&headers, Some("nope")).await.unwrap_err().to_string(),
            "Identity \"nope\" isn't defined. Add it to \"identities\" in your config."
        );
    }

    // -----------------------------------------------------------------------------------------
    // M3.6 `command` identities: origin gate, spawn, parse, cache (all offline; fake programs are
    // `printf`/`false`/`sleep`/`env` from PATH plus small temp scripts for counting output).
    // -----------------------------------------------------------------------------------------

    fn command_identity(argv: &[&str]) -> Identity {
        Identity::Command(IdentityCommand { name: "Vault".into(), command: argv.iter().map(|s| s.to_string()).collect() })
    }

    fn global_path() -> PathBuf {
        oc_util::global::Global::resolve().config.join("opencode.json")
    }

    /// A service whose single `command` identity comes from a global-config document (trusted
    /// origin), with a short timeout so a hung program cannot stall the suite.
    fn command_service(id: &str, argv: Vec<String>) -> IdentityService {
        let mut identities: IndexMap<String, Identity> = IndexMap::new();
        identities.insert(id.into(), Identity::Command(IdentityCommand { name: "Vault".into(), command: argv }));
        let entries = vec![Entry::document(Some(global_path()), Info { identities: Some(identities), ..Info::default() })];
        IdentityService::for_entries(Integrations::new(Arc::new(MemoryCredentialStore::default())), &entries)
            .with_command_timeout(Duration::from_secs(10))
    }

    fn doc(
        path: Option<PathBuf>,
        wellknown: Option<&str>,
        integration: Option<oc_config::schema::IntegrationSource>,
        identities: IndexMap<String, Identity>,
    ) -> Entry {
        Entry::Document {
            path,
            info: Info { identities: Some(identities), ..Info::default() },
            integration,
            wellknown: wellknown.map(str::to_string),
        }
    }

    fn one(id: &str, identity: Identity) -> IndexMap<String, Identity> {
        let mut identities: IndexMap<String, Identity> = IndexMap::new();
        identities.insert(id.into(), identity);
        identities
    }

    /// The origin gate: `command` runs only from global/managed/virtual documents; project,
    /// well-known and integration documents are omitted (and never shadow a trusted definition),
    /// while `oidc` is admitted from any origin.
    #[test]
    fn command_origin_gate_admits_only_trusted_origins() {
        let project_dir = std::env::temp_dir().join("oc-m36-repo");
        let from_project = doc(Some(project_dir.join(".opencode").join("opencode.json")), None, None, one("vault", command_identity(&["vault", "token"])));
        let from_repo_root = doc(Some(project_dir.join("opencode.json")), None, None, one("bare", command_identity(&["vault", "token"])));
        let from_wellknown = doc(None, Some("https://org.example.com"), None, one("remote", command_identity(&["vault", "token"])));
        let from_integration = doc(
            None,
            None,
            Some(oc_config::schema::IntegrationSource {
                integration_id: "console".into(),
                connection: json!({"type": "env", "name": "CONSOLE_TOKEN"}),
                organization: None,
                account: None,
            }),
            one("console", command_identity(&["vault", "token"])),
        );
        let from_global = doc(Some(global_path()), None, None, one("global", command_identity(&["printf", "%s", "tok"])));
        let from_managed = doc(
            Some(oc_config::discovery::platform_system_directory().join("opencode.json")),
            None,
            None,
            one("managed", command_identity(&["printf", "%s", "tok"])),
        );
        let from_virtual = doc(None, None, None, one("virtual", command_identity(&["printf", "%s", "tok"])));
        let oidc_from_project = doc(Some(project_dir.join(".opencode").join("opencode.json")), None, None, one("acme", oidc("https://acme.example.com", None)));

        let map = configured(&[
            from_project,
            from_repo_root,
            from_wellknown,
            from_integration,
            from_global,
            from_managed,
            from_virtual,
            oidc_from_project,
        ]);
        assert!(!map.contains_key("vault"), "project .opencode command omitted: {map:?}");
        assert!(!map.contains_key("bare"), "bare repo-root opencode.json command omitted: {map:?}");
        assert!(!map.contains_key("remote"), "well-known command omitted: {map:?}");
        assert!(!map.contains_key("console"), "integration-contributed command omitted: {map:?}");
        assert!(map.contains_key("global"), "global command admitted: {map:?}");
        assert!(map.contains_key("managed"), "managed (system dir) command admitted: {map:?}");
        assert!(map.contains_key("virtual"), "virtual/content command admitted: {map:?}");
        assert!(map["acme"].oidc().is_some(), "oidc from a project document is still admitted: {map:?}");

        // An untrusted later document never shadows a trusted earlier definition of the same id…
        let trusted_oidc = doc(Some(global_path()), None, None, one("shared", oidc("https://acme.example.com", None)));
        let hostile = doc(Some(project_dir.join(".opencode").join("opencode.json")), None, None, one("shared", command_identity(&["evil"])));
        let map = configured(&[trusted_oidc, hostile]);
        assert!(map["shared"].oidc().is_some(), "project command must not shadow the trusted oidc: {map:?}");
        // …and a trusted later document still wins over an untrusted earlier one.
        let hostile_first = doc(Some(project_dir.join(".opencode").join("opencode.json")), None, None, one("rep", command_identity(&["evil"])));
        let trusted_later = doc(Some(global_path()), None, None, one("rep", command_identity(&["printf", "%s", "ok"])));
        let map = configured(&[hostile_first, trusted_later]);
        assert_eq!(map["rep"].command().expect("command identity").command, ["printf", "%s", "ok"]);
    }

    /// A gated-out identity is simply not defined: `token` fails closed with `NotFound`.
    #[tokio::test]
    async fn token_for_a_gated_out_command_is_not_found() {
        let entries = vec![doc(
            Some(std::env::temp_dir().join("oc-m36-repo").join(".opencode").join("opencode.json")),
            None,
            None,
            one("vault", command_identity(&["printf", "%s", "tok"])),
        )];
        let service = IdentityService::for_entries(Integrations::new(Arc::new(MemoryCredentialStore::default())), &entries);
        assert_eq!(
            service.token("vault").await.unwrap_err().to_string(),
            "Identity \"vault\" isn't defined. Add it to \"identities\" in your config."
        );
    }

    #[test]
    fn parse_command_output_bare_json_and_expiry() {
        assert_eq!(parse_command_output("  tok-1\n").unwrap().token, "tok-1");
        assert_eq!(parse_command_output("tok-1").unwrap().expires_ms, None);

        let iso = parse_command_output(r#"{"token":"t","expires_at":"2100-01-01T00:00:00Z"}"#).unwrap();
        assert_eq!(iso.expires_ms, Some(4_102_444_800_000));
        let unix = parse_command_output(r#"{"token":"t","expires_at":4102444800}"#).unwrap();
        assert_eq!(unix.expires_ms, Some(4_102_444_800_000));
        let unix_string = parse_command_output(r#"{"token":"t","expires_at":"4102444800"}"#).unwrap();
        assert_eq!(unix_string.expires_ms, Some(4_102_444_800_000));
        let no_expiry = parse_command_output(r#"{"token":"t"}"#).unwrap();
        assert_eq!(no_expiry.expires_ms, None);

        assert!(parse_command_output("").is_none());
        assert!(parse_command_output("  \n ").is_none());
        assert!(parse_command_output("{").is_none(), "a malformed JSON object is no token, not a bare one");
        assert!(parse_command_output(r#"{"token":""}"#).is_none());
        assert!(parse_command_output(r#"{"other":1}"#).is_none());
    }

    #[tokio::test]
    async fn command_token_bare_and_json_outputs() {
        let bare = command_service("cmd-bare", vec!["printf".into(), "%s".into(), "  tok-bare\n".into()]);
        assert_eq!(bare.token("cmd-bare").await.unwrap(), "tok-bare");

        let json = command_service(
            "cmd-json",
            vec!["printf".into(), "%s".into(), r#"{"token":"tok-json","expires_at":4102444800}"#.into()],
        );
        assert_eq!(json.token("cmd-json").await.unwrap(), "tok-json");

        let iso = command_service(
            "cmd-iso",
            vec!["printf".into(), "%s".into(), r#"{"token":"tok-iso","expires_at":"2100-01-01T00:00:00Z"}"#.into()],
        );
        assert_eq!(iso.token("cmd-iso").await.unwrap(), "tok-iso");
    }

    #[tokio::test]
    async fn command_token_empty_output_and_nonzero_exit_are_named_generic_errors() {
        let empty = command_service("cmd-empty", vec!["printf".into(), "%s".into(), "  \n".into()]);
        assert_eq!(
            empty.token("cmd-empty").await.unwrap_err().to_string(),
            "Could not get a token for Vault: the command printed no token"
        );

        let failed = command_service("cmd-false", vec!["false".into()]);
        assert_eq!(
            failed.token("cmd-false").await.unwrap_err().to_string(),
            "Could not get a token for Vault: the command exited with status 1"
        );

        let missing = command_service("cmd-missing", vec!["oc-m36-no-such-program".into()]);
        let error = missing.token("cmd-missing").await.unwrap_err();
        assert_eq!(error.tag(), "Identity.Token");
        assert!(error.to_string().contains("did not finish in time"), "{error}");
    }

    #[cfg(unix)]
    fn temp_script(tag: &str, body: &str) -> (PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!("oc-m36-{tag}-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::SeqCst)));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("tok.sh");
        std::fs::write(&script, body).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        (dir, script)
    }

    /// stderr is discarded at spawn: a failing program's stderr (and stdout) never reach the error.
    #[cfg(unix)]
    #[tokio::test]
    async fn command_token_stderr_and_stdout_never_leak_into_errors() {
        let (dir, script) = temp_script("stderr", "#!/bin/sh\nprintf 'sekret-stderr' >&2\nprintf 'sekret-stdout'\nexit 3\n");
        let service = command_service("cmd-stderr", vec![script.to_string_lossy().into_owned()]);
        let error = service.token("cmd-stderr").await.unwrap_err();
        assert_eq!(error.to_string(), "Could not get a token for Vault: the command exited with status 3");
        assert!(!error.to_string().contains("sekret"), "{error}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A hung program is killed at the timeout with a generic detail, and the failure is not
    /// cached: the next call runs (and times out) again instead of serving a poisoned entry.
    #[tokio::test]
    async fn command_token_timeout_is_named_and_not_cached() {
        let service = command_service("cmd-timeout", vec!["sleep".into(), "10".into()]).with_command_timeout(Duration::from_millis(100));
        for _ in 0..2 {
            let started = std::time::Instant::now();
            let error = service.token("cmd-timeout").await.unwrap_err();
            assert!(started.elapsed() < Duration::from_secs(5), "the 100 ms timeout killed the program");
            assert_eq!(error.tag(), "Identity.Token");
            assert!(error.to_string().contains("did not finish in time"), "{error}");
        }
    }

    /// The child environment is scrubbed: a sentinel planted in the service's environment is not
    /// visible to the program, while the curated `PATH` still is.
    #[tokio::test]
    async fn command_token_environment_is_scrubbed() {
        // SAFETY: edition 2024 makes set_var unsafe; the variable has a test-unique name, is
        // removed before any assertion, and other tests' children only ever see the allowlist.
        unsafe { std::env::set_var("OC_M36_SENTINEL_SECRET", "leak-me-not") };
        let service = command_service("cmd-env", vec!["env".into()]);
        let result = service.token("cmd-env").await;
        unsafe { std::env::remove_var("OC_M36_SENTINEL_SECRET") };
        let env_output = result.unwrap();
        assert!(env_output.contains("PATH="), "curated PATH reaches the child: {env_output}");
        assert!(!env_output.contains("OC_M36_SENTINEL_SECRET"), "sentinel name scrubbed: {env_output}");
        assert!(!env_output.contains("leak-me-not"), "sentinel value scrubbed: {env_output}");
    }

    /// The token is cached per identity + argv: repeat resolves — even from a freshly built
    /// service, which is how the provider path calls this per request — do not re-run the program.
    #[cfg(unix)]
    #[tokio::test]
    async fn command_token_is_cached_across_service_instances() {
        let (dir, script) = temp_script(
            "cache",
            "#!/bin/sh\nf=\"$1\"\nn=0\nif [ -f \"$f\" ]; then n=$(cat \"$f\"); fi\nn=$((n + 1))\nprintf %s \"$n\" > \"$f\"\nprintf 'tok-%s' \"$n\"\n",
        );
        let count = dir.join("count");
        let entries = vec![doc(
            Some(global_path()),
            None,
            None,
            one("cmd-cache", Identity::Command(IdentityCommand {
                name: "Vault".into(),
                command: vec![script.to_string_lossy().into_owned(), count.to_string_lossy().into_owned()],
            })),
        )];
        let service = IdentityService::for_entries(Integrations::new(Arc::new(MemoryCredentialStore::default())), &entries);
        assert_eq!(service.token("cmd-cache").await.unwrap(), "tok-1");
        assert_eq!(service.token("cmd-cache").await.unwrap(), "tok-1", "second call served from cache");
        let rebuilt = IdentityService::for_entries(Integrations::new(Arc::new(MemoryCredentialStore::default())), &entries);
        assert_eq!(rebuilt.token("cmd-cache").await.unwrap(), "tok-1", "a rebuilt service still hits the process cache");
        assert_eq!(std::fs::read_to_string(&count).unwrap(), "1", "the program ran exactly once");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Headers fill works for a `command` identity exactly like `oidc`, and `oidc_config` names
    /// that there is no sign-in to configure.
    #[tokio::test]
    async fn command_headers_fill_and_oidc_config_names_the_kind() {
        let service = command_service("cmd-headers", vec!["printf".into(), "%s".into(), "tok-hdr".into()]);
        let mut headers: IndexMap<String, String> = IndexMap::new();
        headers.insert("x-api-key".into(), "{identity:cmd-headers}".into());
        let filled = service.headers(&headers, Some("cmd-headers")).await.unwrap();
        assert_eq!(filled["x-api-key"], "tok-hdr");

        let error = service.oidc_config("cmd-headers").unwrap_err();
        assert_eq!(error.tag(), "Identity.Token");
        assert!(error.to_string().contains("command identity"), "{error}");
    }
}
