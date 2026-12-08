//! Account model lists on 2.4.5: the Sign in with ChatGPT account's own list (`provider-chatgpt.test.ts` "lets the
//! account's own list replace the models.dev list once it loads", #67469) and OpenRouter's user models
//! (`provider-openrouter.test.ts`, #67375). Every request goes to a local mock on 127.0.0.1.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{OriginalUri, State};
use axum::http::{HeaderMap, StatusCode};
use axum::{Json, Router};
use oc_ai::credentials::CredentialValue;
use oc_ai::credentials::store::CreateCredential;
use oc_config::schema::{Entry, Info};
use oc_core::models::Models;
use oc_core::plugins::Plugins;
use parking_lot::Mutex;
use serde_json::{Value, json};

const KEY: &str = "/loc";
/// 2100-01-01: never refreshed.
const FAR: u64 = 4_102_444_800_000;

#[derive(Default)]
struct Remote {
    /// `(path and query, headers)` of every request.
    requests: Mutex<Vec<(String, HeaderMap)>>,
    status: Mutex<u16>,
    body: Mutex<Value>,
    /// Holds every answer until released, so a test can observe the catalog before a background load lands
    /// (the list loads asynchronously; without the gate that state races the first request).
    gate: Mutex<Option<Arc<tokio::sync::Notify>>>,
}

async fn serve(remote: Arc<Remote>) -> String {
    async fn answer(State(remote): State<Arc<Remote>>, uri: OriginalUri, headers: HeaderMap) -> (StatusCode, Json<Value>) {
        let path = uri.0.path_and_query().map(|p| p.as_str().to_string()).unwrap_or_default();
        // The answer is read before the request shows, so a test that sees the request may change the next answer.
        let status = StatusCode::from_u16(*remote.status.lock()).unwrap();
        let body = remote.body.lock().clone();
        remote.requests.lock().push((path, headers));
        let gate = remote.gate.lock().clone();
        if let Some(gate) = gate {
            gate.notified().await;
        }
        (status, Json(body))
    }
    *remote.status.lock() = 200;
    let app = Router::new().fallback(answer).with_state(remote);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

struct Env {
    _home: tempfile::TempDir,
    models: Arc<Models>,
    plugins: Arc<Plugins>,
}

fn setup() -> Env {
    let home = tempfile::tempdir().unwrap();
    // SAFETY: every test of this binary sets the same values.
    unsafe {
        std::env::set_var("OPENCODE_DISABLE_MODELS_FETCH", "1");
        std::env::set_var("OPENCODE_TEST_HOME", home.path());
        for name in ["OPENAI_API_KEY", "OPENROUTER_API_KEY", "OPENCODE_API_KEY", "GITHUB_TOKEN", "COPILOT_GITHUB_TOKEN"] {
            std::env::remove_var(name);
        }
    }
    let root = home.path();
    let global = Arc::new(oc_util::Global {
        home: root.to_path_buf(),
        data: root.join("data"),
        cache: root.join("cache"),
        config: root.join("config"),
        state: root.join("state"),
        tmp: root.join("tmp"),
        bin: root.join("cache/bin"),
        log: root.join("data/log"),
        repos: root.join("data/repos"),
    });
    let db = oc_storage::Database::memory().unwrap();
    let bus = oc_core::bus::Bus::new(db.clone());
    let models = Arc::new(Models::new(db.clone(), bus.clone(), "latest", "1.2.3"));
    let plugins = Plugins::new(global, db, bus, "1.2.3");
    models.set_plugins(plugins.clone());
    Env { _home: home, models, plugins }
}

fn entries(config: Value) -> Vec<Entry> {
    vec![Entry::document(None, Info::from_value(&config).expect("config document"))]
}

async fn create(env: &Env, integration: &str, value: CredentialValue) {
    let store = env.models.integrations.store();
    let input = CreateCredential { id: None, integration_id: integration.into(), value, label: None, activate: Some(true) };
    store.create(input).await.unwrap();
}

async fn ids(env: &Env, config: &[Entry], provider: &str) -> Vec<String> {
    let catalog = env.models.catalog_at(config, Some(KEY)).await.unwrap();
    let mut ids: Vec<String> = catalog.provider_models(provider).into_iter().map(|m| m.id.clone()).collect();
    ids.sort();
    ids
}

/// Builds the catalog until `provider`'s models are `want` (the lists load in the background), for up to a minute.
async fn until(env: &Env, config: &[Entry], provider: &str, want: &[&str]) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let now = ids(env, config, provider).await;
        if now == want {
            return;
        }
        assert!(Instant::now() < deadline, "still {now:?}, want {want:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Waits until the mock has seen `count` requests, for up to a minute.
async fn requests(remote: &Remote, count: usize) -> Vec<(String, HeaderMap)> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let seen = remote.requests.lock().clone();
        if seen.len() >= count {
            return seen;
        }
        assert!(Instant::now() < deadline, "{} of {count} requests", seen.len());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_chatgpt_accounts_own_list_replaces_the_models_dev_list_once_it_loads() {
    let env = setup();
    let remote = Arc::new(Remote::default());
    let base = serve(remote.clone()).await;
    env.plugins.account_models.set_chatgpt_resource(&format!("{base}/v1"));
    *remote.body.lock() = json!({"models": [
        {"slug": "gpt-5.6-sol", "visibility": "list", "supported_in_api": true, "service_tiers": [{"id": "priority"}]},
        {"slug": "gpt-6.1-sol", "visibility": "hide", "supported_in_api": true},
        {"slug": "gpt-5.4", "visibility": "list", "supported_in_api": false},
    ]});
    // Hold the answer: the account's list stands in for models.dev's only until the first load, which starts
    // with the location's first build. The gate makes the interim state deterministic instead of racing it.
    let gate = Arc::new(tokio::sync::Notify::new());
    *remote.gate.lock() = Some(gate.clone());
    create(
        &env,
        "openai",
        CredentialValue::Oauth {
            method_id: "chatgpt-token-sharing".into(),
            refresh: "refresh".into(),
            access: "chatgpt-token".into(),
            expires: FAR,
            metadata: json!({"clientID": "oaiapp_issued"}).as_object().cloned(),
        },
    )
    .await;
    let config = entries(json!({}));
    let before = ids(&env, &config, "openai").await;
    assert!(before.iter().any(|id| id == "gpt-6.1-sol"), "{before:?}");
    gate.notify_one();

    // Only the listed model is left; a fast variant of it would stay, as the account offers the priority tier.
    let catalog = env.models.catalog_at(&config, Some(KEY)).await.unwrap();
    let mut want: Vec<String> = catalog
        .provider_models("openai")
        .into_iter()
        .filter(|m| m.id == "gpt-5.6-sol" || (m.model_id == "gpt-5.6-sol" && m.id.ends_with("-fast")))
        .map(|m| m.id.clone())
        .collect();
    want.sort();
    let want: Vec<&str> = want.iter().map(String::as_str).collect();
    until(&env, &config, "openai", &want).await;
    let seen = requests(&remote, 1).await;
    assert_eq!(seen[0].0, "/v1/models");
    assert_eq!(header(&seen[0].1, "authorization"), Some("Bearer chatgpt-token"));
    assert!(header(&seen[0].1, "user-agent").is_some_and(|ua| !ua.is_empty()));
}

/// Two `openrouter` models of the catalog, read with no list loaded yet.
async fn openrouter_models(env: &Env, config: &[Entry]) -> (Vec<String>, String, String) {
    let all = ids(env, config, "openrouter").await;
    assert!(all.len() >= 2, "{all:?}");
    let (first, second) = (all[0].clone(), all[1].clone());
    (all, first, second)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn filters_openrouter_models_via_models_user_while_keeping_catalog_metadata() {
    let env = setup();
    let remote = Arc::new(Remote::default());
    let base = serve(remote.clone()).await;
    let config = entries(json!({"providers": {"openrouter": {"settings": {"baseURL": format!("{base}/api/v1")}}}}));
    // Read the catalog before the credential exists, so no list has loaded.
    let (all, kept, _) = openrouter_models(&env, &config).await;
    let name = env.models.catalog_at(&config, Some(KEY)).await.unwrap().model("openrouter", &kept).unwrap().name.clone();
    *remote.body.lock() = json!({"data": [{"id": kept}, {"id": 42}, {"id": ""}, {"id": "not/in-the-catalog"}]});
    create(&env, "openrouter", CredentialValue::Key { key: "sk-or-test".into(), metadata: None }).await;
    until(&env, &config, "openrouter", &[kept.as_str()]).await;
    assert!(all.len() > 1);

    let seen = requests(&remote, 1).await;
    let (path, headers) = &seen[0];
    assert_eq!(path, "/api/v1/models/user?output_modalities=all");
    assert_eq!(header(headers, "authorization"), Some("Bearer sk-or-test"));
    assert_eq!(header(headers, "accept"), Some("application/json"));
    assert_eq!(header(headers, "http-referer"), Some("https://opencode.ai/"));
    assert_eq!(header(headers, "x-title"), Some("opencode"));
    assert!(header(headers, "user-agent").is_some_and(|ua| !ua.is_empty()));
    let catalog = env.models.catalog_at(&config, Some(KEY)).await.unwrap();
    assert_eq!(catalog.model("openrouter", &kept).unwrap().name, name);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn does_not_fetch_openrouter_models_without_credentials() {
    let env = setup();
    let remote = Arc::new(Remote::default());
    let base = serve(remote.clone()).await;
    let config = entries(json!({"providers": {"openrouter": {"settings": {"baseURL": format!("{base}/api/v1")}}}}));
    ids(&env, &config, "openrouter").await;
    // Nothing to wait for: give a load that should not happen time to show up.
    tokio::time::sleep(Duration::from_millis(500)).await;
    ids(&env, &config, "openrouter").await;
    assert!(remote.requests.lock().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uses_the_configured_base_url_and_api_key_and_refreshes_when_they_change() {
    let env = setup();
    let remote = Arc::new(Remote::default());
    let base = serve(remote.clone()).await;
    let config = |path: &str, key: &str| {
        entries(json!({"providers": {"openrouter": {"settings": {"baseURL": format!("{base}{path}"), "apiKey": key}}}}))
    };
    let first = config("/eu/api/v1/", "cfg-key-1");
    *remote.status.lock() = 403;
    let (_, a, b) = openrouter_models(&env, &first).await;
    requests(&remote, 1).await;
    *remote.status.lock() = 200;
    *remote.body.lock() = json!({"data": [{"id": a}]});
    // A changed key refreshes at once; the first load failed, so the full catalog stood until now.
    let first = config("/eu/api/v1", "cfg-key-1b");
    until(&env, &first, "openrouter", &[a.as_str()]).await;
    let seen = requests(&remote, 2).await;
    assert_eq!(seen[0].0, "/eu/api/v1/models/user?output_modalities=all");
    assert_eq!(header(&seen[0].1, "authorization"), Some("Bearer cfg-key-1"));
    assert_eq!(header(&seen[1].1, "authorization"), Some("Bearer cfg-key-1b"));

    *remote.body.lock() = json!({"data": [{"id": b}]});
    let second = config("/us/api/v1", "cfg-key-2");
    until(&env, &second, "openrouter", &[b.as_str()]).await;
    let seen = remote.requests.lock().clone();
    let (path, headers) = seen.last().unwrap();
    assert_eq!(path, "/us/api/v1/models/user?output_modalities=all");
    assert_eq!(header(headers, "authorization"), Some("Bearer cfg-key-2"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn falls_back_to_the_unfiltered_catalog_when_models_user_fails() {
    let env = setup();
    let remote = Arc::new(Remote::default());
    let base = serve(remote.clone()).await;
    let config = entries(json!({"providers": {"openrouter": {"settings": {"baseURL": format!("{base}/api/v1")}}}}));
    let (all, _, _) = openrouter_models(&env, &config).await;
    *remote.status.lock() = 401;
    *remote.body.lock() = json!({"error": {"message": "No auth credentials found"}});
    create(&env, "openrouter", CredentialValue::Key { key: "bad-key".into(), metadata: None }).await;
    // The credential switch reloads; its failed answer leaves the catalog whole.
    requests(&remote, 1).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(ids(&env, &config, "openrouter").await, all);
}
