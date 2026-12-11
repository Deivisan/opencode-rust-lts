//! MCP integration (`core/src/mcp/index.ts`, `config/plugin/mcp.ts`): one manager per location,
//! credentials in the `credential` table, tools exposed through the tool registry.

use std::sync::{Arc, Weak};

use async_trait::async_trait;
use serde_json::Value;

use futures::future::BoxFuture;
use oc_mcp::manager::{ManagerOptions, McpManager};
use oc_mcp::oauth::{IdentityTokens, McpCredentialStore, StoredCredential};
use oc_mcp::types::ClientInfo;
use parking_lot::Mutex;
use std::collections::HashMap;
use tokio_util::sync::CancellationToken;

use crate::form::{Forms, State};

use crate::location::Location;

/// MCP OAuth credentials over core's credential store (`Credential.Service`), so a login an MCP connection drops
/// publishes `credential.updated`/`credential.switched` like any other removal, plus the `<state>/locks` directory
/// its `credential-refresh:<id>` locks live in.
pub struct McpCreds(pub Arc<dyn oc_ai::credentials::store::CredentialStore>, pub Option<std::path::PathBuf>);

fn stored(credential: oc_ai::credentials::Credential) -> StoredCredential {
    StoredCredential {
        id: credential.id,
        integration_id: credential.integration_id,
        label: credential.label,
        value: serde_json::to_value(&credential.value).unwrap_or(Value::Null),
    }
}

#[async_trait]
impl McpCredentialStore for McpCreds {
    async fn list(&self, integration_id: &str) -> anyhow::Result<Vec<StoredCredential>> {
        Ok(self.0.list(integration_id).await?.into_iter().map(stored).collect())
    }
    async fn get(&self, id: &str) -> anyhow::Result<Option<StoredCredential>> {
        Ok(self.0.get(id).await?.map(stored))
    }
    async fn create(&self, integration_id: &str, label: &str, value: Value) -> anyhow::Result<String> {
        let mut input = oc_ai::credentials::store::CreateCredential::new(integration_id, serde_json::from_value(value)?);
        input.label = Some(label.to_string());
        Ok(self.0.create(input).await?.id)
    }
    async fn update(&self, id: &str, value: Value) -> anyhow::Result<()> {
        let update = oc_ai::credentials::store::CredentialUpdate { label: None, value: Some(serde_json::from_value(value)?) };
        self.0.update(id, update).await
    }
    async fn remove(&self, id: &str) -> anyhow::Result<()> {
        self.0.remove(id).await
    }
    fn lock_root(&self) -> Option<std::path::PathBuf> {
        self.1.clone()
    }
}

/// Config `mcp` sections from every document, in order.
pub fn sections(location: &Location) -> Vec<oc_mcp::config::McpSection> {
    location
        .entries
        .iter()
        .filter_map(|e| match e {
            oc_config::schema::Entry::Document { info, .. } => info.mcp.as_ref(),
            _ => None,
        })
        .filter_map(|m| serde_json::to_value(m).ok().and_then(|v| serde_json::from_value(v).ok()))
        .collect()
}

/// The location's MCP servers: configuration (`opencode.config.mcp`, a `pre` plugin), then plugin
/// transforms.
pub async fn servers(plugins: &crate::plugins::Plugins, location: &Location) -> indexmap::IndexMap<String, oc_mcp::config::ServerConfig> {
    let s = sections(location);
    plugins.mcp_servers(location, oc_mcp::config::merge_documents(s.iter())).await
}

/// Saved MCP listings in the database's `kv` table (`McpResilience` over `KV.Service`). A failed read or write only
/// loses the saved listing, so it is logged and ignored.
pub struct McpSaved(pub oc_storage::db::Database);

impl oc_mcp::resilience::SavedStore for McpSaved {
    fn get(&self, key: &str) -> Option<Value> {
        self.0.kv_get(key).inspect_err(|error| tracing::warn!(%error, "mcp saved tools read failed")).ok().flatten()
    }

    fn set(&self, key: &str, value: &Value) {
        if let Err(error) = self.0.kv_set(key, value) {
            tracing::warn!(%error, "mcp saved tools write failed");
        }
    }

    fn remove(&self, key: &str) {
        if let Err(error) = self.0.kv_remove(key) {
            tracing::warn!(%error, "mcp saved tools removal failed");
        }
    }

    fn prune(&self, scanned_at_ms: i64, before_ms: i64) {
        if let Err(error) = self.0.kv_prune(oc_mcp::resilience::SAVED_PREFIX, scanned_at_ms, before_ms) {
            tracing::warn!(%error, "mcp saved tools prune failed");
        }
    }
}

/// The `oc-mcp` boundary for the identity service (M3.4): `oc-mcp` cannot depend on `oc-core`, so
/// core injects this adapter wherever a remote server names an `identity`. Tokens come fresh from
/// [`crate::identity::IdentityService::token`] on every request (renewed under the credential lock
/// there); an error surfaces as its message — `Sign in to <name> in /connect.` for
/// `SignInRequired`, which is how the transport tells needs-auth from a plain failure.
pub struct IdentityTokensAdapter {
    service: Arc<crate::identity::IdentityService>,
    names: HashMap<String, String>,
}

impl IdentityTokensAdapter {
    pub fn new(service: Arc<crate::identity::IdentityService>, names: HashMap<String, String>) -> Self {
        Self { service, names }
    }

    /// The adapter over the identities of `entries`, with the integrations registry that holds the
    /// `identity:<id>` credentials (`None` is the caller's flag-off case, not this constructor's).
    pub fn for_entries(
        integrations: Arc<oc_ai::credentials::integration::Integrations>,
        entries: &[oc_config::schema::Entry],
    ) -> Self {
        let names = crate::identity::configured(entries)
            .iter()
            .map(|(id, identity)| (id.clone(), identity.name().to_string()))
            .collect();
        Self::new(Arc::new(crate::identity::IdentityService::for_entries(integrations, entries)), names)
    }
}

impl IdentityTokens for IdentityTokensAdapter {
    fn token<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move { self.service.token(id).await.map_err(|error| error.to_string()) })
    }

    fn name(&self, id: &str) -> Option<String> {
        self.names
            .get(id)
            .cloned()
            .or_else(|| self.service.get(id).map(|identity| identity.name().to_string()))
    }
}

/// The location's MCP manager. `sink` receives its events from the first one on (the startup statuses
/// included), before the servers are set.
#[allow(clippy::too_many_arguments)]
pub async fn manager(
    credentials: Arc<dyn oc_ai::credentials::store::CredentialStore>,
    integrations: Arc<oc_ai::credentials::integration::Integrations>,
    locks: std::path::PathBuf,
    forms: &Forms,
    location: &Location,
    version: &str,
    plugins: &crate::plugins::Plugins,
    pool: &oc_mcp::McpPool,
    saved: Option<Arc<dyn oc_mcp::resilience::SavedStore>>,
    skills: bool,
    apps: bool,
    sink: oc_mcp::manager::EventSink,
) -> Arc<McpManager> {
    // M3.4: while the `identities` flag is on at this location, servers that name an identity get
    // their token from the identity service; with the flag off the source is `None` and `identity`
    // is ignored completely (2.4.6 behaviour). The source is fixed for the manager's life: a flag
    // flip on config reload does not swap it (the location's manager is recreated on close).
    let identities_enabled = oc_config::flag::enabled(&location.entries, "identities");
    let identity: Option<Arc<dyn IdentityTokens>> = identities_enabled.then(|| {
        Arc::new(IdentityTokensAdapter::for_entries(integrations.clone(), &location.entries))
            as Arc<dyn IdentityTokens>
    });
    let manager = Arc::new(McpManager::new(ManagerOptions {
        skills,
        apps,
        pool: Some(pool.clone()),
        saved,
        workspace_id: None,
        directory: location.directory.clone(),
        client_info: ClientInfo { name: "opencode".into(), version: version.into() },
        credentials: Some(Arc::new(McpCreds(credentials, Some(locks)))),
        identity,
        elicitation: Some(Arc::new(Elicitation::new(
            forms.clone(),
            Some(oc_schema::types::LocationRef { directory: location.key.clone(), workspace_id: None }),
        ))),
    }));
    manager.on_event(sink);
    manager.set_servers(servers(plugins, location).await).await;
    // Offer each identity server's shared sign-in (and every other server's own OAuth) on its
    // `mcp_<hash>` integration now that the servers are listed; the backend's later
    // `register_integrations` preserves the identity method. Done after `set_servers` because
    // registration reads the listed servers — a first connect that must renew a token can still
    // race this, but a fresh token never needs the registered flow.
    register_integrations_with_identities(
        &integrations,
        &manager,
        &location.entries,
        identities_enabled,
        oc_ai::credentials::http::FlowContext::new(oc_ai::credentials::user_agent(
            oc_util::version::CHANNEL,
            version,
            "opencode",
        )),
        oc_ai::credentials::process_env(),
    );
    manager
}

/// The OAuth login method of a remote MCP server (`register` in `core/src/mcp/index.ts`): the
/// integration's `oauth` method runs the server's MCP OAuth flow. The manager is held weakly: the
/// manager's identity adapter holds the integrations registry (M3.4), so a strong back-reference
/// from a registered method would cycle manager ↔ registry and leak a closed location's manager.
struct McpOAuthMethod {
    integration_id: String,
    name: String,
    manager: Weak<McpManager>,
}

#[async_trait]
impl oc_ai::credentials::integration::OAuthMethod for McpOAuthMethod {
    fn integration_id(&self) -> String {
        self.integration_id.clone()
    }

    fn info(&self) -> oc_ai::credentials::integration::OAuthMethodInfo {
        oc_ai::credentials::integration::OAuthMethodInfo::new(&self.integration_id, &self.name)
    }

    async fn authorize(
        &self,
        _answer: oc_ai::credentials::form::FormAnswer,
        scope: CancellationToken,
    ) -> oc_ai::credentials::integration::FlowResult<oc_ai::credentials::integration::AuthorizeResult> {
        use oc_ai::credentials::integration::{AuthorizeResult, FlowError};
        let Some(manager) = self.manager.upgrade() else {
            return Err(FlowError::new(format!("MCP server \"{}\" is gone", self.name)));
        };
        let handle = manager.auth_start(&self.name).await.map_err(|e| FlowError::new(e.to_string()))?;
        // The callback server stops with the attempt's scope.
        let cancel = handle.canceller();
        tokio::spawn(async move {
            tokio::select! {
                _ = scope.cancelled() => cancel.cancel(),
                _ = cancel.cancelled() => {}
            }
        });
        let (url, instructions) = (handle.url.clone(), handle.instructions.clone());
        let submitter = handle.submitter();
        let submit: oc_ai::credentials::integration::SubmitFn = Arc::new(move |pasted: String| {
            let result = submitter.submit(&pasted);
            Box::pin(async move { result })
        });
        Ok(AuthorizeResult::auto(url, instructions, async move {
            let value = handle.wait().await.map_err(FlowError::new)?;
            let text = |k: &str| value.get(k).and_then(Value::as_str).unwrap_or("").to_string();
            Ok(oc_ai::credentials::OAuthValue {
                method_id: text("methodID"),
                refresh: text("refresh"),
                access: text("access"),
                expires: value.get("expires").and_then(Value::as_u64).unwrap_or(0),
                metadata: value.get("metadata").and_then(Value::as_object).cloned(),
            })
        })
        .with_submit(submit))
    }
}

/// Registers every remote OAuth-capable server of `manager` as an integration (`mcp_<hash>`, named
/// after the server, `metadata.source: "mcp"`, one `oauth` method labelled with the server name),
/// and drops MCP integrations whose server is gone. Unchanged registrations are left alone.
///
/// This entry point knows nothing about identities (its caller, the backend's
/// `integrations_ready`, has no location entries at hand): a shared identity sign-in already
/// registered on a server by [`register_integrations_with_identities`] (from `manager(...)`) is
/// preserved — never duplicated with the server's own `oauth` method, never removed here.
pub fn register_integrations(integrations: &oc_ai::credentials::integration::Integrations, manager: &Arc<McpManager>) {
    register_integrations_inner(integrations, manager, None, false, None, None);
}

/// [`register_integrations`] with the location's identities (M3.4): a server that names an `oidc`
/// identity while the `identities` flag (`enabled`) is on offers only the shared sign-in — an
/// [`IdentityOidcFlow`](oc_ai::credentials::flows::identity::IdentityOidcFlow) registered **first**
/// on the server's `mcp_<hash>` integration, persisting once under `identity:<id>` (the same flow
/// providers naming the identity offer, sharing the one credential) — and its own `oauth` method
/// is removed, not duplicated. With the flag off the identity method is removed and the server's
/// own `oauth` method is offered again. A server naming an identity the config does not define
/// offers nothing (fail-closed: no token is ever resolved for it, and no other sign-in is offered
/// in its place).
pub fn register_integrations_with_identities(
    integrations: &oc_ai::credentials::integration::Integrations,
    manager: &Arc<McpManager>,
    entries: &[oc_config::schema::Entry],
    enabled: bool,
    ctx: oc_ai::credentials::http::FlowContext,
    env: oc_ai::credentials::EnvSource,
) {
    let configured = crate::identity::configured(entries);
    register_integrations_inner(integrations, manager, Some(&configured), enabled, Some(ctx), Some(env));
}

fn register_integrations_inner(
    integrations: &oc_ai::credentials::integration::Integrations,
    manager: &Arc<McpManager>,
    configured: Option<&indexmap::IndexMap<String, oc_config::schema::Identity>>,
    enabled: bool,
    ctx: Option<oc_ai::credentials::http::FlowContext>,
    env: Option<oc_ai::credentials::EnvSource>,
) {
    use oc_ai::credentials::flows::identity::METHOD_ID as IDENTITY_METHOD_ID;
    use oc_ai::credentials::integration::Method;
    let is_mcp = |metadata: &Option<oc_ai::credentials::Metadata>| metadata.as_ref().and_then(|m| m.get("source")).and_then(Value::as_str) == Some("mcp");
    let servers: Vec<(String, String)> = manager.servers().into_iter().filter_map(|s| s.integration_id.map(|id| (id, s.name))).collect();
    let identity_of: HashMap<String, String> =
        manager.identity_servers().into_iter().map(|s| (s.name, s.identity)).collect();
    let refs = integrations.refs();
    for r in refs.iter().filter(|r| is_mcp(&r.metadata)) {
        if !servers.iter().any(|(id, _)| *id == r.id) {
            integrations.remove(&r.id);
        }
    }
    // Servers whose manager lists no integration for them (e.g. identity with `oauth: false`):
    // their `mcp_<hash>` is still computable, so an identity sign-in can be offered on it.
    let mut servers = servers;
    for server in manager.identity_servers() {
        if !servers.iter().any(|(id, _)| *id == server.integration_id) {
            servers.push((server.integration_id, server.name));
        }
    }
    for (id, name) in servers {
        let methods = integrations.methods(&id);
        let has = |method_id: &str| methods.iter().any(|m| matches!(m, Method::Oauth { id: mid, .. } if mid == method_id));
        let ref_ok = refs.iter().any(|r| r.id == id && r.name == name && is_mcp(&r.metadata));
        let own_oauth = || Method::Oauth { id: id.clone(), label: name.clone(), form: None };
        let identity_method = || Method::Oauth { id: IDENTITY_METHOD_ID.into(), label: String::new(), form: None };

        // The shared sign-in this server gets, when identities are known, on, and defined here as
        // `oidc`. A `command` identity (M3.6) needs no sign-in: it falls through to the
        // undefined-identity branch below, which offers nothing while the identity token source
        // (the command) does the work.
        let sign_in = match (configured, enabled, identity_of.get(&name)) {
            (Some(configured), true, Some(identity_id)) => configured.get(identity_id).and_then(|identity| {
                identity.oidc().map(|oidc| {
                    (
                        identity_id.clone(),
                        oc_ai::credentials::flows::identity::IdentityOidcConfig {
                            name: oidc.name.clone(),
                            issuer: oidc.issuer.clone(),
                            client_id: oidc.client_id.clone(),
                            client_secret: oidc.client_secret.clone(),
                            scope: oidc.scope.clone(),
                            token: oidc.token.map(|t| t.as_str().to_string()),
                            callback_port: oidc.callback_port,
                            redirect_uri: oidc.redirect_uri.clone(),
                        },
                    )
                })
            }),
            _ => None,
        };

        if let Some((identity_id, config)) = &sign_in {
            let label = format!("Sign in with {}", config.name);
            let registered = ref_ok
                && !has(&id)
                && methods.iter().any(|m| matches!(m, Method::Oauth { id: mid, label: l, .. } if mid == IDENTITY_METHOD_ID && *l == label));
            if registered {
                continue;
            }
            integrations.update(&id, |r| {
                r.name = name.clone();
                r.metadata = Some(serde_json::Map::from_iter([("source".to_string(), Value::String("mcp".into()))]));
            });
            // The server's own OAuth method must not coexist with (or duplicate) the shared one.
            if has(&id) {
                integrations.remove_method(&id, &own_oauth());
            }
            integrations.register_oauth_first(Arc::new(oc_ai::credentials::flows::identity::IdentityOidcFlow::new(
                ctx.clone().expect("identity registration carries a flow context"),
                env.clone().expect("identity registration carries an env source"),
                config.clone(),
                identity_id.clone(),
                id.clone(),
            )));
            continue;
        }

        // No (defined) identity in play. An identity the flag covers but the config does not define
        // offers nothing when identities are known; the flag-off and unknown-identities paths fall
        // through to the server's own OAuth below.
        let undefined_identity =
            configured.is_some() && enabled && identity_of.contains_key(&name) && sign_in.is_none();
        if undefined_identity {
            if has(IDENTITY_METHOD_ID) {
                integrations.remove_method(&id, &identity_method());
            }
            if has(&id) {
                integrations.remove_method(&id, &own_oauth());
            }
            continue;
        }

        // Preserve a shared sign-in registered elsewhere (the no-identities entry point above).
        if configured.is_none() && has(IDENTITY_METHOD_ID) {
            continue;
        }
        let registered = ref_ok && methods.iter().any(|m| matches!(m, Method::Oauth { id: mid, label, .. } if *mid == id && *label == name));
        if registered && !has(IDENTITY_METHOD_ID) {
            continue;
        }
        integrations.update(&id, |r| {
            r.name = name.clone();
            r.metadata = Some(serde_json::Map::from_iter([("source".to_string(), Value::String("mcp".into()))]));
        });
        if has(IDENTITY_METHOD_ID) {
            integrations.remove_method(&id, &identity_method());
        }
        integrations.register_oauth(Arc::new(McpOAuthMethod { integration_id: id, name, manager: Arc::downgrade(manager) }));
    }
}

/// Sentinel owner session of MCP elicitation forms.
pub const GLOBAL_ELICITATION_SESSION_ID: &str = "global";
pub const URL_ELICITATION_FIELD_KEY: &str = "elicitation";

/// `elicitation/create` → Forms (`core/src/mcp/index.ts` `elicitation`).
pub struct Elicitation {
    forms: Forms,
    /// The server's Location: elicitation forms are published in it. Clients drop unlocated
    /// `form.created` events, and the elicitation then hangs (889abb465).
    location: Option<oc_schema::types::LocationRef>,
    /// `server\0elicitationId` → form id (legacy URL-mode completion).
    urls: Arc<Mutex<HashMap<String, String>>>,
}

impl Elicitation {
    pub fn new(forms: Forms, location: Option<oc_schema::types::LocationRef>) -> Self {
        Elicitation { forms, location, urls: Arc::default() }
    }

    async fn ask(&self, input: Value, cancel: CancellationToken) -> Result<State, String> {
        tokio::select! {
            state = self.forms.ask_at(&input, self.location.clone()) => state.map_err(|e| e.to_string()),
            _ = cancel.cancelled() => Ok(State::Cancelled(None)),
        }
    }
}

#[async_trait]
impl oc_mcp::ElicitationHandler for Elicitation {
    async fn create(&self, server: &str, params: Value, cancel: CancellationToken) -> Result<Value, String> {
        let title = format!("{server} is requesting input");
        let message = params.get("message").cloned().unwrap_or(Value::Null);
        if params.get("mode").and_then(Value::as_str) == Some("url") {
            let id = oc_schema::id::form();
            // Legacy only: newer protocol versions have no elicitationId and no completion notification.
            let elicitation_id = params.get("elicitationId").and_then(Value::as_str).map(str::to_string);
            let key = elicitation_id.as_ref().map(|e| format!("{server}\u{0}{e}"));
            if let Some(key) = &key {
                self.urls.lock().insert(key.clone(), id.clone());
            }
            let mut metadata = serde_json::json!({"kind": "mcp-elicitation", "server": server});
            if let Some(e) = &elicitation_id {
                metadata["elicitationID"] = serde_json::json!(e);
            }
            metadata["message"] = message;
            let input = serde_json::json!({
                "id": id,
                "sessionID": GLOBAL_ELICITATION_SESSION_ID,
                "title": title,
                "metadata": metadata,
                "fields": [{"key": URL_ELICITATION_FIELD_KEY, "type": "external", "url": params.get("url").cloned().unwrap_or(Value::Null)}],
            });
            let state = self.ask(input, cancel).await;
            if let Some(key) = &key {
                self.urls.lock().remove(key);
            }
            let action = if matches!(state?, State::Answered(_)) { "accept" } else { "cancel" };
            return Ok(serde_json::json!({"action": action}));
        }
        let schema = params.get("requestedSchema").cloned().unwrap_or(Value::Null);
        let required: Vec<&str> =
            schema.get("required").and_then(Value::as_array).map(|r| r.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
        let fields: Vec<Value> = schema
            .get("properties")
            .and_then(Value::as_object)
            .map(|p| p.iter().map(|(k, v)| elicitation_field(k, v, required.contains(&k.as_str()))).collect())
            .unwrap_or_default();
        if fields.is_empty() {
            return Ok(serde_json::json!({"action": "accept", "content": {}}));
        }
        let input = serde_json::json!({
            "sessionID": GLOBAL_ELICITATION_SESSION_ID,
            "title": title,
            "metadata": {"kind": "mcp-elicitation", "server": server, "message": message},
            "fields": fields,
        });
        match self.ask(input, cancel).await? {
            State::Answered(answer) => Ok(serde_json::json!({"action": "accept", "content": answer})),
            _ => Ok(serde_json::json!({"action": "cancel"})),
        }
    }

    async fn complete(&self, server: &str, elicitation_id: &str) {
        let id = self.urls.lock().get(&format!("{server}\u{0}{elicitation_id}")).cloned();
        if let Some(id) = id {
            let mut answer = serde_json::Map::new();
            answer.insert(URL_ELICITATION_FIELD_KEY.into(), Value::Bool(true));
            let _ = self.forms.reply(&id, answer);
        }
    }
}

/// `toElicitationField`: one requested-schema property → Form field. `None`-valued keys are omitted.
pub fn elicitation_field(key: &str, property: &Value, required: bool) -> Value {
    static MACHINE_TITLE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)^(boolean|string|number|integer|array|object)(\s+with\b.*|\s+in\b.*)?$").unwrap()
    });
    let description = property.get("description").and_then(Value::as_str);
    let title = match property.get("title").and_then(Value::as_str) {
        Some(t) if !t.is_empty() && !MACHINE_TITLE.is_match(t.trim()) => t.to_string(),
        _ => description.unwrap_or(key).to_string(),
    };
    let mut field = serde_json::Map::new();
    let mut put = |k: &str, v: Option<Value>| {
        if let Some(v) = v.filter(|v| !v.is_null()) {
            field.insert(k.into(), v);
        }
    };
    let get = |k: &str| property.get(k).cloned();
    put("key", Some(Value::from(key)));
    put("title", Some(Value::from(title.clone())));
    put("description", description.filter(|d| *d != title).map(Value::from));
    put("required", required.then_some(Value::Bool(true)));
    match property.get("type").and_then(Value::as_str).unwrap_or_default() {
        "boolean" => {
            put("type", Some("boolean".into()));
            put("default", get("default"));
        }
        t @ ("number" | "integer") => {
            put("type", Some(t.into()));
            put("minimum", get("minimum"));
            put("maximum", get("maximum"));
            put("default", get("default"));
        }
        "array" => {
            let items = property.get("items").cloned().unwrap_or(Value::Null);
            let options: Vec<Value> = if let Some(any) = items.get("anyOf").and_then(Value::as_array) {
                any.iter().map(|o| option(o.get("const"), o.get("title"))).collect()
            } else {
                items.get("enum").and_then(Value::as_array).map(|e| e.iter().map(|v| option(Some(v), Some(v))).collect()).unwrap_or_default()
            };
            put("type", Some("multiselect".into()));
            put("options", Some(Value::Array(options)));
            put("custom", Some(Value::Bool(false)));
            put("minItems", get("minItems"));
            put("maxItems", get("maxItems"));
            put("default", get("default"));
        }
        _ => {
            let options: Option<Vec<Value>> = if let Some(one) = property.get("oneOf").and_then(Value::as_array) {
                Some(one.iter().map(|o| option(o.get("const"), o.get("title"))).collect())
            } else {
                property.get("enum").and_then(Value::as_array).map(|e| {
                    let names = property.get("enumNames").and_then(Value::as_array);
                    e.iter()
                        .enumerate()
                        .map(|(i, v)| option(Some(v), names.and_then(|n| n.get(i)).filter(|n| !n.is_null()).or(Some(v))))
                        .collect()
                })
            };
            let custom = options.as_ref().map(|_| Value::Bool(false));
            put("type", Some("string".into()));
            put("format", get("format"));
            put("minLength", get("minLength"));
            put("maxLength", get("maxLength"));
            put("default", get("default"));
            put("options", options.map(Value::Array));
            put("custom", custom);
        }
    }
    Value::Object(field)
}

fn option(value: Option<&Value>, label: Option<&Value>) -> Value {
    let mut o = serde_json::Map::new();
    o.insert("value".into(), value.cloned().unwrap_or(Value::Null));
    if let Some(l) = label.filter(|l| !l.is_null()) {
        o.insert("label".into(), l.clone());
    }
    Value::Object(o)
}

#[cfg(test)]
mod elicitation_tests {
    use super::*;
    use serde_json::json;

    /// Saved MCP listings live in the `kv` table: read back, removed, and pruned after 30 days (`McpResilience`).
    #[test]
    fn saved_listings_round_trip_through_the_kv_table() {
        use oc_mcp::resilience::{self, SavedStore};
        let db = oc_storage::db::Database::memory().unwrap();
        let saved = McpSaved(db.clone());
        let value = resilience::encode_saved(resilience::now_ms(), &[], Some("Use it."), &[]);
        saved.set("mcp/tools/a", &value);
        assert_eq!(saved.get("mcp/tools/a"), Some(value.clone()));
        saved.set("mcp/tools/b", &value);
        saved.remove("mcp/tools/b");
        assert_eq!(saved.get("mcp/tools/b"), None);
        db.kv_set("mcp/tools/old", &value).unwrap();
        db.with(|c| c.execute("UPDATE kv SET time_updated = 1 WHERE key = 'mcp/tools/old'", [])).unwrap();
        resilience::prune(&saved);
        assert_eq!(saved.get("mcp/tools/old"), None);
        assert_eq!(saved.get("mcp/tools/a"), Some(value));
    }

    /// `register` in `mcp/index.ts`: remote servers become `mcp_<hash>` OAuth integrations (recorded
    /// from upstream 2.1.4's `integration.list`), `oauth: false` and local servers don't, and
    /// removed servers drop out.
    #[tokio::test]
    async fn remote_servers_register_oauth_integrations() {
        let integrations = oc_ai::credentials::integration::Integrations::new(oc_ai::credentials::store::MemoryCredentialStore::shared());
        let manager = Arc::new(McpManager::new(ManagerOptions {
            directory: std::env::temp_dir(),
            client_info: ClientInfo { name: "opencode".into(), version: "test".into() },
            credentials: None,
            elicitation: None,
            pool: None,
            ..Default::default()
        }));
        let servers = |v: serde_json::Value| serde_json::from_value::<indexmap::IndexMap<String, oc_mcp::config::ServerConfig>>(v).unwrap();
        manager
            .set_servers(servers(json!({
                "alpha": {"type": "remote", "url": "http://127.0.0.1:9/alpha", "disabled": true},
                "plain": {"type": "remote", "url": "http://127.0.0.1:9/plain", "oauth": false, "disabled": true},
                "local": {"type": "local", "command": ["true"], "disabled": true},
            })))
            .await;
        register_integrations(&integrations, &manager);
        let list = integrations.list().await.unwrap();
        let mcp: Vec<serde_json::Value> = list.iter().filter(|i| i.id.starts_with("mcp_")).map(|i| serde_json::to_value(i).unwrap()).collect();
        assert_eq!(
            mcp,
            vec![json!({"id": "mcp_ad7fcff5e94db8a6", "name": "alpha", "metadata": {"source": "mcp"}, "methods": [{"id": "mcp_ad7fcff5e94db8a6", "type": "oauth", "label": "alpha"}], "connections": []})]
        );
        let revision = integrations.revision();
        register_integrations(&integrations, &manager);
        assert_eq!(integrations.revision(), revision, "unchanged registrations are not re-published");
        manager.set_servers(servers(json!({}))).await;
        register_integrations(&integrations, &manager);
        assert!(!integrations.list().await.unwrap().iter().any(|i| i.id.starts_with("mcp_")));
    }

    /// M3.4: with the flag on, a server naming a defined `oidc` identity offers only the shared
    /// sign-in (`oidc`, "Sign in with <name>", first) on its `mcp_<hash>` integration — its own
    /// `oauth` method is not duplicated alongside it; plain servers keep theirs. Flag off removes
    /// the identity method and restores the server's own. Re-registering changes nothing.
    #[tokio::test]
    async fn identity_servers_offer_the_shared_sign_in_only() {
        use oc_ai::credentials::http::FlowContext;
        use oc_config::schema::{Entry, Identity, IdentityOidc, Info};
        let integrations = oc_ai::credentials::integration::Integrations::new(oc_ai::credentials::store::MemoryCredentialStore::shared());
        let manager = Arc::new(McpManager::new(ManagerOptions {
            directory: std::env::temp_dir(),
            client_info: ClientInfo { name: "opencode".into(), version: "test".into() },
            credentials: None,
            elicitation: None,
            pool: None,
            ..Default::default()
        }));
        let servers: indexmap::IndexMap<String, oc_mcp::config::ServerConfig> = serde_json::from_value(json!({
            "alpha": {"type": "remote", "url": "http://127.0.0.1:9/alpha", "disabled": true},
            "jira": {"type": "remote", "url": "http://127.0.0.1:9/jira", "identity": "acme", "disabled": true},
        }))
        .unwrap();
        manager.set_servers(servers).await;
        let jira_id = manager.integration_id("jira").unwrap();

        let mut identities: indexmap::IndexMap<String, Identity> = indexmap::IndexMap::new();
        identities.insert(
            "acme".into(),
            Identity::Oidc(IdentityOidc {
                name: "Acme SSO".into(),
                issuer: "https://acme.example.com".into(),
                client_id: "client-1".into(),
                ..IdentityOidc::default()
            }),
        );
        let entries = vec![Entry::document(None, Info { identities: Some(identities), ..Info::default() })];
        let env = oc_ai::credentials::process_env();
        let ctx = || FlowContext::new("opencode/test");

        register_integrations_with_identities(&integrations, &manager, &entries, true, ctx(), env.clone());
        let methods = |id: &str| {
            serde_json::to_value(integrations.methods(id)).unwrap()
        };
        assert_eq!(
            methods(&jira_id),
            json!([{"id": "oidc", "type": "oauth", "label": "Sign in with Acme SSO"}]),
            "only the shared sign-in, no duplicated own oauth method"
        );
        let alpha_id = manager.integration_id("alpha").unwrap();
        assert_eq!(methods(&alpha_id), json!([{"id": alpha_id, "type": "oauth", "label": "alpha"}]));

        // The backend's identity-blind entry point preserves the shared sign-in untouched.
        let revision = integrations.revision();
        register_integrations(&integrations, &manager);
        assert_eq!(integrations.revision(), revision);
        assert_eq!(methods(&jira_id), json!([{"id": "oidc", "type": "oauth", "label": "Sign in with Acme SSO"}]));

        // Flag off: the identity method is removed, the server's own OAuth returns.
        register_integrations_with_identities(&integrations, &manager, &entries, false, ctx(), env.clone());
        assert_eq!(methods(&jira_id), json!([{"id": jira_id, "type": "oauth", "label": "jira"}]));

        // And back on: first again, still single.
        register_integrations_with_identities(&integrations, &manager, &entries, true, ctx(), env);
        assert_eq!(methods(&jira_id), json!([{"id": "oidc", "type": "oauth", "label": "Sign in with Acme SSO"}]));
    }

    /// M3.4: a server naming an identity the config does not define offers no sign-in at all
    /// while the flag is on (fail-closed — never its own OAuth as a fallback).
    #[tokio::test]
    async fn identity_servers_naming_an_undefined_identity_offer_nothing() {
        use oc_ai::credentials::http::FlowContext;
        let integrations = oc_ai::credentials::integration::Integrations::new(oc_ai::credentials::store::MemoryCredentialStore::shared());
        let manager = Arc::new(McpManager::new(ManagerOptions {
            directory: std::env::temp_dir(),
            client_info: ClientInfo { name: "opencode".into(), version: "test".into() },
            ..Default::default()
        }));
        let servers: indexmap::IndexMap<String, oc_mcp::config::ServerConfig> = serde_json::from_value(json!({
            "jira": {"type": "remote", "url": "http://127.0.0.1:9/jira", "identity": "nope", "disabled": true},
        }))
        .unwrap();
        manager.set_servers(servers).await;
        register_integrations_with_identities(
            &integrations,
            &manager,
            &[],
            true,
            FlowContext::new("opencode/test"),
            oc_ai::credentials::process_env(),
        );
        let jira_id = manager.integration_id("jira").unwrap();
        assert!(integrations.methods(&jira_id).is_empty(), "no method offered for an undefined identity");
    }

    /// M3.4: the adapter over the identity service names identities from the configured map and
    /// surfaces a missing sign-in as the canonical `/connect` message the transport keys on.
    #[tokio::test]
    async fn identity_adapter_names_and_sign_in_message() {
        use oc_config::schema::{Entry, Identity, IdentityOidc, Info};
        let mut identities: indexmap::IndexMap<String, Identity> = indexmap::IndexMap::new();
        identities.insert(
            "acme".into(),
            Identity::Oidc(IdentityOidc {
                name: "Acme SSO".into(),
                issuer: "https://acme.example.com".into(),
                client_id: "client-1".into(),
                ..IdentityOidc::default()
            }),
        );
        let entries = vec![Entry::document(None, Info { identities: Some(identities), ..Info::default() })];
        let integrations = oc_ai::credentials::integration::Integrations::new(oc_ai::credentials::store::MemoryCredentialStore::shared());
        let adapter = IdentityTokensAdapter::for_entries(integrations, &entries);
        assert_eq!(adapter.name("acme").as_deref(), Some("Acme SSO"));
        assert_eq!(adapter.name("nope"), None);
        let error = adapter.token("acme").await.unwrap_err();
        assert_eq!(error, "Sign in to Acme SSO in /connect.");
        let error = adapter.token("nope").await.unwrap_err();
        assert_eq!(error, "Identity \"nope\" isn't defined. Add it to \"identities\" in your config.");
    }

    #[test]
    fn machine_titles_fall_back() {
        let f = elicitation_field("email", &json!({"type": "string", "title": "string with format email", "format": "email"}), true);
        assert_eq!(f, json!({"key": "email", "title": "email", "required": true, "type": "string", "format": "email"}));
        let f = elicitation_field("n", &json!({"type": "integer", "title": "Count", "description": "How many", "minimum": 1}), false);
        assert_eq!(f, json!({"key": "n", "title": "Count", "description": "How many", "type": "integer", "minimum": 1}));
    }

    // mcp.test.ts: clients drop `form.created` events without a Location, so the form must be
    // published inside the server's Location (889abb465).
    #[tokio::test]
    async fn elicitation_forms_are_published_in_the_server_location() {
        use oc_mcp::ElicitationHandler;
        let bus = crate::bus::Bus::new(oc_storage::Database::memory().unwrap());
        let forms = Forms::new(bus.clone());
        let mut events = bus.subscribe();
        let location = oc_schema::types::LocationRef { directory: "/project".into(), workspace_id: None };
        let elicitation = Arc::new(Elicitation::new(forms.clone(), Some(location.clone())));
        let params = json!({"mode": "form", "message": "Name?", "requestedSchema": {"type": "object", "properties": {"name": {"type": "string"}}}});
        let pending = tokio::spawn({
            let elicitation = elicitation.clone();
            async move { elicitation.create("srv", params, CancellationToken::new()).await }
        });
        let created = loop {
            let event = events.recv().await.unwrap();
            if event.kind == "form.created" {
                break event;
            }
        };
        assert_eq!(created.location.as_ref(), Some(&location));
        let id = created.data["form"]["id"].as_str().unwrap().to_string();
        let mut answer = serde_json::Map::new();
        answer.insert("name".into(), json!("Ada"));
        forms.reply(&id, answer).unwrap();
        let replied = loop {
            let event = events.recv().await.unwrap();
            if event.kind == "form.replied" {
                break event;
            }
        };
        assert_eq!(replied.location.as_ref(), Some(&location));
        assert_eq!(pending.await.unwrap().unwrap(), json!({"action": "accept", "content": {"name": "Ada"}}));
    }

    #[test]
    fn enums_become_options() {
        let f = elicitation_field("c", &json!({"type": "string", "enum": ["a", "b"], "enumNames": ["A"]}), false);
        assert_eq!(f["options"], json!([{"value": "a", "label": "A"}, {"value": "b", "label": "b"}]));
        assert_eq!(f["custom"], json!(false));
        let f = elicitation_field("m", &json!({"type": "array", "items": {"anyOf": [{"const": "x", "title": "X"}]}}), false);
        assert_eq!(f["type"], "multiselect");
        assert_eq!(f["options"], json!([{"value": "x", "label": "X"}]));
    }
}
