//! The runtime half of the built-in `opencode.provider.litellm` plugin
//! (`packages/core/src/plugin/provider/litellm.ts`, #68347); the catalog transforms are in
//! `oc_ai::catalog::litellm` and the SSO sign-in in `oc_ai::credentials::flows::litellm`.
//!
//! The loaded state per location (`ProviderRefresh.start`): the discovered models of the active `litellm`
//! connection (a saved key or sign-in first, then the configured provider's `env` list and settings API key),
//! through the process-wide [`SharedCache`], keyed by connection, secret fingerprint, header fingerprint and
//! proxy root. Loaded when the location's catalog is first built (upstream: in the background at activation),
//! every 10 minutes, on every `credential.switched` for the integration, and on a catalog rebuild whose inputs
//! changed. A refused renewal marks the connection `needs_auth` and keeps the models it had.
//!
//! Upstream also subscribes to `config.updated`/`provider.updated`/`integration.updated` and reloads discovery
//! when its inputs change; here the same change is picked up by the next catalog build, whose fingerprint already
//! covers the config sections and the connection, and `register` re-runs the load then.
//!
//! The identity branch (M3.3): a provider naming an identity sends that identity's token as the discovery
//! key (and fills `{identity:<id>}` in discovery headers), with the cache fingerprint using
//! `identity:<id>` instead of the secret. Without a named identity — or with the `identities` flag off —
//! the connection/config paths above are untouched.

use std::collections::HashMap;
use std::sync::{Arc, Weak};
use std::time::Duration;

use indexmap::IndexMap;
use oc_ai::catalog::litellm::{decode_deployment, decode_listed, group, Configured, Discovered, State, PROVIDER_ID};
use oc_ai::credentials::flows::litellm::{env_base_url, renewal_refusal, resolve_root};
use oc_ai::credentials::{CredentialValue, EnvSource, IntegrationError, Integrations};
use oc_ai::credentials::integration::{connection_key, ConnectionStatus};
use parking_lot::{Mutex, RwLock};
use serde_json::{json, Value};

use crate::bus::Bus;
use crate::shared_cache::{LoadError, SharedCache, FOREVER, INTERVAL};

/// The built-in plugin id (gated by the location's `plugins` configuration and the `litellm` flag).
pub const PLUGIN_ID: &str = "opencode.provider.litellm";

struct Location {
    key: String,
    integrations: Arc<Integrations>,
    /// The configured provider (`readConfigured`): settings, headers and env names of the latest catalog build.
    configured: RwLock<Configured>,
    /// Effective request headers: the catalog provider's once built, else the configured ones (`requestAuth`).
    headers: RwLock<Option<IndexMap<String, String>>>,
    /// The location's identity service while the `identities` flag is on (M3.3): its presence is
    /// the flag gate for the identity branch, mirroring upstream's `requestAuth` identity.
    identity: RwLock<Option<Arc<crate::identity::IdentityService>>>,
    state: RwLock<Option<State>>,
    /// `lock`: one `apply` at a time.
    applying: tokio::sync::Mutex<()>,
    /// The running refresh or switch.
    loading: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// The inputs fingerprint the last load ran for (`watched.inputs` upstream).
    inputs: Mutex<Option<String>>,
    /// The 10-minute refresh timer.
    timer: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Drop for Location {
    fn drop(&mut self) {
        if let Some(timer) = self.timer.get_mut().take() {
            timer.abort();
        }
        if let Some(loading) = self.loading.get_mut().take() {
            loading.abort();
        }
    }
}

pub struct LiteLLM {
    locations: Mutex<HashMap<String, Arc<Location>>>,
    http: reqwest::Client,
    user_agent: String,
    bus: Bus,
    cache: Arc<SharedCache>,
    env: EnvSource,
    subscribed: std::sync::Once,
    /// Bumped whenever any location's loaded state changes: model catalogs built from an older state are stale.
    revision: std::sync::atomic::AtomicU64,
    me: Weak<LiteLLM>,
}

/// What one load found: the connection it was made for, the state, and whether discovery keeps polling.
struct Loaded {
    connection: Option<String>,
    state: Option<State>,
    poll: bool,
}

impl LiteLLM {
    pub fn new(bus: Bus, version: &str) -> Arc<LiteLLM> {
        Arc::new_cyclic(|me| LiteLLM {
            locations: Mutex::new(HashMap::new()),
            http: oc_util::http::client(),
            user_agent: crate::copilot::user_agent(version),
            bus,
            cache: crate::shared_cache::GLOBAL.clone(),
            env: oc_ai::credentials::process_env(),
            subscribed: std::sync::Once::new(),
            revision: std::sync::atomic::AtomicU64::new(0),
            me: me.clone(),
        })
    }

    fn location(&self, key: &str, integrations: &Arc<Integrations>) -> Arc<Location> {
        self.locations
            .lock()
            .entry(key.to_string())
            .or_insert_with(|| {
                Arc::new(Location {
                    key: key.to_string(),
                    integrations: integrations.clone(),
                    configured: RwLock::new(Configured::default()),
                    headers: RwLock::new(None),
                    identity: RwLock::new(None),
                    state: RwLock::new(None),
                    applying: tokio::sync::Mutex::new(()),
                    loading: Mutex::new(None),
                    inputs: Mutex::new(None),
                    timer: Mutex::new(None),
                })
            })
            .clone()
    }

    /// The loaded state of location `key` (none before the first load, or while the proxy offers no models).
    pub fn state(&self, key: &str) -> Option<State> {
        self.locations.lock().get(key).and_then(|l| l.state.read().clone())
    }

    /// Changes whenever any location's loaded state changes (part of the catalog cache key).
    pub fn revision(&self) -> u64 {
        self.revision.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn bump(&self) {
        self.revision.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// Drops a closed location's state (the plugin scope ends with it).
    pub fn close(&self, key: &str) {
        if self.locations.lock().remove(key).is_some() {
            self.bump();
        }
    }

    /// Called on every catalog build of location `key`: remembers the configured provider and headers, and when
    /// the discovery inputs changed (upstream: the `config.updated`/`provider.updated`/`integration.updated`
    /// subscription) runs the load now (upstream's `discovered.refresh` after `ctx.integration.reload()`).
    /// Returns whether the load changed the state, i.e. the catalog must be rebuilt.
    pub async fn register(
        &self,
        key: &str,
        integrations: &Arc<Integrations>,
        configured: Configured,
        catalog_headers: Option<IndexMap<String, String>>,
        identity: Option<crate::identity::IdentityService>,
    ) -> bool {
        let location = self.location(key, integrations);
        let effective_headers = catalog_headers.clone().or_else(|| configured.headers.clone());
        *location.configured.write() = configured;
        *location.headers.write() = effective_headers;
        *location.identity.write() = identity.map(Arc::new);
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            self.subscribe(&runtime);
        }
        let inputs = self.inputs(&location).await;
        {
            let mut seen = location.inputs.lock();
            if seen.as_deref() == Some(inputs.as_str()) {
                return false;
            }
            *seen = Some(inputs);
        }
        let loaded = self.load(&location, INTERVAL, false).await;
        self.apply(&location, loaded).await
    }

    /// `requestAuth.apiKey`: the configured provider's `env` variables first, then its settings key.
    fn request_api_key(&self, configured: &Configured) -> Option<String> {
        configured
            .env_names
            .iter()
            .filter_map(|name| (self.env)(name))
            .find(|value| !value.is_empty())
            .or_else(|| configured.api_key.clone())
    }

    /// `inputs`: the proxy root, the named identity (M3.3), the connection key and fingerprints of the API
    /// key and headers.
    async fn inputs(&self, location: &Location) -> String {
        let configured = location.configured.read().clone();
        let headers = location.headers.read().clone().unwrap_or_default();
        let connection = location.integrations.active(PROVIDER_ID).await.ok().flatten();
        let api_key = self.request_api_key(&configured);
        // Upstream folds `request.identity` into the inputs: naming (or un-naming) an identity
        // reloads discovery even when root, connection and keys are unchanged.
        let identity = effective_named(&configured, location.identity.read().is_some()).unwrap_or_default();
        let headers_json = serde_json::to_string(&headers).unwrap_or_default();
        [
            resolve_root(configured.base_url.as_deref()).unwrap_or_default(),
            identity,
            connection_key(connection.as_ref()).unwrap_or_default(),
            crate::shared_cache::fingerprint(api_key.as_deref().unwrap_or("")),
            crate::shared_cache::fingerprint(&headers_json),
        ]
        .join(":")
    }

    /// `apply`: takes a loaded value unless its connection is no longer the active one or it equals the current
    /// state, and starts or stops the polling timer (`poll`). Returns whether the state changed.
    async fn apply(&self, location: &Arc<Location>, loaded: Loaded) -> bool {
        let _permit = location.applying.lock().await;
        let active = location.integrations.active(PROVIDER_ID).await.ok().flatten().map(|c| c.key());
        if loaded.connection != active {
            return false;
        }
        if loaded.poll {
            self.start_timer(location);
        } else {
            self.stop_timer(location);
        }
        let mut current = location.state.write();
        if *current == loaded.state {
            return false;
        }
        *current = loaded.state;
        drop(current);
        self.bump();
        true
    }

    /// `ctx.provider.reload()`: the Provider State notifies, then the Model State.
    fn reload(&self, location: &Location) {
        let at = Some(oc_schema::types::LocationRef { directory: location.key.clone(), workspace_id: None });
        self.bus.publish("provider.updated", json!({}), at.clone());
        self.bus.publish("model.updated", json!({}), at);
    }

    /// Loads and applies, reloading the providers when the state changed (`reloadIfChanged`).
    async fn refresh(self: &Arc<Self>, location: &Arc<Location>, interval: Duration, force: bool) {
        let loaded = self.load(location, interval, force).await;
        if self.apply(location, loaded).await {
            self.reload(location);
        }
    }

    /// Every 10 minutes, a refresh unless a load already runs (`FiberHandle.run(..., { onlyIfMissing: true })`).
    fn start_timer(&self, location: &Arc<Location>) {
        let mut timer = location.timer.lock();
        if timer.is_some() {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        let me = self.me.clone();
        let weak = Arc::downgrade(location);
        *timer = Some(runtime.spawn(async move {
            loop {
                tokio::time::sleep(INTERVAL).await;
                let (Some(litellm), Some(location)) = (me.upgrade(), weak.upgrade()) else { return };
                {
                    let mut loading = location.loading.lock();
                    if !loading.as_ref().is_some_and(|task| !task.is_finished()) {
                        let target = location.clone();
                        *loading = Some(tokio::spawn(async move { litellm.refresh(&target, INTERVAL, false).await }));
                    }
                }
                // The next interval starts when this refresh (or the one already running) finishes.
                crate::account_models::settle(&location.loading).await;
                drop(location);
            }
        }));
    }

    fn stop_timer(&self, location: &Arc<Location>) {
        if let Some(timer) = location.timer.lock().take() {
            timer.abort();
        }
    }

    /// `ProviderRefresh.switched`: after an account switch, applies the account's list from the cache at once,
    /// however old, while a forced load runs alongside and is applied when it finishes. A switch replaces a
    /// waiting load.
    fn switched(self: &Arc<Self>, location: &Arc<Location>) {
        let litellm = self.clone();
        let target = location.clone();
        let task = tokio::spawn(async move {
            let forced = {
                let litellm = litellm.clone();
                let target = target.clone();
                tokio::spawn(async move { litellm.load(&target, INTERVAL, true).await })
            };
            litellm.refresh(&target, FOREVER, false).await;
            if let Ok(fresh) = forced.await
                && litellm.apply(&target, fresh).await
            {
                litellm.reload(&target);
            }
        });
        if let Some(previous) = location.loading.lock().replace(task) {
            previous.abort();
        }
        self.start_timer(location);
    }

    /// `credential.switched` for `litellm` reloads every location the plugin registered.
    fn subscribe(&self, runtime: &tokio::runtime::Handle) {
        let me = self.me.clone();
        let bus = self.bus.clone();
        self.subscribed.call_once(|| {
            let mut events = bus.subscribe();
            runtime.spawn(async move {
                loop {
                    let event = match events.recv().await {
                        Ok(event) => event,
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(_) => return,
                    };
                    if event.kind != "credential.switched" || event.data.get("integrationID").and_then(Value::as_str) != Some(PROVIDER_ID) {
                        continue;
                    }
                    let Some(litellm) = me.upgrade() else { return };
                    let locations: Vec<Arc<Location>> = litellm.locations.lock().values().cloned().collect();
                    for location in locations {
                        litellm.switched(&location);
                    }
                }
            });
        });
    }

    /// `LiteLLMPlugin.load`: the connection discovery uses is the one requests use — a saved key or sign-in
    /// first, then the configured provider's `env` list. Resolving it renews a sign-in that is about to expire.
    async fn load(&self, location: &Location, interval: Duration, force: bool) -> Loaded {
        let integrations = &location.integrations;
        let connection = integrations.active(PROVIDER_ID).await.ok().flatten();
        let connection_key = connection.as_ref().map(|c| c.key());
        let configured = location.configured.read().clone();
        let identity_service = location.identity.read().clone();
        let named = effective_named(&configured, identity_service.is_some());
        // A provider that names an identity sends that identity's token instead, as chat does: the
        // connection is not resolved and its status is not touched, and a token error keeps the
        // current models (below) without falling back to the connection's key.
        let resolved = match (&named, &identity_service) {
            (Some(named), Some(service)) => service
                .token(named)
                .await
                .map(|token| Some(CredentialValue::key(token)))
                .map_err(|e| IntegrationError::authorization(e.to_string())),
            _ => match &connection {
                Some(c) => integrations.resolve(c).await,
                None => Ok(None),
            },
        };
        // A refused renewal (see the SSO flow) asks for a fresh sign-in; anything else clears the status that a
        // previous refusal set. The models stay as they were either way below.
        let mut refused = false;
        if named.is_none() && let Some(connection) = &connection {
            let status = match &resolved {
                Err(IntegrationError::Authorization(message)) if renewal_refusal(message).is_some() => {
                    refused = true;
                    Some(ConnectionStatus::needs_auth(message.clone(), None))
                }
                _ => None,
            };
            integrations.set_status(PROVIDER_ID, connection, status);
        }
        let credential = match resolved {
            Ok(credential) => credential,
            // A refused renewal is final: don't keep re-posting the dead refresh token every interval; a new
            // sign-in (`switched`) restarts polling.
            Err(_) => return Loaded { connection: connection_key, state: location.state.read().clone(), poll: !refused },
        };
        let request_headers = location.headers.read().clone().unwrap_or_default();
        // Chat also fills `{identity:<id>}` in header values with that identity's token (only the
        // named identity, as everywhere); discovery sends the filled headers, fetched once above.
        // Review 2026-12-11 (MÉDIO): the token never rides in two places (#69406) — with a
        // referencing header it stays there and no `Authorization` is added; without one it goes in
        // `Authorization` and the provider's own auth headers are dropped.
        let referencing = named.as_ref().is_some_and(|named| crate::identity::referenced(&request_headers).contains(named));
        let headers = match (&named, &credential) {
            (Some(named), Some(CredentialValue::Key { key, .. })) => {
                let filled = crate::identity::fill(&request_headers, named, key);
                if referencing {
                    filled
                } else {
                    filled
                        .into_iter()
                        .filter(|(name, _)| {
                            !name.eq_ignore_ascii_case("authorization") && !name.eq_ignore_ascii_case("x-api-key")
                        })
                        .collect()
                }
            }
            _ => request_headers.clone(),
        };
        // Config overlays the provider's settings after this plugin, so it also wins for discovery.
        let credential_base = credential
            .as_ref()
            .and_then(|c| c.metadata())
            .and_then(|m| m.get("baseURL"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let raw_root = configured.base_url.clone().or(credential_base).or_else(|| env_base_url(&self.env));
        let Some(root) = resolve_root(raw_root.as_deref()) else {
            return Loaded { connection: connection_key, state: None, poll: false };
        };
        let api_key = match &credential {
            Some(CredentialValue::Key { key, .. }) if named.is_some() && referencing => None,
            Some(CredentialValue::Key { key, .. }) => Some(key.clone()),
            Some(CredentialValue::Oauth { access, .. }) => Some(access.clone()),
            _ => self.request_api_key(&configured),
        };
        // A sign-in's or identity's token changes on every renewal, but the user it names stays the same.
        let secret = discovery_secret(named.as_deref(), &credential, api_key.as_deref());
        // The fingerprint covers the headers as configured (upstream `request.headers`), not the
        // filled ones: a renewed token must not churn the discovery cache key.
        let headers_json = serde_json::to_string(&request_headers).unwrap_or_default();
        let key = format!(
            "litellm:{}:{}:{}:{}",
            connection_key.clone().unwrap_or_else(|| "settings".into()),
            secret,
            crate::shared_cache::fingerprint(&headers_json),
            root
        );
        let current = location.state.read().clone();
        let previous = current.filter(|state| state.key == key);
        let models = {
            let (http, user_agent, root, api_key, headers) =
                (self.http.clone(), self.user_agent.clone(), root.clone(), api_key, headers);
            self.cache
                .get(&key, interval, force, move || {
                    // `SharedCache::get` takes an `Fn`: each call needs its own owned inputs.
                    fetch_models(http.clone(), root.clone(), api_key.clone(), headers.clone(), user_agent.clone())
                })
                .await
                .ok()
                .or_else(|| previous.as_ref().map(|state| state.models.clone()))
        };
        match models {
            // Its requests will fail too, so the list stays as it was rather than showing an empty provider.
            Some(models) => Loaded {
                connection: connection_key,
                state: Some(State { key, base_url: format!("{root}/v1"), models }),
                poll: true,
            },
            None => Loaded { connection: connection_key, state: previous, poll: true },
        }
    }
}

/// `fetchModels`: `/v1/model/info` deployments, falling back to the plain `/v1/models` list when the info
/// route answers something else (a gateway in front of the proxy) or a key limited to inference routes may not
/// read it. An unreachable proxy fails both, so it is left to the shared cache's retries.
async fn fetch_models(
    http: reqwest::Client,
    root: String,
    api_key: Option<String>,
    headers: IndexMap<String, String>,
    user_agent: String,
) -> Result<Vec<Discovered>, LoadError> {
    async fn listed(
        http: &reqwest::Client,
        root: &str,
        api_key: &Option<String>,
        headers: &IndexMap<String, String>,
        user_agent: &str,
    ) -> Result<Vec<Discovered>, LoadError> {
        let body = get_json(http, root, "/v1/models", api_key, headers, user_agent).await?;
        let data = body.get("data").and_then(Value::as_array).ok_or_else(|| LoadError::new("Expected { data }", false))?;
        Ok(group(&data.iter().filter_map(decode_listed).collect::<Vec<_>>()))
    }
    match get_json(&http, &root, "/v1/model/info", &api_key, &headers, &user_agent).await {
        Ok(body) => {
            let Some(data) = body.get("data").and_then(Value::as_array) else {
                return listed(&http, &root, &api_key, &headers, &user_agent).await;
            };
            let deployments: Vec<_> = data.iter().filter_map(decode_deployment).collect();
            // A gateway in front of the proxy may answer every path with a plain model list.
            if deployments.is_empty() && !data.is_empty() {
                listed(&http, &root, &api_key, &headers, &user_agent).await
            } else {
                Ok(group(&deployments))
            }
        }
        // A key limited to inference routes can't read model info, but its model list still names what it can
        // call. Transient failures (network, timeout, 408/429/5xx) are the cache's to retry.
        Err(error) if !error.transient => listed(&http, &root, &api_key, &headers, &user_agent).await,
        Err(error) => Err(error),
    }
}

/// One discovery GET (15 s): the provider's headers, then the key's Authorization over them, the user agent and
/// a JSON accept, like a chat request.
async fn get_json(
    http: &reqwest::Client,
    root: &str,
    path: &str,
    api_key: &Option<String>,
    headers: &IndexMap<String, String>,
    user_agent: &str,
) -> Result<Value, LoadError> {
    let exchange = async {
        let mut request = http.get(format!("{root}{path}")).header("Accept", "application/json").header("User-Agent", user_agent);
        for (name, value) in headers {
            request = request.header(name.as_str(), value.as_str());
        }
        if let Some(api_key) = api_key {
            request = request.header("Authorization", format!("Bearer {api_key}"));
        }
        let response = request.send().await.map_err(|e| LoadError::request(&e))?;
        if !response.status().is_success() {
            return Err(LoadError::status(response.status().as_u16()));
        }
        response.json().await.map_err(|e| LoadError::new(e.to_string(), false))
    };
    tokio::time::timeout(Duration::from_secs(15), exchange).await.map_err(|_| LoadError::new("TimeoutError", true))?
}

/// `requestAuth`'s identity (upstream): the configured name, only while the identity service is
/// present (the `identities` flag on at this location). With the flag off the provider keeps its
/// own connection, exactly as chat resolution does.
fn effective_named(configured: &Configured, has_service: bool) -> Option<String> {
    has_service.then(|| configured.identity.clone()).flatten()
}

/// The discovery cache key's secret part (upstream `load`): `identity:<id>` while an identity
/// sends the token (renewals must not churn the key, and the secret itself never enters the key),
/// `sign-in` for an OAuth connection, else the fingerprint of the key in use.
fn discovery_secret(named: Option<&str>, credential: &Option<CredentialValue>, api_key: Option<&str>) -> String {
    if let Some(named) = named {
        return format!("identity:{named}");
    }
    if matches!(credential, Some(CredentialValue::Oauth { .. })) {
        return "sign-in".into();
    }
    crate::shared_cache::fingerprint(api_key.unwrap_or(""))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oauth() -> Option<CredentialValue> {
        Some(CredentialValue::Oauth { method_id: "browser".into(), refresh: "r".into(), access: "a".into(), expires: 1, metadata: None })
    }

    /// M3.3: with a named identity the discovery secret is `identity:<id>` — never the token,
    /// never the configured key — and without one the pre-M3 rules are unchanged.
    #[test]
    fn discovery_secret_prefers_the_identity_name() {
        let key = Some(CredentialValue::key("identity-tok"));
        assert_eq!(discovery_secret(Some("acme"), &key, Some("identity-tok")), "identity:acme");
        assert_eq!(discovery_secret(Some("acme"), &None, Some("configured-key")), "identity:acme");
        assert_eq!(discovery_secret(None, &oauth(), Some("identity-tok")), "sign-in");
        assert_eq!(discovery_secret(None, &key, Some("k")), crate::shared_cache::fingerprint("k"));
        assert_eq!(discovery_secret(None, &None, None), crate::shared_cache::fingerprint(""));
    }

    #[test]
    fn effective_named_requires_the_service() {
        let configured = Configured { identity: Some("acme".into()), ..Configured::default() };
        assert_eq!(effective_named(&configured, true).as_deref(), Some("acme"));
        assert_eq!(effective_named(&configured, false), None, "flag off: the configured name alone never engages identity");
        assert_eq!(effective_named(&Configured::default(), true), None);
    }
}
