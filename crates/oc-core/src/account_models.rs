//! The account model lists two provider plugins keep current per location (2.4.5), through
//! `ProviderRefresh.start` and the process-wide [`SharedCache`]:
//!
//! - **Sign in with ChatGPT** (`OpenAISubscriptionModels.live`, #67469): `GET <resource>/models` with the token-sharing
//!   access token. The account's visible `supported_in_api` models, with the service tiers each offers, decide the
//!   `openai` models while that sign-in is active; the models.dev list stands in until the first good load.
//! - **OpenRouter** (`OpenRouterPlugin`, #67375): `GET <baseURL>/models/user?output_modalities=all` with the account's
//!   key. Models the account's preferences leave out are dropped from the `openrouter` provider (models configured
//!   explicitly come back through the configured-provider plugin).
//!
//! Each list loads in the background when the location's catalog is first built (upstream: when the plugin
//! activates), then every 10 minutes measured from when the previous load finished (#68112), and on every
//! `credential.switched` for its integration (the cached list at once, however old, then a forced load). A changed
//! list reloads the location's providers (ChatGPT) or models (OpenRouter). A failed load keeps the last good list.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Weak};
use std::time::Duration;

use oc_ai::credentials::{CredentialValue, Integrations};
use parking_lot::{Mutex, RwLock};
use serde_json::{json, Map, Value};

use crate::bus::Bus;
use crate::shared_cache::{fingerprint, LoadError, SharedCache, FOREVER, INTERVAL};

/// Model ID → the service tiers the account offers for it (always empty for OpenRouter).
pub type Listed = Arc<BTreeMap<String, Vec<String>>>;

/// The Sign in with ChatGPT `resource` its model list is read from.
pub const CHATGPT_RESOURCE: &str = oc_ai::credentials::flows::chatgpt::RESOURCE;
/// OpenRouter's API when settings name no base URL.
pub const OPENROUTER_BASE_URL: &str = "https://openrouter.ai/api/v1";
const OPENROUTER_REFERER: [(&str, &str); 2] = [("HTTP-Referer", "https://opencode.ai/"), ("X-Title", "opencode")];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    ChatGpt,
    OpenRouter,
}

impl Kind {
    fn integration(self) -> &'static str {
        match self {
            Kind::ChatGpt => "openai",
            Kind::OpenRouter => "openrouter",
        }
    }
}

/// What one load found: the connection it was made for, the list, and whether to keep polling.
struct Loaded {
    connection: Option<String>,
    value: Option<Listed>,
    poll: bool,
}

struct Location {
    kind: Kind,
    key: String,
    integrations: Arc<Integrations>,
    /// OpenRouter: the provider settings the catalog was last built with (`readSettings`).
    settings: RwLock<Map<String, Value>>,
    /// OpenRouter: `configKey(settings)`, to refresh when the configured key or base URL changes.
    config_key: Mutex<Option<String>>,
    current: RwLock<Option<Listed>>,
    applying: tokio::sync::Mutex<()>,
    loading: Mutex<Option<tokio::task::JoinHandle<()>>>,
    polling: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Drop for Location {
    fn drop(&mut self) {
        for task in [self.loading.get_mut().take(), self.polling.get_mut().take()].into_iter().flatten() {
            task.abort();
        }
    }
}

pub struct AccountModels {
    locations: Mutex<HashMap<(Kind, String), Arc<Location>>>,
    http: reqwest::Client,
    user_agent: String,
    bus: Bus,
    cache: Arc<SharedCache>,
    chatgpt_resource: RwLock<String>,
    interval: RwLock<Duration>,
    subscribed: std::sync::Once,
    me: Weak<AccountModels>,
}

impl AccountModels {
    pub fn new(bus: Bus, version: &str) -> Arc<AccountModels> {
        Arc::new_cyclic(|me| AccountModels {
            locations: Mutex::new(HashMap::new()),
            http: oc_util::http::client(),
            user_agent: crate::copilot::user_agent(version),
            bus,
            cache: crate::shared_cache::GLOBAL.clone(),
            chatgpt_resource: RwLock::new(CHATGPT_RESOURCE.to_string()),
            interval: RwLock::new(INTERVAL),
            subscribed: std::sync::Once::new(),
            me: me.clone(),
        })
    }

    /// Test-only: where the ChatGPT model list is read instead of [`CHATGPT_RESOURCE`].
    pub fn set_chatgpt_resource(&self, resource: &str) {
        *self.chatgpt_resource.write() = resource.trim_end_matches('/').to_string();
    }

    /// Test-only: the refresh interval (10 minutes).
    pub fn set_interval(&self, interval: Duration) {
        *self.interval.write() = interval;
    }

    /// The ChatGPT account's list at location `key`, starting its refresh the first time (`None` until a good load).
    pub fn chatgpt(&self, key: &str, integrations: &Arc<Integrations>) -> Option<Listed> {
        let location = self.location(Kind::ChatGpt, key, integrations, Map::new());
        location.current.read().clone()
    }

    /// The OpenRouter account's model IDs at location `key`, starting its refresh the first time. `settings` are the
    /// `openrouter` provider settings; a change of their key or base URL refreshes the list.
    pub fn openrouter(&self, key: &str, integrations: &Arc<Integrations>, settings: Map<String, Value>) -> Option<Listed> {
        let next = config_key(&settings);
        // A new location starts its first load with these settings.
        let location = self.location(Kind::OpenRouter, key, integrations, settings.clone());
        *location.settings.write() = settings;
        let changed = {
            let mut current = location.config_key.lock();
            let changed = current.as_ref().is_some_and(|c| *c != next);
            *current = Some(next);
            changed
        };
        if changed && let Some(me) = self.me.upgrade() {
            me.run(&location, false);
        }
        location.current.read().clone()
    }

    /// Drops a closed location's lists (the plugin scope ends with it).
    pub fn close(&self, key: &str) {
        self.locations.lock().retain(|(_, k), _| k != key);
    }

    fn location(&self, kind: Kind, key: &str, integrations: &Arc<Integrations>, settings: Map<String, Value>) -> Arc<Location> {
        let (location, created) = {
            let mut locations = self.locations.lock();
            match locations.get(&(kind, key.to_string())) {
                Some(location) => (location.clone(), false),
                None => {
                    let location = Arc::new(Location {
                        kind,
                        key: key.to_string(),
                        integrations: integrations.clone(),
                        config_key: Mutex::new((kind == Kind::OpenRouter).then(|| config_key(&settings))),
                        settings: RwLock::new(settings),
                        current: RwLock::new(None),
                        applying: tokio::sync::Mutex::new(()),
                        loading: Mutex::new(None),
                        polling: Mutex::new(None),
                    });
                    locations.insert((kind, key.to_string()), location.clone());
                    (location, true)
                }
            }
        };
        if created && let (Some(me), Ok(runtime)) = (self.me.upgrade(), tokio::runtime::Handle::try_current()) {
            me.subscribe(&runtime);
            me.run(&location, true);
        }
        location
    }

    /// `FiberHandle.run(loading, refresh)`: a refresh, replacing a waiting one unless `only_if_missing`.
    fn run(self: &Arc<Self>, location: &Arc<Location>, only_if_missing: bool) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        let mut loading = location.loading.lock();
        if only_if_missing && loading.as_ref().is_some_and(|task| !task.is_finished()) {
            return;
        }
        let (me, target) = (self.clone(), location.clone());
        let interval = *self.interval.read();
        if let Some(previous) = loading.replace(runtime.spawn(async move { me.refresh(&target, interval, false).await })) {
            previous.abort();
        }
    }

    async fn refresh(self: &Arc<Self>, location: &Arc<Location>, interval: Duration, force: bool) {
        let loaded = self.load(location, interval, force).await;
        self.apply(location, loaded).await;
    }

    /// `ProviderRefresh.switched`: the cached list at once, however old, while a forced load runs alongside.
    fn switched(self: &Arc<Self>, location: &Arc<Location>) {
        let (me, target) = (self.clone(), location.clone());
        let interval = *self.interval.read();
        let task = tokio::spawn(async move {
            let forced = {
                let (me, target) = (me.clone(), target.clone());
                tokio::spawn(async move { me.load(&target, interval, true).await })
            };
            me.refresh(&target, FOREVER, false).await;
            if let Ok(fresh) = forced.await {
                me.apply(&target, fresh).await;
            }
        });
        if let Some(previous) = location.loading.lock().replace(task) {
            previous.abort();
        }
    }

    /// `apply`: takes a loaded list unless its connection is no longer the active one; keeps polling while the load
    /// asks to, and reloads when the list changed.
    async fn apply(self: &Arc<Self>, location: &Arc<Location>, loaded: Loaded) {
        let _permit = location.applying.lock().await;
        let active = location.integrations.active(location.kind.integration()).await.ok().flatten().map(|c| c.key());
        if loaded.connection != active {
            return;
        }
        if loaded.poll {
            self.start_polling(location);
        } else if let Some(polling) = location.polling.lock().take() {
            polling.abort();
        }
        if *location.current.read() == loaded.value {
            return;
        }
        *location.current.write() = loaded.value;
        let at = Some(oc_schema::types::LocationRef { directory: location.key.clone(), workspace_id: None });
        // ChatGPT reloads the providers (whose update reloads the models); OpenRouter only the models.
        if location.kind == Kind::ChatGpt {
            self.bus.publish("provider.updated", json!({}), at.clone());
        }
        self.bus.publish("model.updated", json!({}), at);
    }

    /// Every interval, a refresh unless one already runs, then waits for it: the next interval starts when the load
    /// finishes (2.4.5, #68112).
    fn start_polling(&self, location: &Arc<Location>) {
        let mut polling = location.polling.lock();
        if polling.as_ref().is_some_and(|task| !task.is_finished()) {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        let me = self.me.clone();
        let weak = Arc::downgrade(location);
        let interval = *self.interval.read();
        *polling = Some(runtime.spawn(async move {
            loop {
                tokio::time::sleep(interval).await;
                let (Some(this), Some(location)) = (me.upgrade(), weak.upgrade()) else { return };
                this.run(&location, true);
                settle(&location.loading).await;
            }
        }));
    }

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
                    if event.kind != "credential.switched" {
                        continue;
                    }
                    let Some(integration) = event.data.get("integrationID").and_then(Value::as_str) else { continue };
                    let Some(this) = me.upgrade() else { return };
                    let targets: Vec<Arc<Location>> = this
                        .locations
                        .lock()
                        .values()
                        .filter(|l| l.kind.integration() == integration)
                        .cloned()
                        .collect();
                    for location in targets {
                        this.switched(&location);
                    }
                }
            });
        });
    }

    async fn load(&self, location: &Location, interval: Duration, force: bool) -> Loaded {
        match location.kind {
            Kind::ChatGpt => self.load_chatgpt(location, interval, force).await,
            Kind::OpenRouter => self.load_openrouter(location, interval, force).await,
        }
    }

    /// `OpenAISubscriptionModels.live` for the token-sharing sign-in.
    async fn load_chatgpt(&self, location: &Location, interval: Duration, force: bool) -> Loaded {
        let integrations = &location.integrations;
        // The method on the stored credential first, so other connections never refresh a token or poll.
        let connection = integrations.active("openai").await.ok().flatten();
        let connection_key = connection.as_ref().map(|c| c.key());
        let method = match integrations.stored("openai").await {
            Some(CredentialValue::Oauth { method_id, .. }) => Some(method_id),
            _ => None,
        };
        let Some(connection) = connection.filter(|_| method.as_deref() == Some(oc_ai::credentials::flows::chatgpt::METHOD_ID))
        else {
            return Loaded { connection: connection_key, value: None, poll: false };
        };
        let access = match integrations.resolve(&connection).await.ok().flatten() {
            Some(CredentialValue::Oauth { access, .. }) => access,
            _ => return Loaded { poll: connection_key.is_some(), connection: connection_key, value: None },
        };
        let key = format!("openai-subscription-models:{}:{}", oc_ai::credentials::flows::chatgpt::METHOD_ID, connection.key());
        let (http, user_agent, url) = (self.http.clone(), self.user_agent.clone(), format!("{}/models", self.chatgpt_resource.read()));
        let value = self
            .cache
            .get(&key, interval, force, move || fetch_chatgpt(http.clone(), url.clone(), access.clone(), user_agent.clone()))
            .await
            .ok();
        Loaded { poll: connection_key.is_some(), connection: connection_key, value }
    }

    /// `OpenRouterPlugin.load`.
    async fn load_openrouter(&self, location: &Location, interval: Duration, force: bool) -> Loaded {
        let integrations = &location.integrations;
        let connection = integrations.active("openrouter").await.ok().flatten();
        let connection_key = connection.as_ref().map(|c| c.key());
        let credential = match &connection {
            Some(c) => integrations.resolve(c).await.ok().flatten(),
            None => None,
        };
        let settings = location.settings.read().clone();
        let api_key = match credential {
            Some(CredentialValue::Key { key, .. }) => Some(key),
            _ => configured_api_key(&settings),
        };
        let Some(api_key) = api_key else { return Loaded { connection: connection_key, value: None, poll: false } };
        let Some(base_url) = resolve_base_url(settings.get("baseURL")) else {
            return Loaded { connection: connection_key, value: None, poll: false };
        };
        let access = connection_key.clone().unwrap_or_else(|| "settings".into());
        let key = format!("openrouter:{access}:{}:{base_url}", fingerprint(&api_key));
        let (http, user_agent) = (self.http.clone(), self.user_agent.clone());
        let value = self
            .cache
            .get(&key, interval, force, move || fetch_openrouter(http.clone(), base_url.clone(), api_key.clone(), user_agent.clone()))
            .await
            .ok();
        Loaded { connection: connection_key, value, poll: true }
    }
}

/// Waits until the location's running refresh, if any, has finished.
pub(crate) async fn settle(loading: &Mutex<Option<tokio::task::JoinHandle<()>>>) {
    while loading.lock().as_ref().is_some_and(|task| !task.is_finished()) {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// `GET <resource>/models` (15 s): the visible models the account can use through the API, with their tiers sorted.
/// An empty list fails, so a bad answer keeps the last good list.
async fn fetch_chatgpt(http: reqwest::Client, url: String, access: String, user_agent: String) -> Result<Listed, LoadError> {
    let exchange = async {
        let response = http
            .get(&url)
            .header("Authorization", format!("Bearer {access}"))
            .header("User-Agent", user_agent)
            .send()
            .await
            .map_err(|e| LoadError::request(&e))?;
        if !response.status().is_success() {
            return Err(LoadError::status(response.status().as_u16()));
        }
        let body: Value = response.json().await.map_err(|e| LoadError::new(e.to_string(), false))?;
        decode_chatgpt(&body).ok_or_else(|| LoadError::new("Expected the account's model list", false))?.map(Arc::new)
    };
    tokio::time::timeout(Duration::from_secs(15), exchange).await.map_err(|_| LoadError::new("TimeoutError", true))?
}

/// The `Listed` schema (`{models: [{slug, visibility, supported_in_api, service_tiers?: [{id}]}]}`): `None` when the
/// body doesn't match it, an error when no model is visible and supported in the API.
pub fn decode_chatgpt(body: &Value) -> Option<Result<BTreeMap<String, Vec<String>>, LoadError>> {
    let mut listed = BTreeMap::new();
    for model in body.get("models")?.as_array()? {
        let slug = model.get("slug")?.as_str()?;
        let visibility = model.get("visibility")?.as_str()?;
        let supported = model.get("supported_in_api")?.as_bool()?;
        let tiers = match model.get("service_tiers") {
            None => vec![],
            Some(Value::Array(tiers)) => tiers.iter().map(|t| t.get("id")?.as_str().map(String::from)).collect::<Option<Vec<_>>>()?,
            Some(_) => return None,
        };
        if visibility == "list" && supported {
            let mut tiers = tiers;
            tiers.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
            listed.insert(slug.to_string(), tiers);
        }
    }
    Some(if listed.is_empty() { Err(LoadError::new("The account lists no models", false)) } else { Ok(listed) })
}

/// `GET <baseURL>/models/user?output_modalities=all` (10 s): the model IDs the account's preferences allow. Each item
/// decodes on its own, so one malformed entry cannot discard the whole list.
async fn fetch_openrouter(http: reqwest::Client, base_url: String, api_key: String, user_agent: String) -> Result<Listed, LoadError> {
    let exchange = async {
        let mut request = http
            .get(format!("{base_url}/models/user?output_modalities=all"))
            .header("Accept", "application/json")
            .header("Authorization", format!("Bearer {api_key}"));
        for (name, value) in OPENROUTER_REFERER {
            request = request.header(name, value);
        }
        let response = request.header("User-Agent", user_agent).send().await.map_err(|e| LoadError::request(&e))?;
        if !response.status().is_success() {
            return Err(LoadError::status(response.status().as_u16()));
        }
        let body: Value = response.json().await.map_err(|e| LoadError::new(e.to_string(), false))?;
        let data = body.get("data").and_then(Value::as_array).ok_or_else(|| LoadError::new("Expected the user's models", false))?;
        let ids = data
            .iter()
            .filter_map(|item| item.get("id").and_then(Value::as_str).filter(|id| !id.is_empty()))
            .map(|id| (id.to_string(), vec![]))
            .collect();
        Ok(Arc::new(ids))
    };
    tokio::time::timeout(Duration::from_secs(10), exchange).await.map_err(|_| LoadError::new("TimeoutError", true))?
}

fn configured_api_key(settings: &Map<String, Value>) -> Option<String> {
    settings.get("apiKey").and_then(Value::as_str).filter(|k| !k.is_empty()).map(String::from)
}

/// `resolveBaseURL`: the default without one; a configured one trimmed of whitespace and trailing slashes, and only
/// when it is an http(s) URL.
pub fn resolve_base_url(input: Option<&Value>) -> Option<String> {
    let Some(input) = input.and_then(Value::as_str).filter(|s| !s.trim().is_empty()) else {
        return Some(OPENROUTER_BASE_URL.to_string());
    };
    let trimmed = input.trim().trim_end_matches('/').to_string();
    let parsed = url::Url::parse(&trimmed).ok()?;
    matches!(parsed.scheme(), "http" | "https").then_some(trimmed)
}

/// `configKey`: what in the settings changes OpenRouter's answer.
fn config_key(settings: &Map<String, Value>) -> String {
    let api_key = configured_api_key(settings).map(|k| fingerprint(&k)).unwrap_or_default();
    format!("{}:{api_key}", resolve_base_url(settings.get("baseURL")).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    // provider-chatgpt.test.ts: the account's tiers decide its speeds.
    #[test]
    fn allows_listed_models_and_only_the_speeds_the_account_offers() {
        let listed: BTreeMap<String, Vec<String>> =
            [("gpt-6.2-sol".to_string(), vec!["priority".to_string()]), ("gpt-6.2".to_string(), vec![])].into_iter().collect();
        assert!(oc_ai::catalog::openai::account_allows(&listed, "gpt-6.2-sol", "gpt-6.2-sol"));
        assert!(oc_ai::catalog::openai::account_allows(&listed, "gpt-6.2-sol-fast", "gpt-6.2-sol"));
        assert!(!oc_ai::catalog::openai::account_allows(&listed, "gpt-6.2-sol-ultrafast", "gpt-6.2-sol"));
        assert!(!oc_ai::catalog::openai::account_allows(&listed, "gpt-6.2-sol-pro", "gpt-6.2-sol"));
        assert!(!oc_ai::catalog::openai::account_allows(&listed, "gpt-6.2-fast", "gpt-6.2"));
        assert!(!oc_ai::catalog::openai::account_allows(&listed, "gpt-5", "gpt-5"));
    }

    #[test]
    fn decodes_the_account_list() {
        let body = json!({"models": [
            {"slug": "a", "visibility": "list", "supported_in_api": true, "service_tiers": [{"id": "ultrafast"}, {"id": "priority"}]},
            {"slug": "hidden", "visibility": "hide", "supported_in_api": true},
            {"slug": "app-only", "visibility": "list", "supported_in_api": false},
        ]});
        let listed = decode_chatgpt(&body).unwrap().unwrap();
        assert_eq!(listed.into_iter().collect::<Vec<_>>(), [("a".to_string(), vec!["priority".to_string(), "ultrafast".to_string()])]);
        assert!(decode_chatgpt(&json!({"models": [{"slug": "x", "visibility": "hide", "supported_in_api": true}]})).unwrap().is_err());
        assert!(decode_chatgpt(&json!({"models": [{"slug": 1}]})).is_none());
    }

    #[test]
    fn resolves_openrouter_base_urls() {
        assert_eq!(resolve_base_url(None).as_deref(), Some(OPENROUTER_BASE_URL));
        assert_eq!(resolve_base_url(Some(&json!("  "))).as_deref(), Some(OPENROUTER_BASE_URL));
        assert_eq!(resolve_base_url(Some(&json!(" http://127.0.0.1:9/api/v1// "))).as_deref(), Some("http://127.0.0.1:9/api/v1"));
        assert_eq!(resolve_base_url(Some(&json!("ftp://x"))), None);
        assert_eq!(resolve_base_url(Some(&json!("not a url"))), None);
    }
}
