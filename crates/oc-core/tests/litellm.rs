//! LiteLLM (#68347, `packages/core/test/plugin/provider-litellm.test.ts`): with the `litellm` flag on, the
//! plugin discovers the proxy's chat models from config on the first catalog build — limits, capabilities and
//! cost from `/v1/model/info`, with a `/v1/models` fallback — and leaves a hand-written provider alone while
//! the flag is off. Every request goes to a local mock proxy that refuses unauthenticated calls.

use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
use axum::{Json, Router};
use oc_core::models::Models;
use oc_core::plugins::Plugins;
use parking_lot::Mutex;
use serde_json::{json, Value};

const KEY: &str = "/loc";

#[derive(Default)]
struct Api {
    /// `(path, authorization, x-tenant)` of every request.
    requests: Mutex<Vec<(String, Option<String>, Option<String>)>>,
    /// Answer `/v1/model/info` with the plain model list, like a gateway in front of the proxy.
    gateway: Mutex<bool>,
}

fn model_info() -> Value {
    json!({"data": [
        {"model_name": "claude-sonnet", "litellm_params": {"model": "anthropic/claude-sonnet-4-5-20250929"},
         "model_info": {"max_input_tokens": 200000, "max_output_tokens": 64000, "input_cost_per_token": 0.000003,
          "cache_creation_input_token_cost": 0.00000375, "cache_read_input_token_cost": 3e-7, "output_cost_per_token": 0.000015,
          "mode": "chat", "supports_vision": true, "supports_function_calling": true, "supports_pdf_input": true, "supports_reasoning": true}},
        {"model_name": "stub-chat", "litellm_params": {"model": "openai/stub-model"},
         "model_info": {"input_cost_per_token": 0.000001, "max_input_tokens": 65536, "max_output_tokens": 8192,
          "supports_function_calling": true, "output_cost_per_token": 0.000002}},
        {"model_name": "bare-custom", "litellm_params": {"model": "openai/some-unknown-model"}, "model_info": {}},
        {"model_name": "text-embedding", "litellm_params": {"model": "openai/text-embedding-3-small"},
         "model_info": {"max_input_tokens": 8191, "mode": "embedding"}},
        {"model_name": "whisper", "litellm_params": {"model": "openai/whisper-1"}, "model_info": {"mode": "audio_transcription"}},
        {"model_name": "stub-chat", "litellm_params": {"model": "openai/stub-model-b"},
         "model_info": {"max_input_tokens": 32768, "max_output_tokens": 4096, "supports_function_calling": true}},
        {"litellm_params": {"model": "openai/nameless"}},
        {"model_name": "bad-limit", "model_info": {"max_input_tokens": "lots"}},
    ]})
}

fn models_list() -> Value {
    json!({"data": [
        {"id": "stub-chat", "object": "model", "max_input_tokens": 65536, "max_output_tokens": 8192},
        {"id": "claude-sonnet", "object": "model", "mode": "chat", "max_input_tokens": 200000, "max_output_tokens": 64000},
    ], "object": "list"})
}

async fn serve(api: Arc<Api>) -> String {
    async fn guard(api: &Arc<Api>, headers: &HeaderMap, path: &str) -> Result<(), (StatusCode, Json<Value>)> {
        let authorization = headers.get("authorization").and_then(|v| v.to_str().ok()).map(String::from);
        let tenant = headers.get("x-tenant").and_then(|v| v.to_str().ok()).map(String::from);
        api.requests.lock().push((path.into(), authorization.clone(), tenant));
        if authorization.as_deref() == Some("Bearer sk-key") {
            Ok(())
        } else {
            Err((StatusCode::UNAUTHORIZED, Json(json!({"error": {"message": "No api key passed in."}}))))
        }
    }
    async fn info(State(api): State<Arc<Api>>, headers: HeaderMap) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
        guard(&api, &headers, "/v1/model/info").await?;
        Ok(Json(if *api.gateway.lock() { models_list() } else { model_info() }))
    }
    async fn models(State(api): State<Arc<Api>>, headers: HeaderMap) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
        guard(&api, &headers, "/v1/models").await?;
        Ok(Json(models_list()))
    }
    let app = Router::new().route("/v1/model/info", get(info)).route("/v1/models", get(models)).with_state(api);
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

async fn setup() -> Env {
    let home = tempfile::tempdir().unwrap();
    // SAFETY: every test of this binary sets the same values, before any client reads them.
    unsafe {
        std::env::set_var("OPENCODE_DISABLE_MODELS_FETCH", "1");
        std::env::set_var("OPENCODE_TEST_HOME", home.path());
        std::env::remove_var("OPENCODE_FLAGS");
        std::env::remove_var("LITELLM_API_KEY");
        std::env::remove_var("LITELLM_PROXY_API_KEY");
        std::env::remove_var("LITELLM_BASE_URL");
        std::env::remove_var("LITELLM_PROXY_URL");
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
    models.integrations_for(Some(KEY));
    Env { _home: home, models, plugins }
}

fn doc(text: &str) -> oc_config::Entry {
    oc_config::Entry::Document {
        path: None,
        info: oc_config::load::parse_info(text, "test").unwrap(),
        integration: None,
        wellknown: None,
    }
}

#[tokio::test]
async fn discovers_the_proxys_chat_models_from_config() {
    let api = Arc::new(Api::default());
    let base = serve(api.clone()).await;
    let env = setup().await;
    // Config's own plugin applies the provider after this one starts, so the first discovery authenticates
    // from config directly: its settings key and headers ride the request.
    let entries = vec![doc(&format!(
        r#"{{"experimental": {{"litellm": true}}, "providers": {{"litellm": {{"settings": {{"baseURL": "{base}/v1", "apiKey": "sk-key"}}, "headers": {{"X-Tenant": "engineering"}}}}}}}}"#
    ))];
    let catalog = env.models.catalog_at(&entries, Some(KEY)).await.unwrap();

    let requests = api.requests.lock().clone();
    assert_eq!(requests[0].0, "/v1/model/info");
    assert_eq!(requests[0].1.as_deref(), Some("Bearer sk-key"));
    assert_eq!(requests[0].2.as_deref(), Some("engineering"));

    let record = catalog.record("litellm").expect("litellm provider");
    assert_eq!(record.provider.name, "LiteLLM");
    assert_eq!(record.provider.package, "@opencode/ai/providers/openai-compatible");
    assert_eq!(record.provider.integration_id.as_deref(), Some("litellm"));
    assert_eq!(record.provider.activation, oc_ai::catalog::Activation::Enabled);
    assert_eq!(record.provider.settings.as_ref().unwrap()["baseURL"], json!(format!("{base}/v1")));
    assert_eq!(record.provider.settings.as_ref().unwrap()["provider"], json!("litellm"));

    let claude = &record.models["claude-sonnet"];
    assert_eq!(claude.capabilities.tools, true);
    assert_eq!(claude.capabilities.input, ["text", "image", "pdf"]);
    assert_eq!(claude.capabilities.output, ["text"]);
    assert_eq!((claude.limit.context, claude.limit.output), (200_000, 64_000));
    assert_eq!(claude.cost.len(), 1);
    assert_eq!(
        (claude.cost[0].input, claude.cost[0].output, claude.cost[0].cache.read, claude.cost[0].cache.write),
        (3.0, 15.0, 0.3, 3.75)
    );
    assert_eq!(claude.compatibility.as_ref().and_then(|c| c.cache_format.as_deref()), Some("anthropic"));
    let variants: Vec<&str> = claude.variants.iter().map(|v| v.id.as_str()).collect();
    assert_eq!(variants, ["low", "medium", "high"]);

    // Two deployments share this name: the smaller limits win, and without cache prices cached tokens are
    // priced as input rather than as free.
    let stub = &record.models["stub-chat"];
    assert_eq!((stub.limit.context, stub.limit.output), (32_768, 4_096));
    assert_eq!((stub.cost[0].input, stub.cost[0].output, stub.cost[0].cache.read, stub.cost[0].cache.write), (1.0, 2.0, 1.0, 1.0));

    let bare = &record.models["bare-custom"];
    assert_eq!(bare.capabilities.tools, false);
    assert_eq!(bare.capabilities.input, ["text"]);
    assert!(bare.cost.is_empty());

    // Embedding, transcription and malformed entries are left out.
    let mut ids: Vec<&str> = record.models.keys().map(String::as_str).collect();
    ids.sort();
    assert_eq!(ids, ["bare-custom", "claude-sonnet", "stub-chat"]);

    // The browser sign-in is offered while the flag is on.
    let integrations = env.models.integrations_for(Some(KEY));
    let kinds: Vec<String> = integrations.methods("litellm").iter().map(|m| m.to_json()["type"].as_str().unwrap().to_string()).collect();
    assert!(kinds.contains(&"oauth".to_string()), "{kinds:?}");
}

#[tokio::test]
async fn falls_back_to_the_model_list_behind_a_gateway() {
    let api = Arc::new(Api::default());
    *api.gateway.lock() = true;
    let base = serve(api.clone()).await;
    let env = setup().await;
    let entries = vec![doc(&format!(
        r#"{{"experimental": {{"litellm": true}}, "providers": {{"litellm": {{"settings": {{"baseURL": "{base}", "apiKey": "sk-key"}}}}}}}}"#
    ))];
    let catalog = env.models.catalog_at(&entries, Some(KEY)).await.unwrap();
    let record = catalog.record("litellm").expect("litellm provider");
    let claude = &record.models["claude-sonnet"];
    assert_eq!(claude.capabilities.tools, false);
    assert_eq!(claude.capabilities.input, ["text"]);
    assert_eq!((claude.limit.context, claude.limit.output), (200_000, 64_000));

    let mut ids: Vec<&str> = record.models.keys().map(String::as_str).collect();
    ids.sort();
    assert_eq!(ids, ["claude-sonnet", "stub-chat"]);
    let paths: Vec<String> = api.requests.lock().iter().map(|r| r.0.clone()).collect();
    assert_eq!(paths, ["/v1/model/info", "/v1/models"]);
}

#[tokio::test]
async fn a_hand_written_provider_is_left_alone_while_the_flag_is_off() {
    let api = Arc::new(Api::default());
    let base = serve(api.clone()).await;
    let env = setup().await;
    let entries = vec![doc(&format!(
        r#"{{"experimental": {{"litellm": false}}, "providers": {{"litellm": {{"package": "@opencode/ai/providers/openai-compatible", "settings": {{"baseURL": "{base}", "apiKey": "sk-key"}}, "models": {{"hand-listed": {{}}}}}}}}}}"#
    ))];
    let catalog = env.models.catalog_at(&entries, Some(KEY)).await.unwrap();

    // The plugin never ran: no discovery, and no browser sign-in method (models.dev may still offer key/env).
    assert!(api.requests.lock().is_empty());
    let integrations = env.models.integrations_for(Some(KEY));
    assert!(
        integrations.methods("litellm").iter().all(|m| m.kind() != "oauth"),
        "{:?}",
        integrations.methods("litellm")
    );

    let record = catalog.record("litellm").expect("hand-written provider");
    assert!(record.models.contains_key("hand-listed"));
    assert!(!record.models.contains_key("claude-sonnet"));
}
