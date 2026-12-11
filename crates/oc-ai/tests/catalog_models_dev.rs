//! Port of `packages/core/test/models.test.ts` and `packages/core/test/plugin/models-dev.test.ts` (2.2.2:
//! models.dev v2 catalog).

use async_trait::async_trait;
use oc_ai::catalog::models_dev::{
    body_digest, bundled, cache_key, compile_snapshot, decode_catalog, decode_compiled_snapshot, decode_snapshot,
    decode_snapshot_for_compile, filter_snapshots, gzip_json_base64, integrations, normalize, released, CatalogCache,
    CompiledSnapshot, HttpGet, HttpResponse, IntegrationMethod, MemoryCache, ModelsDev, ModelsDevOptions, Snapshot, CATALOG_PATH,
    COMPILED, DEFAULT_CACHE_KEY,
};
use oc_ai::catalog::plugins::ModelsDevPlugin;
use oc_ai::catalog::registry::{Access, Catalog, CatalogPlugin, ProviderEditor};
use oc_ai::catalog::types::Activation;
use oc_ai::FreeformFormat;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::sync::Arc;

const META_KEY: &str = "models-dev:v5:catalog:meta";
/// The app version upstream's test layer reports (`App.version`), stamped into every v5 entry below.
const CACHE_VERSION: &str = "unknown";

/// A chat model in the models.dev v2 shape, served over one OpenAI-compatible API.
fn source_model(id: &str, extra: Value) -> Value {
    let mut m = json!({
        "id": id, "type": "chat", "name": id, "description": "A model", "release_date": "2026-01-01",
        "modalities": {"input": ["text"], "output": ["text"]},
        "capabilities": {"tools": {"supported": true}, "reasoning": {"supported": false}, "temperature": true},
        "limit": {"context": 128000, "output": 8192},
        "api": {"chat-completions": {
            "base_url": "https://api.example.test/v1",
            "sdk": {"aisdk": "@ai-sdk/openai-compatible", "opencodeai": "@opencode/ai/providers/openai-compatible"}
        }}
    });
    for (k, v) in extra.as_object().unwrap() {
        m[k] = v.clone();
    }
    m
}

fn fixture() -> Value {
    json!({
        "acme": {
            "id": "acme", "name": "Acme", "env": ["ACME_API_KEY"],
            "models": {
                "acme-1": source_model("acme-1", json!({
                    "name": "Acme One",
                    "api": {"chat-completions": {
                        "base_url": "https://api.acme.test/v1",
                        "sdk": {"aisdk": "@ai-sdk/openai-compatible", "opencodeai": "@opencode/ai/providers/openai-compatible"},
                        "compatibility": {"reasoning_field": "vendor_reasoning"}
                    }}
                }))
            }
        }
    })
}

fn zero_cost() -> Value {
    json!([{"input": 0, "output": 0, "cache": {"read": 0, "write": 0}}])
}

fn fixture_snapshot() -> Value {
    json!([{
        "info": {"id": "acme", "name": "Acme", "activation": "auto", "package": "@opencode/ai/providers/openai-compatible", "settings": {"baseURL": "https://api.acme.test/v1"}},
        "models": [{
            "id": "acme-1", "modelID": "acme-1", "providerID": "acme", "type": "chat", "name": "Acme One",
            "compatibility": {"reasoningField": "vendor_reasoning"},
            "settings": {"provider": "acme"},
            "capabilities": {"tools": true, "input": ["text"], "output": ["text"], "temperature": true},
            "variants": [], "time": {"released": 1767225600000i64},
            "cost": zero_cost(),
            "status": "active", "enabled": true, "limit": {"context": 128000, "output": 8192}
        }],
        "environment": ["ACME_API_KEY"]
    }])
}

fn fixture2() -> Value {
    json!({
        "beta": {
            "id": "beta", "name": "Beta", "env": ["BETA_API_KEY"],
            "models": {
                "beta-1": source_model("beta-1", json!({
                    "name": "Beta One", "release_date": "2026-02-01",
                    "capabilities": {"tools": {"supported": false}, "reasoning": {"supported": false}, "temperature": false},
                    "limit": {"context": 64000, "output": 4096}
                }))
            }
        }
    })
}

fn fixture2_snapshot() -> Value {
    json!([{
        "info": {"id": "beta", "name": "Beta", "activation": "auto", "package": "@opencode/ai/providers/openai-compatible", "settings": {"baseURL": "https://api.example.test/v1"}},
        "models": [{
            "id": "beta-1", "modelID": "beta-1", "providerID": "beta", "type": "chat", "name": "Beta One",
            "settings": {"provider": "beta"},
            "capabilities": {"tools": false, "input": ["text"], "output": ["text"], "temperature": false},
            "variants": [], "time": {"released": 1769904000000i64},
            "cost": zero_cost(),
            "status": "active", "enabled": true, "limit": {"context": 64000, "output": 4096}
        }],
        "environment": ["BETA_API_KEY"]
    }])
}

fn to_json(data: &[Snapshot]) -> Value {
    Value::Array(
        data.iter()
            .map(|s| json!({"info": s.info, "models": s.models, "environment": s.environment}))
            .collect(),
    )
}

#[derive(Debug, Clone, PartialEq)]
struct Call {
    url: String,
    user_agent: String,
    if_none_match: Option<String>,
}

struct MockHttp {
    status: Mutex<u16>,
    body: Mutex<String>,
    etag: Mutex<Option<String>>,
    calls: Mutex<Vec<Call>>,
}

impl MockHttp {
    fn new(body: &Value, status: u16) -> Arc<Self> {
        Arc::new(Self {
            status: Mutex::new(status),
            body: Mutex::new(body.to_string()),
            etag: Mutex::new(None),
            calls: Mutex::new(vec![]),
        })
    }
    fn calls(&self) -> Vec<Call> {
        self.calls.lock().clone()
    }
}

#[async_trait]
impl HttpGet for MockHttp {
    async fn get(&self, url: &str, user_agent: &str, if_none_match: Option<&str>) -> Result<HttpResponse, String> {
        self.calls.lock().push(Call {
            url: url.to_string(),
            user_agent: user_agent.to_string(),
            if_none_match: if_none_match.map(String::from),
        });
        let status = *self.status.lock();
        let body = if status == 304 { String::new() } else { self.body.lock().clone() };
        Ok(HttpResponse { status, body, etag: self.etag.lock().clone() })
    }
}

struct FailingWrite(MemoryCache);

#[async_trait]
impl CatalogCache for FailingWrite {
    async fn get(&self, key: &str) -> Option<Value> {
        self.0.get(key).await
    }
    async fn set(&self, _: &str, _: Value) -> Result<(), String> {
        Err("Failed query: insert into \"kv\"".into())
    }
    async fn remove(&self, key: &str) {
        self.0.remove(key).await
    }
}

fn options(fetch: bool, snapshot: bool) -> ModelsDevOptions {
    ModelsDevOptions {
        fetch,
        snapshot,
        user_agent: "opencode/test/1.0.0/opencode".into(),
        app_version: CACHE_VERSION.into(),
        ..Default::default()
    }
}

fn now() -> f64 {
    chrono::Utc::now().timestamp_millis() as f64
}

fn compiled_for_text(text: &str) -> CompiledSnapshot {
    let (snapshots, date_costs) = decode_snapshot_for_compile(text).unwrap();
    compile_snapshot(&snapshots, &date_costs).unwrap()
}

async fn write_cache_text(cache: &MemoryCache, text: &str, updated_at: f64) {
    let compiled = compiled_for_text(text);
    let (base, date_costs) = (compiled.base, compiled.date_costs);
    cache
        .set(
            DEFAULT_CACHE_KEY,
            json!({"updatedAt": updated_at, "digest": body_digest(text), "version": CACHE_VERSION, "base": base, "dateCosts": date_costs}),
        )
        .await
        .unwrap();
}

async fn write_cache(cache: &MemoryCache, data: &Value, updated_at: f64) {
    write_cache_text(cache, &data.to_string(), updated_at).await
}

async fn cached(data: &Value) -> Vec<Snapshot> {
    let cache = Arc::new(MemoryCache::default());
    write_cache(&cache, data, now()).await;
    let service = ModelsDev::new(options(false, true), cache, MockHttp::new(&fixture(), 200));
    service.get().await.unwrap().as_ref().clone()
}

#[test]
fn cache_keys_and_dates() {
    assert_eq!(cache_key("https://models.opencode.ai"), "models-dev:v5:catalog");
    assert_eq!(cache_key("https://example.com"), format!("models-dev:v5:catalog:{}", oc_util::hash::fast("https://example.com")));
    assert_eq!(CATALOG_PATH, "/experimental/v2.0/api.json?type=chat,decision,image,video,realtime,embedding,transcription&include=openai-codex,openai-chatgpt");
    assert_eq!(released("2026-01-01"), 1767225600000.0);
    assert_eq!(released("2025-02"), 1738368000000.0);
    assert_eq!(released("bogus"), 0.0);
}

#[tokio::test]
async fn get_returns_normalized_snapshots_from_cache() {
    let cache = Arc::new(MemoryCache::default());
    write_cache(&cache, &fixture(), now()).await;
    let http = MockHttp::new(&fixture(), 200);
    let service = ModelsDev::new(options(false, true), cache.clone(), http.clone());
    assert_eq!(to_json(&service.get().await.unwrap()), fixture_snapshot());
    assert!(http.calls().is_empty());
}

#[tokio::test]
async fn removes_the_unversioned_v1_and_the_v2_v3_and_v4_cache_rows_at_startup() {
    let cache = Arc::new(MemoryCache::default());
    for old in ["models-dev:catalog", "models-dev:v2:catalog", "models-dev:v3:catalog", "models-dev:v4:catalog"] {
        cache.set(old, json!({"updatedAt": 1, "body": "{}"})).await.unwrap();
        cache.set(&format!("{old}:meta"), json!({"updatedAt": 1})).await.unwrap();
    }
    let mirror = format!("models-dev:catalog:{}", oc_util::hash::fast("https://mirror.example"));
    cache.set(&mirror, json!({"updatedAt": 1, "body": "{}"})).await.unwrap();
    write_cache(&cache, &fixture(), now()).await;
    let service = ModelsDev::new(options(false, true), cache.clone(), MockHttp::new(&fixture(), 200));
    service.get().await.unwrap();
    assert!(cache.get("models-dev:catalog").await.is_none());
    assert!(cache.get("models-dev:catalog:meta").await.is_none());
    assert!(cache.get("models-dev:v2:catalog").await.is_none());
    assert!(cache.get("models-dev:v2:catalog:meta").await.is_none());
    assert!(cache.get("models-dev:v3:catalog").await.is_none());
    assert!(cache.get("models-dev:v3:catalog:meta").await.is_none());
    assert!(cache.get("models-dev:v4:catalog").await.is_none());
    assert!(cache.get("models-dev:v4:catalog:meta").await.is_none());
    // Only the rows of this service's source go.
    assert!(cache.get(&mirror).await.is_some());
    assert!(cache.get(DEFAULT_CACHE_KEY).await.is_some());
    let mut opts = options(false, true);
    opts.url = Some("https://mirror.example".into());
    ModelsDev::new(opts, cache.clone(), MockHttp::new(&fixture(), 200)).refresh(false).await;
    assert!(cache.get(&mirror).await.is_none());
}

#[tokio::test]
async fn takes_each_models_package_from_its_first_api_and_skips_urls_packages_build_themselves() {
    let azure_api = |protocol: &str, opencodeai: &str| {
        json!({protocol: {"base_url": "https://${AZURE_RESOURCE_NAME}.openai.azure.com/openai/v1", "sdk": {"aisdk": "@ai-sdk/azure", "opencodeai": opencodeai}}})
    };
    let mut acme = fixture()["acme"].clone();
    acme["models"]["acme-responses"] = source_model("acme-responses", json!({"api": {
        "responses": {"base_url": "https://api.acme.test/v1", "sdk": {"aisdk": "@ai-sdk/openai", "opencodeai": "@opencode/ai/providers/openai/responses"},
            "capabilities": {"tools": {"freeform": ["text", "future-grammar", "lark"]}}},
        "chat-completions": {"base_url": "https://other.acme.test/v1", "sdk": {"aisdk": "@ai-sdk/openai"}, "capabilities": {"tools": {"freeform": ["regex"]}}}
    }}));
    acme["models"]["acme-fallback"] = source_model("acme-fallback", json!({"api": {"messages": {
        "base_url": "https://claude.acme.test/v1", "sdk": {"aisdk": "@ai-sdk/anthropic"}, "capabilities": {"tools": {"freeform": ["future-grammar"]}}
    }}}));
    let data = json!({
        "acme": acme,
        "azure": {"id": "azure", "name": "Azure", "env": ["AZURE_RESOURCE_NAME", "AZURE_API_KEY"], "models": {
            "gpt-5": source_model("gpt-5", json!({"api": azure_api("responses", "@opencode/ai/providers/azure/responses")})),
            "custom-chat": source_model("custom-chat", json!({"api": azure_api("chat-completions", "@opencode/ai/providers/azure/chat")})),
            "claude": source_model("claude", json!({"api": {"messages": {"base_url": "https://${AZURE_RESOURCE_NAME}.services.ai.azure.com/anthropic/v1", "sdk": {"aisdk": "@ai-sdk/anthropic", "opencodeai": "@opencode/ai/providers/anthropic-compatible"}}}})),
        }}
    });
    let result = cached(&data).await;
    let model = |p: usize, id: &str| result[p].models.iter().find(|m| m.id == id).unwrap().clone();
    assert_eq!(model(0, "acme-responses").package.as_deref(), Some("@opencode/ai/providers/openai/responses"));
    assert!(model(0, "acme-responses").settings.is_none());
    // The selected API's freeform formats, without the ones this version doesn't know (2.3.0).
    assert_eq!(model(0, "acme-responses").capabilities.freeform, Some(vec![FreeformFormat::Text, FreeformFormat::Lark]));
    assert_eq!(model(0, "acme-1").capabilities.freeform, None);
    // Without an opencode package, the AI SDK package maps to the native one as before.
    assert_eq!(model(0, "acme-fallback").package.as_deref(), Some("@opencode/ai/providers/anthropic"));
    assert_eq!(model(0, "acme-fallback").capabilities.freeform, Some(vec![]));
    assert_eq!(Value::Object(model(0, "acme-fallback").settings.unwrap()), json!({"baseURL": "https://claude.acme.test/v1"}));
    assert_eq!(result[1].info.package, "@opencode/ai/providers/azure/responses");
    assert!(result[1].info.settings.is_none());
    assert_eq!(model(1, "gpt-5").package, None);
    assert!(model(1, "gpt-5").settings.is_none());
    assert_eq!(model(1, "custom-chat").package.as_deref(), Some("@opencode/ai/providers/azure/chat"));
    assert!(model(1, "custom-chat").settings.is_none());
    assert_eq!(
        Value::Object(model(1, "claude").settings.unwrap()),
        json!({"baseURL": "https://${AZURE_RESOURCE_NAME}.services.ai.azure.com/anthropic/v1", "provider": "azure"})
    );
}

#[tokio::test]
async fn keeps_non_chat_models_with_their_type_maps_mime_modalities_and_skips_malformed_models() {
    let mut acme = fixture()["acme"].clone();
    acme["models"]["acme-image"] = source_model("acme-image", json!({
        "type": "image",
        "modalities": {"input": ["text", "image/png", "application/pdf"], "output": ["image/png", "image/webp"]},
        "api": {
            "chat-completions": {"base_url": "https://api.example.test/v1", "sdk": {"aisdk": "@acme/ai-sdk-provider"}},
            "images": {"base_url": "https://api.example.test/v1", "sdk": {"aisdk": "@acme/ai-sdk-provider", "opencodeai": "@opencode/ai/providers/openai-compatible/images"}}
        },
        "experimental": {"modes": {"fast": {}}},
        "future_field": {"anything": true}
    }));
    acme["models"]["acme-broken"] = json!({"id": "acme-broken", "type": "chat"});
    acme["models"]["acme-sdk-image"] = source_model("acme-sdk-image", json!({"type": "image", "api": {"images": {"base_url": "https://api.example.test/v1", "sdk": {"aisdk": "@acme/ai-sdk-provider"}}}}));
    let result = cached(&json!({"acme": acme})).await;
    let models = &result[0].models;
    assert_eq!(
        models.iter().map(|m| (m.id.as_str(), m.kind.as_deref().unwrap())).collect::<Vec<_>>(),
        [("acme-1", "chat"), ("acme-image", "image"), ("acme-image-fast", "image")]
    );
    assert_eq!(models[1].capabilities.input, ["text", "image", "pdf"]);
    assert_eq!(models[1].capabilities.output, ["image"]);
    assert_eq!(models[1].package.as_deref(), Some("@opencode/ai/providers/openai-compatible/images"));
}

#[tokio::test]
async fn maps_per_token_text_prices_context_tiers_and_mode_multipliers_onto_cost() {
    let data = json!({"acme": {"id": "acme", "name": "Acme", "env": ["ACME_API_KEY"], "models": {
        "acme-1": source_model("acme-1", json!({
            "cost": {
                "text": {
                    "input": {"price": 2, "cache": {"read": 0.2, "write": {"5m": 2.5, "1h": 4}}, "overrides": [
                        {"when": {"context": {"gt": 200000}}, "price": 4, "cache": {"read": 0.4}},
                        {"when": {"service_tier": {"equals": "flex"}}, "price": 1}
                    ]},
                    "output": {"price": 10, "overrides": [{"when": {"context": {"gt": 200000}}, "price": 15}]}
                },
                "image": {"output": {"unit": "image", "price": 0.04}},
                "multipliers": [{"when": {"service_tier": {"equals": "priority"}}, "factor": {"text": 2}}]
            },
            "experimental": {"modes": {"fast": {"service_tier": "priority", "body": {"service_tier": "priority"}}}}
        }))
    }}});
    let result = cached(&data).await;
    let tier = json!({"tier": {"type": "context", "size": 200000}, "input": 4, "output": 15, "cache": {"read": 0.4, "write": 2.5}});
    assert_eq!(
        serde_json::to_value(&result[0].models[0].cost).unwrap(),
        json!([{"input": 2, "output": 10, "cache": {"read": 0.2, "write": 2.5}}, tier])
    );
    assert_eq!(
        serde_json::to_value(&result[0].models[1].cost).unwrap(),
        json!([{"input": 4, "output": 20, "cache": {"read": 0.4, "write": 5}}, tier])
    );
    assert_eq!(serde_json::to_value(&result[0].models[1].body).unwrap(), json!({"service_tier": "priority"}));
}

#[test]
fn skips_apis_whose_opencode_entrypoint_this_build_doesnt_have() {
    let unknown = |path: &str| json!({"base_url": "https://new.acme.test/v1", "sdk": {"opencodeai": format!("@opencode/ai/providers/acme/{path}")}});
    let image = |id: &str, api: Value| source_model(id, json!({"type": "image", "modalities": {"input": ["text"], "output": ["image/png"]}, "api": api}));
    let mut next_api = json!({"new-api": unknown("new-api")});
    for (k, v) in source_model("next", json!({}))["api"].as_object().unwrap() {
        next_api[k] = v.clone();
    }
    let mut acme = fixture()["acme"].clone();
    acme["models"] = json!({
        "next": source_model("next", json!({"api": next_api})),
        "sdk-fallback": source_model("sdk-fallback", json!({"api": {"new-api": {"base_url": "https://claude.acme.test/v1", "sdk": {"aisdk": "@ai-sdk/anthropic", "opencodeai": "@opencode/ai/providers/acme/new-api"}}}})),
        "unknown-only": source_model("unknown-only", json!({"api": {"new-api": unknown("new-api")}})),
        "image-unknown": image("image-unknown", json!({"images": unknown("images")})),
        "image-known": image("image-known", json!({"images": unknown("images"), "openai-images": {"base_url": "https://api.acme.test/v1", "sdk": {"opencodeai": "@opencode/ai/providers/openai-compatible/images"}}})),
    });
    let result = decode_snapshot(&json!({"acme": acme}).to_string()).unwrap();
    let acme = &result[0];
    assert_eq!(acme.models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["next", "sdk-fallback", "image-known"]);
    assert_eq!(acme.info.package, "@opencode/ai/providers/openai-compatible");
    assert_eq!(acme.info.settings.as_ref().unwrap()["baseURL"], "https://api.example.test/v1");
    let model = |id: &str| acme.models.iter().find(|m| m.id == id).unwrap();
    assert_eq!(model("next").package, None);
    assert_eq!(Value::Object(model("next").settings.clone().unwrap()), json!({"provider": "acme"}));
    assert_eq!(model("sdk-fallback").package.as_deref(), Some("@opencode/ai/providers/anthropic"));
    assert_eq!(model("sdk-fallback").settings.as_ref().unwrap()["baseURL"], "https://claude.acme.test/v1");
    assert_eq!(model("image-known").package.as_deref(), Some("@opencode/ai/providers/openai-compatible/images"));
    assert_eq!(model("image-known").settings.as_ref().unwrap()["baseURL"], "https://api.acme.test/v1");
}

#[test]
fn skips_non_chat_models_whose_only_opencode_package_serves_another_type() {
    let api = |opencodeai: &str| json!({"chat-completions": {"base_url": "https://api.acme.test/v1", "sdk": {"opencodeai": opencodeai}}});
    let chat_package = "@opencode/ai/providers/openai-compatible";
    let mut image_api = api(chat_package);
    image_api["images"] = api("@opencode/ai/providers/openai-compatible/images")["chat-completions"].clone();
    let mut acme = fixture()["acme"].clone();
    acme["models"] = json!({
        "chat": source_model("chat", json!({"api": api(chat_package)})),
        "image-chat-only": source_model("image-chat-only", json!({"type": "image", "api": api(chat_package)})),
        "image": source_model("image", json!({"type": "image", "api": image_api})),
        "decision-chat-only": source_model("decision-chat-only", json!({"type": "decision", "api": api(chat_package)})),
        "decision-image-only": source_model("decision-image-only", json!({"type": "decision", "api": api("@opencode/ai/providers/openrouter/images")})),
        "decision": source_model("decision", json!({"type": "decision", "api": api("@opencode/ai/providers/openrouter/decisions")})),
    });
    let result = decode_snapshot(&json!({"acme": acme}).to_string()).unwrap();
    let acme = &result[0];
    assert_eq!(
        acme.models
            .iter()
            .map(|m| (m.id.as_str(), m.kind.as_deref().unwrap(), m.package.clone().unwrap_or_else(|| acme.info.package.clone())))
            .collect::<Vec<_>>(),
        [
            ("chat", "chat", chat_package.to_string()),
            ("image", "image", "@opencode/ai/providers/openai-compatible/images".to_string()),
            ("decision", "decision", "@opencode/ai/providers/openrouter/decisions".to_string()),
        ]
    );
}

#[tokio::test]
async fn drops_model_types_opencode_doesnt_keep() {
    let api = json!({"images": {"base_url": "https://api.acme.test/v1", "sdk": {"opencodeai": "@opencode/ai/providers/openai/images"}}});
    let model = |id: &str, kind: &str| {
        json!({"id": id, "type": kind, "name": id, "release_date": "2026-01-01", "modalities": {"input": ["text"], "output": ["image"]},
               "capabilities": {"tools": {"supported": false}, "reasoning": {"supported": false}}, "api": api})
    };
    let mut veo = model("acme-veo", "video");
    veo["api"] = json!({"videos": {"base_url": "https://api.acme.test/v1", "sdk": {"opencodeai": "@opencode/ai/providers/xai/videos"}}});
    let data = json!({"acme": {"id": "acme", "name": "Acme", "env": ["ACME_API_KEY"], "models": {
        "acme-image": model("acme-image", "image"), "acme-video": model("acme-video", "video"), "acme-veo": veo,
        "acme-embed": model("acme-embed", "embedding")
    }}});
    let result = cached(&data).await;
    // 2.3.1 keeps video models, run through their type's own entrypoint (`/videos`); a video model with only an
    // image entrypoint is skipped.
    assert_eq!(result[0].models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["acme-image", "acme-veo"]);
    let veo = result[0].models.iter().find(|m| m.id == "acme-veo").unwrap();
    assert_eq!(veo.kind.as_deref(), Some("video"));
    assert_eq!(veo.package.as_deref(), Some("@opencode/ai/providers/xai/videos"));
}

#[tokio::test]
async fn skips_api_entries_and_modes_it_cant_read_and_keeps_the_model() {
    let data = json!({"acme": {"id": "acme", "name": "Acme", "env": ["ACME_API_KEY"], "models": {
        "acme-1": {
            "id": "acme-1", "type": "chat", "name": "Acme One", "release_date": "2026-01-01",
            "modalities": {"input": ["text"], "output": ["text"]},
            "capabilities": {"tools": {"supported": true}, "reasoning": {"supported": false}},
            "api": {
                "future": {"url": 42},
                "chat-completions": {"base_url": "https://api.acme.test/v1", "sdk": {"opencodeai": "@opencode/ai/providers/openai-compatible"}}
            },
            "experimental": {"modes": {"future": {"cost": "free"}, "fast": {"body": {"service_tier": "priority"}}}}
        }
    }}});
    let result = cached(&data).await;
    assert_eq!(result[0].info.package, "@opencode/ai/providers/openai-compatible");
    assert_eq!(result[0].info.settings.as_ref().unwrap()["baseURL"], "https://api.acme.test/v1");
    assert_eq!(result[0].models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["acme-1", "acme-1-fast"]);
}

#[tokio::test]
async fn reads_a_models_dev_v1_catalog_by_converting_it_to_v2() {
    let data = json!({"acme": {
        "id": "acme", "name": "Acme", "env": ["ACME_API_KEY"], "npm": "@ai-sdk/openai-compatible", "api": "https://api.acme.test/v1",
        "models": {"acme-1": {
            "id": "acme-1", "name": "Acme One", "release_date": "2026-01-01", "attachment": false, "reasoning": true,
            "reasoning_options": [{"type": "effort", "values": [null, "low", "high"]}, {"type": "budget_tokens", "min": 1024}],
            "temperature": true, "tool_call": true, "interleaved": {"field": "vendor_reasoning"},
            "cost": {"input": 1, "output": 2, "tiers": [{"tier": {"type": "context", "size": 200000}, "input": 3, "output": 4}]},
            "limit": {"context": 128000, "output": 8192}
        }}
    }});
    let result = cached(&data).await;
    let acme = &result[0];
    assert_eq!(acme.info.package, "@opencode/ai/providers/openai-compatible");
    assert_eq!(acme.info.settings.as_ref().unwrap()["baseURL"], "https://api.acme.test/v1");
    let model = &acme.models[0];
    assert_eq!(model.kind.as_deref(), Some("chat"));
    assert_eq!(model.compatibility.as_ref().unwrap().reasoning_field.as_deref(), Some("vendor_reasoning"));
    assert_eq!(model.capabilities.input, ["text"]);
    assert_eq!(model.capabilities.output, ["text"]);
    assert_eq!(model.capabilities.temperature, Some(true));
    assert!(model.capabilities.tools);
    assert_eq!(model.variants.iter().map(|v| v.id.as_str()).collect::<Vec<_>>(), ["low", "high"]);
    assert_eq!(
        model.cost.iter().map(|c| (c.tier.as_ref().map(|t| t.size), c.input, c.output)).collect::<Vec<_>>(),
        [(None, 1.0, 2.0), (Some(200000), 3.0, 4.0)]
    );
}

#[tokio::test]
async fn falls_back_to_api_json_when_a_custom_mirror_has_no_v2_catalog() {
    struct Mirror(Mutex<Vec<String>>);
    #[async_trait]
    impl HttpGet for Mirror {
        async fn get(&self, url: &str, _: &str, _: Option<&str>) -> Result<HttpResponse, String> {
            self.0.lock().push(url.to_string());
            let v1 = url.ends_with("/api.json");
            let body = json!({"beta": {"id": "beta", "name": "Beta", "env": ["BETA_API_KEY"], "npm": "@ai-sdk/openai-compatible",
                "api": "https://api.beta.test/v1", "models": {"beta-1": {"id": "beta-1", "name": "Beta One", "release_date": "2026-02-01",
                "tool_call": true, "limit": {"context": 64000, "output": 4096}}}}});
            Ok(HttpResponse { status: if v1 { 200 } else { 404 }, body: if v1 { body.to_string() } else { String::new() }, etag: None })
        }
    }
    let http = Arc::new(Mirror(Mutex::new(vec![])));
    let mut opts = options(true, false);
    opts.url = Some("https://mirror.example".into());
    let service = ModelsDev::new(opts, Arc::new(MemoryCache::default()), http.clone());
    let result = service.get().await.unwrap();
    assert_eq!(
        *http.0.lock(),
        ["https://mirror.example/experimental/v2.0/api.json?type=chat,decision,image,video,realtime,embedding,transcription&include=openai-codex,openai-chatgpt", "https://mirror.example/api.json"]
    );
    assert_eq!(result[0].models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["beta-1"]);
}

#[tokio::test]
async fn get_returns_empty_without_cache_fetch_or_snapshot() {
    let http = MockHttp::new(&fixture(), 200);
    let service = ModelsDev::new(options(false, false), Arc::new(MemoryCache::default()), http.clone());
    assert!(service.get().await.unwrap().is_empty());
    assert!(http.calls().is_empty());
}

#[tokio::test]
async fn get_falls_back_to_bundled_snapshot() {
    let http = MockHttp::new(&fixture(), 200);
    let service = ModelsDev::new(options(false, true), Arc::new(MemoryCache::default()), http.clone());
    let result = service.get().await.unwrap();
    assert!(result.len() >= 100);
    let anthropic = result.iter().find(|s| s.info.id == "anthropic").unwrap();
    assert!(anthropic.environment.contains(&"ANTHROPIC_API_KEY".to_string()));
    assert_eq!(anthropic.info.package, "@opencode/ai/providers/anthropic");
    assert!(http.calls().is_empty());
}

#[tokio::test]
async fn get_recovers_from_corrupted_cache_by_fetching() {
    let cache = Arc::new(MemoryCache::default());
    cache
        .set(
            DEFAULT_CACHE_KEY,
            json!({"updatedAt": now(), "digest": "bad", "version": CACHE_VERSION, "base": "not-valid-gzip!!!", "dateCosts": []}),
        )
        .await
        .unwrap();
    let http = MockHttp::new(&fixture2(), 200);
    let service = ModelsDev::new(options(true, false), cache.clone(), http.clone());
    assert_eq!(to_json(&service.get().await.unwrap()), fixture2_snapshot());
    let stored = cache.get(DEFAULT_CACHE_KEY).await.unwrap();
    assert!(stored.get("body").is_none());
    assert_eq!(stored["digest"], json!(body_digest(&fixture2().to_string())));
    assert_eq!(stored["version"], json!(CACHE_VERSION));
    assert!(stored["base"].is_string());
    assert!(stored["dateCosts"].is_array());
    let keys: Vec<&String> = stored.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["updatedAt", "digest", "version", "base", "dateCosts"]);
    let meta = cache.get(META_KEY).await.unwrap();
    assert_eq!(meta.as_object().unwrap().keys().collect::<Vec<_>>(), ["updatedAt", "version", "digest"]);
    assert_eq!(meta["version"], json!(CACHE_VERSION));
    assert_eq!(http.calls().len(), 1);
}

#[tokio::test]
async fn get_populates_when_cache_write_fails() {
    let http = MockHttp::new(&fixture2(), 200);
    let cache = Arc::new(FailingWrite(MemoryCache::default()));
    let service = ModelsDev::new(options(true, false), cache.clone(), http.clone());
    assert_eq!(to_json(&service.get().await.unwrap()), fixture2_snapshot());
    assert!(cache.get(DEFAULT_CACHE_KEY).await.is_none());
    assert_eq!(http.calls().len(), 1);
}

#[tokio::test]
async fn uses_default_url_when_configured_url_is_empty() {
    let http = MockHttp::new(&fixture(), 200);
    let mut opts = options(true, false);
    opts.url = Some(String::new());
    let service = ModelsDev::new(opts, Arc::new(MemoryCache::default()), http.clone());
    service.get().await.unwrap();
    assert_eq!(http.calls()[0].url, "https://models.opencode.ai/experimental/v2.0/api.json?type=chat,decision,image,video,realtime,embedding,transcription&include=openai-codex,openai-chatgpt");
    assert_eq!(http.calls()[0].user_agent, "opencode/test/1.0.0/opencode");
}

#[tokio::test]
async fn get_is_single_flight() {
    let http = MockHttp::new(&fixture(), 200);
    let service = Arc::new(ModelsDev::new(options(true, false), Arc::new(MemoryCache::default()), http.clone()));
    let results = futures::future::join_all((0..5).map(|_| {
        let s = service.clone();
        async move { s.get().await.unwrap() }
    }))
    .await;
    for result in results {
        assert_eq!(to_json(&result), fixture_snapshot());
    }
    assert_eq!(http.calls().len(), 1);
}

#[tokio::test]
async fn get_caches_until_invalidate() {
    let cache = Arc::new(MemoryCache::default());
    write_cache(&cache, &fixture(), now()).await;
    let service = ModelsDev::new(options(false, true), cache.clone(), MockHttp::new(&fixture(), 200));
    let a = service.get().await.unwrap();
    write_cache(&cache, &fixture2(), now()).await;
    let b = service.get().await.unwrap();
    assert_eq!(to_json(&a), fixture_snapshot());
    assert_eq!(to_json(&b), fixture_snapshot());
    service.invalidate();
    assert_eq!(to_json(&service.get().await.unwrap()), fixture2_snapshot());
}

#[tokio::test]
async fn refresh_force_fetches_and_updates_cache() {
    let cache = Arc::new(MemoryCache::default());
    write_cache(&cache, &fixture(), now()).await;
    let http = MockHttp::new(&fixture2(), 200);
    let service = ModelsDev::new(options(false, true), cache.clone(), http.clone());
    let before = service.get().await.unwrap();
    assert!(service.refresh(true).await);
    let after = service.get().await.unwrap();
    assert_eq!(to_json(&before), fixture_snapshot());
    assert_eq!(to_json(&after), fixture2_snapshot());
    assert_eq!(cache.get(DEFAULT_CACHE_KEY).await.unwrap()["digest"], json!(body_digest(&fixture2().to_string())));
    assert_eq!(http.calls().len(), 1);
    assert!(http.calls()[0].url.contains(CATALOG_PATH));
    assert!(http.calls()[0].user_agent.ends_with("/opencode"));
}

#[tokio::test]
async fn refresh_skips_fresh_cache() {
    let cache = Arc::new(MemoryCache::default());
    write_cache(&cache, &fixture(), now() - 1000.0).await;
    let http = MockHttp::new(&fixture2(), 200);
    let service = ModelsDev::new(options(false, true), cache, http.clone());
    assert!(!service.refresh(false).await);
    assert!(http.calls().is_empty());
}

#[tokio::test]
async fn refresh_fetches_stale_cache_and_publishes() {
    let cache = Arc::new(MemoryCache::default());
    write_cache(&cache, &fixture(), now() - 10.0 * 60.0 * 1000.0).await;
    let http = MockHttp::new(&fixture2(), 200);
    let service = ModelsDev::new(options(false, true), cache.clone(), http.clone());
    let mut events = service.subscribe();
    assert!(service.refresh(false).await);
    assert!(events.try_recv().is_ok());
    assert_eq!(http.calls().len(), 1);
    assert_eq!(to_json(&service.get().await.unwrap()), fixture2_snapshot());
    assert_eq!(cache.get(DEFAULT_CACHE_KEY).await.unwrap()["digest"], json!(body_digest(&fixture2().to_string())));
    assert!(cache.get(DEFAULT_CACHE_KEY).await.unwrap()["base"].is_string());
    assert!(cache.get(DEFAULT_CACHE_KEY).await.unwrap().get("body").is_none());
}

#[tokio::test]
async fn refresh_stays_quiet_for_identical_digest() {
    let cache = Arc::new(MemoryCache::default());
    write_cache(&cache, &fixture(), now() - 10.0 * 60.0 * 1000.0).await;
    let seeded = cache.get(DEFAULT_CACHE_KEY).await.unwrap();
    let http = MockHttp::new(&fixture(), 200);
    let service = ModelsDev::new(options(false, true), cache.clone(), http.clone());
    let mut events = service.subscribe();
    assert!(!service.refresh(false).await);
    assert!(events.try_recv().is_err());
    assert_eq!(http.calls().len(), 1);
    assert_eq!(cache.get(DEFAULT_CACHE_KEY).await.unwrap(), seeded);
    let meta = cache.get(META_KEY).await.unwrap();
    assert_eq!(meta["digest"], json!(body_digest(&fixture().to_string())));
    assert!(now() - meta["updatedAt"].as_f64().unwrap() < 60_000.0);
}

#[tokio::test]
async fn refresh_revalidates_with_the_stored_etag_and_treats_304_as_unchanged() {
    let cache = Arc::new(MemoryCache::default());
    let http = MockHttp::new(&fixture(), 200);
    *http.etag.lock() = Some("W/\"v1\"".into());
    let service = ModelsDev::new(options(false, true), cache.clone(), http.clone());
    assert!(service.refresh(true).await);
    let mut meta = cache.get(META_KEY).await.unwrap();
    assert_eq!(meta.as_object().unwrap().keys().collect::<Vec<_>>(), ["updatedAt", "version", "digest", "etag"]);
    meta["updatedAt"] = json!(now() - 10.0 * 60.0 * 1000.0);
    cache.set(META_KEY, meta).await.unwrap();
    let body = cache.get(DEFAULT_CACHE_KEY).await.unwrap();
    *http.status.lock() = 304;
    let mut events = service.subscribe();
    assert!(!service.refresh(false).await);
    assert!(events.try_recv().is_err());
    assert_eq!(to_json(&service.get().await.unwrap()), fixture_snapshot());
    assert_eq!(http.calls().iter().map(|c| c.if_none_match.clone()).collect::<Vec<_>>(), [None, Some("W/\"v1\"".into())]);
    assert_eq!(cache.get(DEFAULT_CACHE_KEY).await.unwrap(), body);
    let meta = cache.get(META_KEY).await.unwrap();
    assert_eq!(meta["etag"], "W/\"v1\"");
    assert!(now() - meta["updatedAt"].as_f64().unwrap() < 60_000.0);
    // A forced refresh never revalidates.
    *http.status.lock() = 200;
    service.refresh(true).await;
    assert_eq!(http.calls()[2].if_none_match, None);
}

/// "refresh() ignores an empty catalog and skips If-None-Match without a digest" (2.4.5, #67387)
#[tokio::test]
async fn refresh_ignores_an_empty_catalog_and_skips_if_none_match_without_a_digest() {
    let cache = Arc::new(MemoryCache::default());
    write_cache(&cache, &fixture(), 0.0).await;
    let http = MockHttp::new(&json!({}), 200);
    let service = ModelsDev::new(options(false, true), cache.clone(), http.clone());
    assert!(!service.refresh(false).await);
    assert_eq!(http.calls().len(), 1);
    assert_eq!(to_json(&service.get().await.unwrap()), fixture_snapshot());

    cache.set(META_KEY, json!({"updatedAt": 0, "version": CACHE_VERSION, "etag": "W/\"orphan\""})).await.unwrap();
    http.calls.lock().clear();
    *http.body.lock() = fixture2().to_string();
    assert!(service.refresh(false).await);
    assert_eq!(http.calls().iter().map(|c| c.if_none_match.clone()).collect::<Vec<_>>(), [None]);
    assert_eq!(to_json(&service.get().await.unwrap()), fixture2_snapshot());
}

#[tokio::test]
async fn refresh_republishes_legacy_entries_without_digest() {
    let cache = Arc::new(MemoryCache::default());
    let compiled = compiled_for_text(&fixture().to_string());
    let (base, date_costs) = (compiled.base, compiled.date_costs);
    cache
        .set(
            DEFAULT_CACHE_KEY,
            json!({"updatedAt": now() - 10.0 * 60.0 * 1000.0, "version": CACHE_VERSION, "base": base, "dateCosts": date_costs}),
        )
        .await
        .unwrap();
    let service = ModelsDev::new(options(false, true), cache.clone(), MockHttp::new(&fixture(), 200));
    let mut events = service.subscribe();
    assert!(service.refresh(false).await);
    assert!(events.try_recv().is_ok());
    assert_eq!(cache.get(DEFAULT_CACHE_KEY).await.unwrap()["digest"], json!(body_digest(&fixture().to_string())));
}

#[tokio::test]
async fn refresh_swallows_http_errors_after_retries() {
    let cache = Arc::new(MemoryCache::default());
    write_cache(&cache, &fixture(), now()).await;
    let http = MockHttp::new(&json!("boom"), 500);
    let service = ModelsDev::new(options(false, true), cache.clone(), http.clone());
    assert!(!service.refresh(true).await);
    assert_eq!(to_json(&service.get().await.unwrap()), fixture_snapshot());
    assert_eq!(http.calls().len(), 3);
}

/// models.test.ts (#68631): a refreshed catalog is cached as a gzipped compiled snapshot under the v5 key —
/// never under a v4 key, never with the raw body — and the entry is smaller than the raw catalog JSON, so a cold
/// start reads it back without fetching.
#[tokio::test]
async fn caches_gzipped_compiled_snapshot_under_v5_without_writing_v4_keys_and_smaller_than_raw_json() {
    let mut models = serde_json::Map::new();
    for i in 0..40 {
        models.insert(format!("acme-{i}"), source_model(&format!("acme-{i}"), json!({"name": format!("Acme Model {i}")})));
    }
    let repeated = json!({"acme": {"id": "acme", "name": "Acme", "env": ["ACME_API_KEY"], "models": models}});
    let raw = repeated.to_string();
    let cache = Arc::new(MemoryCache::default());
    let http = MockHttp::new(&repeated, 200);
    let service = ModelsDev::new(options(false, true), cache.clone(), http.clone());
    assert!(service.refresh(true).await);
    let entry = cache.get(DEFAULT_CACHE_KEY).await.unwrap();
    assert!(entry.get("body").is_none());
    assert_eq!(entry["version"], json!(CACHE_VERSION));
    assert_eq!(entry["digest"], json!(body_digest(&raw)));
    assert!(entry["base"].is_string());
    assert!(entry.to_string().len() < raw.len() / 2, "entry {} not smaller than raw {}", entry.to_string().len(), raw.len());
    assert!(!cache.values.lock().contains_key("models-dev:v4:catalog"));
    assert!(!cache.values.lock().contains_key("models-dev:v4:catalog:meta"));

    let cold_http = MockHttp::new(&json!({}), 200);
    let cold = ModelsDev::new(options(false, true), cache.clone(), cold_http.clone());
    let result = cold.get().await.unwrap();
    assert!(cold_http.calls().is_empty());
    assert_eq!(result[0].models.len(), 40);
}

/// models.test.ts (#68631): a v5 entry cached by another app version is evicted on read, and a meta from another
/// version backs no `ETag` revalidation on refresh.
#[tokio::test]
async fn evicts_v5_entries_with_a_mismatched_app_version_and_refetches_without_etag() {
    let text = fixture().to_string();
    let digest = body_digest(&text);
    let compiled = compiled_for_text(&text);
    let (base, date_costs) = (compiled.base, compiled.date_costs);
    let cache = Arc::new(MemoryCache::default());
    cache
        .set(
            DEFAULT_CACHE_KEY,
            json!({"updatedAt": now(), "digest": digest.as_str(), "version": "0.0.1-old", "base": base, "dateCosts": date_costs}),
        )
        .await
        .unwrap();
    cache
        .set(META_KEY, json!({"updatedAt": now(), "digest": digest.as_str(), "etag": "W/\"old\"", "version": "0.0.1-old"}))
        .await
        .unwrap();
    let http = MockHttp::new(&fixture2(), 200);
    *http.etag.lock() = Some("W/\"new\"".into());
    let service = ModelsDev::new(options(false, true), cache.clone(), http.clone());
    let boot = service.get().await.unwrap();
    assert!(boot.len() > 1);
    assert!(cache.get(DEFAULT_CACHE_KEY).await.is_none());
    assert!(cache.get(META_KEY).await.is_none());
    cache
        .set(META_KEY, json!({"updatedAt": now(), "digest": digest.as_str(), "etag": "W/\"old\"", "version": "0.0.1-old"}))
        .await
        .unwrap();
    assert!(service.refresh(false).await);
    assert_eq!(to_json(&service.get().await.unwrap()), fixture2_snapshot());
    assert_eq!(http.calls().iter().map(|c| c.if_none_match.clone()).collect::<Vec<_>>(), [None]);
    assert_eq!(cache.get(DEFAULT_CACHE_KEY).await.unwrap()["version"], json!(CACHE_VERSION));
}

/// models.test.ts (#68631): valid gzipped JSON that is not a snapshot array is evicted and refetched.
#[tokio::test]
async fn evicts_valid_gzipped_json_with_an_invalid_snapshot_shape() {
    let cache = Arc::new(MemoryCache::default());
    cache
        .set(
            DEFAULT_CACHE_KEY,
            json!({"updatedAt": now(), "digest": "bad", "version": CACHE_VERSION, "base": gzip_json_base64(&json!([{}])).unwrap(), "dateCosts": []}),
        )
        .await
        .unwrap();
    cache.set(META_KEY, json!({"updatedAt": now(), "digest": "bad", "version": CACHE_VERSION})).await.unwrap();
    let http = MockHttp::new(&fixture2(), 200);
    let service = ModelsDev::new(options(true, false), cache.clone(), http.clone());
    assert_eq!(to_json(&service.get().await.unwrap()), fixture2_snapshot());
    assert_eq!(http.calls().len(), 1);
}

/// A v4-format payload (raw `body`, no version/base) found under the v5 key is evicted and refetched, then
/// rewritten in the v5 format.
#[tokio::test]
async fn evicts_a_v4_raw_body_payload_and_refetches() {
    let cache = Arc::new(MemoryCache::default());
    let text = fixture().to_string();
    cache.set(DEFAULT_CACHE_KEY, json!({"updatedAt": now(), "digest": body_digest(&text), "body": text})).await.unwrap();
    let http = MockHttp::new(&fixture2(), 200);
    let service = ModelsDev::new(options(true, false), cache.clone(), http.clone());
    assert_eq!(to_json(&service.get().await.unwrap()), fixture2_snapshot());
    assert_eq!(http.calls().len(), 1);
    let stored = cache.get(DEFAULT_CACHE_KEY).await.unwrap();
    assert!(stored.get("body").is_none());
    assert_eq!(stored["version"], json!(CACHE_VERSION));
    assert!(stored["base"].is_string());
}

/// A catalog whose `ultrafast` mode is priced by a multiplier that only holds before a far-future date, so the
/// promo prices apply on any realistic today (upstream's dated-multiplier fixture, with the clock unmocked).
fn dated_fixture() -> Value {
    json!({"acme": {"id": "acme", "name": "Acme", "env": ["ACME_API_KEY"], "models": {
        "acme-1": source_model("acme-1", json!({
            "cost": {
                "text": {"input": {"price": 2}, "output": {"price": 10}},
                "multipliers": [{"when": {"service_tier": {"equals": "ultrafast"}, "date": {"lt": "2999-12-31"}}, "factor": {"text": 3}}]
            },
            "experimental": {"modes": {"ultrafast": {"body": {"service_tier": "ultrafast"}}}}
        }))
    }}})
}

/// Compiling collects the dated prices as cases (the snapshots carry the fallback); decoding the compiled
/// snapshot re-applies the case for the given day. Plain normalization resolves today's case directly.
#[test]
fn dated_mode_prices_are_collected_for_compile_and_reapplied_by_day() {
    let text = dated_fixture().to_string();
    let (snapshots, date_costs) = decode_snapshot_for_compile(&text).unwrap();
    let ultrafast = snapshots[0].models.iter().find(|m| m.id == "acme-1-ultrafast").unwrap();
    assert_eq!(ultrafast.cost[0].input, 2.0);
    assert_eq!(date_costs.len(), 1);
    assert_eq!(date_costs[0].provider_id, "acme");
    assert_eq!(date_costs[0].model_id, "acme-1-ultrafast");
    assert_eq!(date_costs[0].cases.len(), 2);
    assert!(date_costs[0].cases[0].date.is_some());
    assert_eq!(date_costs[0].cases[0].cost[0].input, 6.0);
    assert!(date_costs[0].cases[1].date.is_none());
    assert_eq!(date_costs[0].cases[1].cost[0].input, 2.0);

    let compiled = compile_snapshot(&snapshots, &date_costs).unwrap();
    for (today, expected) in [("2027-02-28", 6.0), ("2999-12-31", 2.0)] {
        let decoded = decode_compiled_snapshot(&compiled, today).unwrap();
        let model = decoded[0].models.iter().find(|m| m.id == "acme-1-ultrafast").unwrap();
        assert_eq!(model.cost[0].input, expected, "{today}");
    }

    let runtime = decode_snapshot(&text).unwrap();
    let model = runtime[0].models.iter().find(|m| m.id == "acme-1-ultrafast").unwrap();
    assert_eq!(model.cost[0].input, 6.0);
}

/// models.test.ts (#68631): the dated prices are re-applied for today both on the pending handoff from refresh
/// and on a cold KV read (whose stored snapshots carry only the fallback prices).
#[tokio::test]
async fn reapplies_date_costs_on_pending_handoff_and_cold_kv_reads() {
    let catalog = dated_fixture();
    let price = |data: &[Snapshot]| data[0].models.iter().find(|m| m.id == "acme-1-ultrafast").unwrap().cost[0].input;
    let cache = Arc::new(MemoryCache::default());
    let http = MockHttp::new(&catalog, 200);
    let service = ModelsDev::new(options(false, true), cache.clone(), http.clone());
    assert!(service.refresh(true).await);
    assert_eq!(price(&service.get().await.unwrap()), 6.0);
    assert_eq!(http.calls().len(), 1);

    let cold_http = MockHttp::new(&json!({}), 200);
    let cold = ModelsDev::new(options(false, true), cache.clone(), cold_http.clone());
    assert_eq!(price(&cold.get().await.unwrap()), 6.0);
    assert!(cold_http.calls().is_empty());
}

#[tokio::test]
async fn reads_local_file_override() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("api.json");
    std::fs::write(&file, fixture2().to_string()).unwrap();
    let cache = Arc::new(MemoryCache::default());
    write_cache(&cache, &fixture(), now()).await;
    let mut opts = options(false, true);
    opts.file = Some(file);
    let service = ModelsDev::new(opts, cache, MockHttp::new(&fixture(), 200));
    assert_eq!(to_json(&service.get().await.unwrap()), fixture2_snapshot());
}

#[test]
fn normalizes_fixture() {
    assert_eq!(to_json(&normalize(fixture().as_object().unwrap())), fixture_snapshot());
    assert_eq!(to_json(&decode_snapshot(&fixture2().to_string()).unwrap()), fixture2_snapshot());
}

// ---------------------------------------------------------------------------------------------
// Filtering, integrations
// ---------------------------------------------------------------------------------------------

#[test]
fn filters_aliases_deprecated_textless_chat_and_bedrock_profile_models() {
    let model = |id: &str, extra: Value| source_model(id, extra);
    let data = json!({
        "acme": {"id": "acme", "name": "Acme", "env": [], "models": {
            "current": model("current", json!({})),
            "legacy": model("legacy", json!({"status": "deprecated"})),
            "video-gen": model("video-gen", json!({"modalities": {"input": ["text"], "output": ["video/mp4"]}})),
            "transcribe": model("transcribe", json!({"modalities": {"input": ["audio/wav"], "output": ["text"]}})),
            "image": model("image", json!({"type": "image", "modalities": {"input": ["text"], "output": ["image/png"]},
                "api": {"images": {"base_url": "https://api.example.test/v1", "sdk": {"opencodeai": "@opencode/ai/providers/openai-compatible/images"}}}})),
        }},
        "azure-cognitive-services": {"id": "azure-cognitive-services", "name": "x", "env": [], "models": {"m": model("m", json!({}))}},
        "google-vertex-anthropic": {"id": "google-vertex-anthropic", "name": "x", "env": [], "models": {"m": model("m", json!({}))}},
        "amazon-bedrock": {"id": "amazon-bedrock", "name": "Bedrock", "env": ["AWS_BEARER_TOKEN_BEDROCK"], "models": {
            "deepseek.r1-v1:0": model("deepseek.r1-v1:0", json!({})),
            "anthropic.claude-sonnet-4-6": model("anthropic.claude-sonnet-4-6", json!({})),
        }},
    });
    let filtered = filter_snapshots(&normalize(data.as_object().unwrap()));
    assert_eq!(filtered.iter().map(|s| s.info.id.as_str()).collect::<Vec<_>>(), ["acme", "amazon-bedrock"]);
    // Non-chat models are kept for lookups; the Model service never offers them for sessions.
    assert_eq!(filtered[0].models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["current", "image"]);
    assert_eq!(filtered[1].models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["anthropic.claude-sonnet-4-6"]);
    let specs = integrations(&filtered);
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].id, "amazon-bedrock");
    assert_eq!(
        specs[0].methods,
        [IntegrationMethod::Key { label: None }, IntegrationMethod::Env { names: vec!["AWS_BEARER_TOKEN_BEDROCK".into()] }]
    );
}

#[test]
fn preserves_url_templates_and_proto_keys() {
    let body: Value = serde_json::from_str(r#"{"__proto__":{"service_tier":"priority"},"keep":true}"#).unwrap();
    let data = json!({
        "acme": {"id": "acme", "name": "Acme", "env": [], "models": {
            "m": source_model("m", json!({"release_date": "", "api": {"chat-completions": {
                "base_url": "https://${ACME_HOST}/${ACME_MODEL_PATH}/v1", "sdk": {"opencodeai": "@opencode/ai/providers/openai-compatible"}
            }}, "experimental": {"modes": {"x": {"body": body}}}})),
        }}
    });
    let result = normalize(data.as_object().unwrap());
    assert_eq!(result[0].info.settings.as_ref().unwrap()["baseURL"], "https://${ACME_HOST}/${ACME_MODEL_PATH}/v1");
    assert_eq!(result[0].models[0].time.released, 0.0);
    let body = result[0].models[1].body.as_ref().unwrap();
    assert_eq!(body.keys().collect::<Vec<_>>(), ["__proto__", "keep"]);
}

// ---------------------------------------------------------------------------------------------
// Model types through the catalog (`lists non-chat models only by type, so sessions never see them`)
// ---------------------------------------------------------------------------------------------

#[test]
fn lists_non_chat_models_only_by_type_so_sessions_never_see_them() {
    let model = |id: &str, kind: Option<&str>| {
        let mut m = oc_ai::catalog::ModelInfo::default_for("acme", id);
        m.capabilities.input = vec!["text".into()];
        m.kind = kind.map(String::from);
        m.time.released = 1767225600000.0;
        m.limit = oc_ai::catalog::Limit { context: 128_000, input: None, output: 32_000 };
        m
    };
    let snapshot = Snapshot {
        info: oc_ai::catalog::ProviderInfo {
            package: "@opencode/ai/providers/openai-compatible".into(),
            name: "Acme".into(),
            ..oc_ai::catalog::ProviderInfo::empty("acme")
        },
        environment: vec![],
        subscriptions: None,
        models: vec![model("gpt-5.5", None), model("gpt-audio", Some("chat")), model("jev-1.13", Some("decision")), model("gpt-image-2", Some("image"))],
    };
    let mut plugins: Vec<Box<dyn CatalogPlugin>> = vec![Box::new(ModelsDevPlugin::new(&[snapshot])), Box::new(Activate)];
    let catalog = Catalog::build(&mut plugins, &Access::new());
    let ids = |models: Vec<&oc_ai::catalog::ModelInfo>| {
        let mut ids: Vec<String> = models.into_iter().map(|m| m.id.clone()).collect();
        ids.sort();
        ids
    };
    let types = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(ids(catalog.available_models()), ["gpt-5.5", "gpt-audio"]);
    assert_eq!(ids(catalog.models().iter().collect()), ["gpt-5.5", "gpt-audio"]);
    assert!(catalog.model("acme", "jev-1.13").is_none());
    assert_eq!(ids(catalog.available_models_of(&types(&["decision"]))), ["jev-1.13"]);
    assert_eq!(ids(catalog.available_models_of(&types(&["image"]))), ["gpt-image-2"]);
    assert_eq!(ids(catalog.available_models_of(&types(&["chat", "image", "image"]))), ["gpt-5.5", "gpt-audio", "gpt-image-2"]);
    assert!(catalog.available_models_of(&types(&["embedding"])).is_empty());
    assert_eq!(ids(catalog.available_models_of(&[])), ["gpt-5.5", "gpt-audio"]);
}

// ---------------------------------------------------------------------------------------------
// Reasoning fixture through the catalog (`converts reasoning options into settings variants`)
// ---------------------------------------------------------------------------------------------

struct Activate;
impl CatalogPlugin for Activate {
    fn providers(&mut self, editor: &mut ProviderEditor) {
        for id in editor.ids() {
            editor.update(&id, |p| p.activation = Activation::Enabled);
        }
    }
}

fn reasoning_catalog() -> Catalog {
    let text = include_str!("fixtures/catalog/models-dev-reasoning.json");
    let data = normalize(&decode_catalog(text).unwrap());
    let mut plugins: Vec<Box<dyn CatalogPlugin>> = vec![Box::new(ModelsDevPlugin::new(&data)), Box::new(Activate)];
    Catalog::build(&mut plugins, &Access::new())
}

fn variants(catalog: &Catalog, p: &str, m: &str) -> Value {
    serde_json::to_value(&catalog.model(p, m).unwrap_or_else(|| panic!("{p}/{m}")).variants).unwrap()
}

#[test]
fn converts_reasoning_options_into_settings_variants() {
    let c = reasoning_catalog();
    let responses = |e: &str| json!({"id": e, "settings": {"reasoningEffort": e, "reasoningSummary": "auto", "include": ["reasoning.encrypted_content"]}});
    assert_eq!(variants(&c, "openai", "gpt-reasoning"), json!([responses("low"), responses("high")]));
    let mode = c.model("openai", "gpt-reasoning-high").unwrap();
    assert_eq!(mode.name, "GPT Reasoning High");
    assert_eq!(serde_json::to_value(&mode.headers).unwrap(), json!({"x-mode": "high"}));
    assert_eq!(serde_json::to_value(&mode.body).unwrap(), json!({"service_tier": "priority"}));
    assert_eq!(variants(&c, "openai", "gpt-reasoning-high"), json!([responses("low"), responses("high")]));
    assert_eq!(serde_json::to_value(&c.model("openai", "gpt-reasoning-pro").unwrap().body).unwrap(), json!({"reasoning": {"mode": "pro"}}));

    let budget = variants(&c, "anthropic", "claude-budget");
    assert!(budget.as_array().unwrap().contains(&json!({"id": "high", "settings": {"thinking": {"type": "enabled", "budgetTokens": 16000}}})));
    assert!(budget.as_array().unwrap().contains(&json!({"id": "max", "settings": {"thinking": {"type": "enabled", "budgetTokens": 31999}}})));
    assert_eq!(
        variants(&c, "anthropic", "claude-opus-4.7"),
        json!([
            {"id": "none", "settings": {"thinking": {"type": "disabled"}}},
            {"id": "low", "settings": {"thinking": {"type": "adaptive", "display": "summarized"}, "effort": "low"}},
        ])
    );
    assert_eq!(
        variants(&c, "anthropic", "claude-toggle"),
        json!([
            {"id": "none", "settings": {"thinking": {"type": "disabled"}}},
            {"id": "thinking", "settings": {"thinking": {"type": "adaptive", "display": "summarized"}}},
        ])
    );
    assert_eq!(
        variants(&c, "anthropic", "claude-opus-4-5"),
        json!([
            {"id": "low", "settings": {"effort": "low", "thinking": {"type": "enabled", "budgetTokens": 8191}}},
            {"id": "high", "settings": {"effort": "high", "thinking": {"type": "enabled", "budgetTokens": 8191}}},
        ])
    );
    assert_eq!(variants(&c, "xai", "grok-4.5"), json!([responses("low").clone(), responses("medium"), responses("high")]));
    assert_eq!(
        variants(&c, "opencode-go", "minimax-m3"),
        json!([
            {"id": "none", "settings": {"thinking": {"type": "disabled"}}},
            {"id": "thinking", "settings": {"thinking": {"type": "adaptive", "display": "summarized"}}},
        ])
    );
    assert_eq!(
        variants(&c, "alibaba", "toggle-only"),
        json!([{"id": "none", "settings": {"enableThinking": false}}, {"id": "thinking", "settings": {"enableThinking": true}}])
    );
    assert_eq!(
        variants(&c, "alibaba", "toggle-budget"),
        json!([
            {"id": "none", "settings": {"enableThinking": false}},
            {"id": "high", "settings": {"enableThinking": true, "thinkingBudget": 8000}},
            {"id": "max", "settings": {"enableThinking": true, "thinkingBudget": 16000}},
        ])
    );
    assert_eq!(
        variants(&c, "vercel", "alibaba/qwen-toggle"),
        json!([
            {"id": "none", "settings": {"thinking": {"type": "disabled"}}},
            {"id": "high", "settings": {"thinking": {"type": "enabled", "budgetTokens": 8000}}},
            {"id": "max", "settings": {"thinking": {"type": "enabled", "budgetTokens": 16000}}},
        ])
    );
    let gateway_effort = json!([
        {"id": "none", "settings": {"thinking": {"type": "disabled"}}},
        {"id": "low", "settings": {"reasoningEffort": "low"}},
        {"id": "high", "settings": {"reasoningEffort": "high"}},
    ]);
    assert_eq!(variants(&c, "vercel", "amazon/nova-2-lite"), gateway_effort);
    assert_eq!(variants(&c, "vercel", "deepseek/deepseek-toggle"), gateway_effort);
    assert_eq!(
        variants(&c, "openrouter", "openrouter-toggle"),
        json!([{"id": "none", "settings": {"reasoning": {"enabled": false}}}, {"id": "thinking", "settings": {"reasoning": {"enabled": true}}}])
    );
    let gemini = json!([
        {"id": "none", "settings": {"thinkingConfig": {"includeThoughts": false, "thinkingBudget": 0}}},
        {"id": "high", "settings": {"thinkingConfig": {"includeThoughts": true, "thinkingBudget": 8000}}},
        {"id": "max", "settings": {"thinkingConfig": {"includeThoughts": true, "thinkingBudget": 16000}}},
    ]);
    assert_eq!(variants(&c, "google", "gemini-2.5-flash"), gemini);
    assert_eq!(variants(&c, "google-vertex", "gemini-2.5-flash-lite"), gemini);
    assert_eq!(
        variants(&c, "amazon-bedrock", "us.amazon.nova-2-lite-v1:0"),
        json!([
            {"id": "none", "body": {"additionalModelRequestFields": {"reasoningConfig": {"type": "disabled"}}}},
            {"id": "low", "body": {"additionalModelRequestFields": {"reasoningConfig": {"type": "enabled", "maxReasoningEffort": "low"}}}},
            {"id": "high", "body": {"additionalModelRequestFields": {"reasoningConfig": {"type": "enabled", "maxReasoningEffort": "high"}}}},
        ])
    );
    let sap = |v: Value| json!({"modelParams": v});
    assert_eq!(
        variants(&c, "sap-ai-core", "gemini-2.5-flash"),
        json!([
            {"id": "none", "settings": sap(json!({"thinkingConfig": {"includeThoughts": false, "thinkingBudget": 0}}))},
            {"id": "high", "settings": sap(json!({"thinkingConfig": {"includeThoughts": true, "thinkingBudget": 8000}}))},
            {"id": "max", "settings": sap(json!({"thinkingConfig": {"includeThoughts": true, "thinkingBudget": 16000}}))},
        ])
    );
    assert_eq!(
        variants(&c, "sap-ai-core", "amazon--nova-lite"),
        json!([
            {"id": "none", "settings": sap(json!({"additionalModelRequestFields": {"thinking": {"type": "disabled"}}}))},
            {"id": "low", "settings": sap(json!({"additionalModelRequestFields": {"output_config": {"effort": "low"}}}))},
            {"id": "high", "settings": sap(json!({"additionalModelRequestFields": {"output_config": {"effort": "high"}}}))},
        ])
    );
    assert_eq!(
        variants(&c, "sap-ai-core", "cohere--command-a-reasoning"),
        json!([
            {"id": "none", "settings": sap(json!({"thinking": {"type": "disabled"}}))},
            {"id": "low", "settings": sap(json!({"reasoning_effort": "low"}))},
            {"id": "high", "settings": sap(json!({"reasoning_effort": "high"}))},
        ])
    );
    assert_eq!(
        variants(&c, "sap-ai-core", "anthropic--claude-4.7-opus"),
        json!([{"id": "low", "settings": sap(json!({"additionalModelRequestFields": {"thinking": {"type": "adaptive", "display": "summarized"}, "output_config": {"effort": "low"}}}))}])
    );
    assert_eq!(
        variants(&c, "sap-ai-core", "anthropic--claude-4-sonnet"),
        json!([
            {"id": "high", "settings": sap(json!({"additionalModelRequestFields": {"thinking": {"type": "enabled", "budget_tokens": 8000}}}))},
            {"id": "max", "settings": sap(json!({"additionalModelRequestFields": {"thinking": {"type": "enabled", "budget_tokens": 16000}}}))},
        ])
    );
}

// ---------------------------------------------------------------------------------------------
// Real bundled snapshot
// ---------------------------------------------------------------------------------------------

#[test]
fn bundled_snapshot_normalizes() {
    let data = bundled();
    assert!(data.len() >= 100, "providers: {}", data.len());
    let anthropic = data.iter().find(|s| s.info.id == "anthropic").unwrap();
    assert_eq!(anthropic.info.package, "@opencode/ai/providers/anthropic");
    assert_eq!(anthropic.info.base_url(), Some("https://api.anthropic.com/v1"));
    // The compiled catalog regenerated from the committed 2.4.6 snapshot (330 of its 333 raw providers survive
    // normalization — the two hidden subscription lists and `klingai`'s unrouted models drop out — with 10,332 of
    // 10,554 raw models, modes included); `bundled_compiled_snapshot_decodes_like_upstream` checks the decoding
    // against the upstream source.
    assert_eq!(data.len(), 330);
    assert_eq!(data.iter().map(|s| s.models.len()).sum::<usize>(), 10332);
    assert!(data.iter().all(|s| s.info.id != "openai-codex" && s.info.id != "openai-chatgpt"));
    let codex = Snapshot::subscription(&data, "openai-codex").unwrap();
    assert_eq!(codex.len(), 21);
    assert_eq!(codex[0], "gpt-6.1-sol");
    assert!(codex.contains(&"gpt-image-2".to_string()));
    assert_eq!(Snapshot::subscription(&data, "openai-chatgpt").unwrap().len(), 16);
    let deepseek = data.iter().find(|s| s.info.id == "deepseek").unwrap();
    assert_eq!(deepseek.info.package, "@opencode/ai/providers/deepseek");
    assert_eq!(deepseek.info.settings.as_ref().and_then(|s| s.get("baseURL")).and_then(Value::as_str), Some("https://api.deepseek.com"));
    let openrouter = data.iter().find(|s| s.info.id == "openrouter").unwrap();
    assert_eq!(openrouter.info.package, "@opencode/ai/providers/openrouter");
    assert!(anthropic.models.iter().any(|m| !m.variants.is_empty()));
    for snapshot in data.iter() {
        for model in &snapshot.models {
            assert_eq!(model.provider_id, snapshot.info.id);
            assert!(!model.cost.is_empty());
        }
    }
    // Every Anthropic model with reasoning options gets Messages variants.
    let opus = anthropic.models.iter().find(|m| m.id.contains("opus") && !m.variants.is_empty()).unwrap();
    assert!(opus.variants.iter().all(|v| v.settings.as_ref().map(|s| s.contains_key("thinking")).unwrap_or(false)));
    // The Cloudflare Workers AI provider keeps its URL template out of provider settings.
    if let Some(workers) = data.iter().find(|s| s.info.id == "cloudflare-workers-ai") {
        assert_eq!(workers.info.package, "@opencode/ai/providers/cloudflare-workers-ai");
        assert!(workers.info.settings.is_none());
    }
    // Filtering drops the legacy aliases and keeps only text models.
    let filtered = filter_snapshots(&data);
    assert!(filtered.iter().all(|s| s.info.id != "azure-cognitive-services" && s.info.id != "google-vertex-anthropic"));
    assert!(filtered.iter().flat_map(|s| s.models.iter()).all(|m| m.status != oc_ai::catalog::ModelStatus::Deprecated));
    // Serialization round-trips.
    let encoded = serde_json::to_string(&anthropic.models).unwrap();
    let decoded: Vec<oc_ai::catalog::ModelInfo> = serde_json::from_str(&encoded).unwrap();
    assert_eq!(&decoded, &anthropic.models);
}

/// The bundled asset is the new flat compiled shape (`{base, dateCosts}`); the decoder also accepts the
/// pre-2.4.6 shape (`{base, speeds, dateCosts: {base, speeds}}`), ignoring the `speeds` blob and flattening the
/// two `dateCosts` lists, so both shapes holding the same entries decode exactly the same.
#[test]
fn compiled_snapshot_decodes_the_old_and_new_shapes_the_same() {
    let new: CompiledSnapshot = serde_json::from_str(COMPILED).unwrap();
    let value: Value = serde_json::from_str(COMPILED).unwrap();
    assert!(value["dateCosts"].is_array(), "the bundled asset is the new flat shape");
    let old_text =
        json!({"base": value["base"], "speeds": "ignored", "dateCosts": {"base": value["dateCosts"], "speeds": []}}).to_string();
    let old: CompiledSnapshot = serde_json::from_str(&old_text).unwrap();
    assert_eq!(old.date_costs.len(), new.date_costs.len());
    assert_eq!(old.date_costs.len(), 39);
    for today in ["2026-12-07", "2027-03-01"] {
        assert_eq!(
            decode_compiled_snapshot(&old, today).unwrap(),
            decode_compiled_snapshot(&new, today).unwrap(),
            "{today}"
        );
    }
}

/// Polls of a task running beside `work` on a single-threaded runtime, i.e. how often `work` let the runtime run
/// something else before it finished.
fn polls_beside<T>(work: impl std::future::Future<Output = T>) -> (T, usize) {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let polls = Arc::new(AtomicUsize::new(0));
        let done = Arc::new(AtomicBool::new(false));
        let ticker = tokio::spawn({
            let (polls, done) = (polls.clone(), done.clone());
            async move {
                while !done.load(Ordering::SeqCst) {
                    polls.fetch_add(1, Ordering::SeqCst);
                    tokio::task::yield_now().await;
                }
            }
        });
        let value = work.await;
        done.store(true, Ordering::SeqCst);
        ticker.await.unwrap();
        (value, polls.load(Ordering::SeqCst))
    })
}

// The catalog is megabytes of JSON. Decoded on a runtime worker it held up the server's other requests (seconds
// in a debug build): a TUI opened with `--session` showed an empty transcript until a location's boot had its
// models. Decoding and normalizing run on the blocking pool, so the runtime keeps serving meanwhile.
#[test]
fn decodes_the_catalog_off_the_runtime_workers() {
    // From the cache.
    let (catalog, polls) = polls_beside(async {
        let cache = Arc::new(MemoryCache::default());
        write_cache(&cache, &fixture(), now()).await;
        ModelsDev::new(options(false, true), cache, MockHttp::new(&fixture(), 200)).get().await.unwrap()
    });
    assert_eq!(catalog.iter().map(|s| s.info.id.as_str()).collect::<Vec<_>>(), ["acme"]);
    assert!(polls > 0, "the cached catalog was decoded on the runtime's thread");
    // The bundled snapshot.
    let (catalog, polls) = polls_beside(async {
        ModelsDev::new(options(false, true), Arc::new(MemoryCache::default()), MockHttp::new(&fixture(), 200)).get().await.unwrap()
    });
    assert!(catalog.iter().any(|s| s.info.id == "anthropic"));
    assert!(polls > 0, "the bundled snapshot was decoded on the runtime's thread");
    // A fetched catalog.
    let (catalog, polls) = polls_beside(async {
        ModelsDev::new(options(true, false), Arc::new(MemoryCache::default()), MockHttp::new(&fixture(), 200)).get().await.unwrap()
    });
    assert_eq!(catalog.iter().map(|s| s.info.id.as_str()).collect::<Vec<_>>(), ["acme"]);
    assert!(polls > 0, "the fetched catalog was decoded on the runtime's thread");
}

/// A cache that tells when the catalog is read.
struct ReadSignal(MemoryCache, Arc<tokio::sync::Notify>);

#[async_trait]
impl CatalogCache for ReadSignal {
    async fn get(&self, key: &str) -> Option<Value> {
        let value = self.0.get(key).await;
        if key == DEFAULT_CACHE_KEY {
            self.1.notify_one();
        }
        value
    }
    async fn set(&self, key: &str, value: Value) -> Result<(), String> {
        self.0.set(key, value).await
    }
    async fn remove(&self, key: &str) {
        self.0.remove(key).await
    }
}

// With decoding off the runtime's thread, a refresh can replace the catalog while a read still decodes the previous
// one: that read must not memoize what it decoded.
#[test]
fn a_read_spanning_a_refresh_is_not_memoized() {
    let mut newer = fixture();
    newer["acme"]["name"] = json!("Acme Two");
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let read = Arc::new(tokio::sync::Notify::new());
        let cache = Arc::new(ReadSignal(MemoryCache::default(), read.clone()));
        write_cache(&cache.0, &fixture(), now()).await;
        let service = Arc::new(ModelsDev::new(options(false, true), cache.clone(), MockHttp::new(&fixture(), 200)));
        // Once the read has the cached text, a refresh stores a newer catalog and invalidates.
        let refresh = tokio::spawn({
            let (service, newer) = (service.clone(), newer.clone());
            async move {
                read.notified().await;
                write_cache(&cache.0, &newer, now()).await;
                service.invalidate();
            }
        });
        let catalog = service.get().await.unwrap();
        refresh.await.unwrap();
        assert_eq!(catalog[0].info.name, "Acme Two");
        assert_eq!(service.get().await.unwrap()[0].info.name, "Acme Two");
    });
}

/// "attaches the OpenAI subscription lists to openai instead of adding them as providers" (2.4.1)
#[test]
fn attaches_the_openai_subscription_lists_to_openai_instead_of_adding_them_as_providers() {
    let list = |id: &str, models: Value| json!({"id": id, "name": id, "env": ["CHATGPT_ACCESS_TOKEN"], "models": models});
    let catalog = json!({
        "openai": {"id": "openai", "name": "OpenAI", "env": ["OPENAI_API_KEY"], "models": {"gpt-6": source_model("gpt-6", json!({}))}},
        "openai-codex": list("openai-codex", json!({"gpt-6": source_model("gpt-6", json!({"experimental": {"modes": {"fast": {}}}}))})),
        "openai-chatgpt": list("openai-chatgpt", json!({"gpt-5.5": source_model("gpt-5.5", json!({}))})),
    });
    let snapshots = decode_snapshot(&catalog.to_string()).unwrap();
    assert_eq!(snapshots.iter().map(|s| s.info.id.as_str()).collect::<Vec<_>>(), ["openai"]);
    assert_eq!(
        serde_json::to_value(&snapshots[0].subscriptions).unwrap(),
        json!({"openai-codex": ["gpt-6", "gpt-6-fast"], "openai-chatgpt": ["gpt-5.5"]})
    );
    assert_eq!(Snapshot::subscription(&snapshots, "openai-codex").unwrap(), ["gpt-6", "gpt-6-fast"]);
    // The filtered snapshots keep them.
    assert_eq!(filter_snapshots(&snapshots)[0].subscriptions, snapshots[0].subscriptions);
    // A catalog without the lists, or with an empty one, has none.
    let empty = json!({
        "openai": catalog["openai"].clone(),
        "openai-chatgpt": list("openai-chatgpt", json!({})),
    });
    let snapshots = decode_snapshot(&empty.to_string()).unwrap();
    assert_eq!(Snapshot::subscription(&snapshots, "openai-chatgpt"), None);
    assert_eq!(Snapshot::subscription(&snapshots, "openai-codex"), None);
    let without = decode_snapshot(&json!({"openai": catalog["openai"].clone()}).to_string()).unwrap();
    assert_eq!(without[0].subscriptions, None);
}

/// Modes are models of their own (`<id>-<mode>`), and a mode's multiplier may hold only for some dates. The
/// `capabilities.service_tier` list the catalog still carries is no longer read (2.4.6 removed the `model_speeds`
/// speed models), so even a malformed one does not fail its model.
#[test]
fn modes_stay_models_and_take_the_multiplier_for_today() {
    let tiers = |input: Value| {
        let mut capabilities = json!({"tools": {"supported": true}, "reasoning": {"supported": false}});
        for (k, v) in input.as_object().unwrap() {
            capabilities[k] = v.clone();
        }
        json!({"capabilities": capabilities})
    };
    let mut acme1 = source_model("acme-1", tiers(json!({"service_tier": ["ultrafast", "priority", "flex"]})));
    acme1["name"] = json!("Acme One");
    acme1["cost"] = json!({
        "text": {"input": {"price": 2}, "output": {"price": 10}},
        "multipliers": [
            {"when": {"service_tier": {"equals": "priority"}}, "factor": 2},
            // Only the multiplier whose dates hold today applies.
            {"when": {"service_tier": {"equals": "ultrafast"}, "date": {"lt": "2020-01-01"}}, "factor": 3},
            {"when": {"service_tier": {"equals": "ultrafast"}, "date": {"gte": "2020-01-01"}}, "factor": 6},
            // A condition other than the tier and dates never applies.
            {"when": {"service_tier": {"equals": "flex"}, "region": "eu"}, "factor": 0.5}
        ]
    });
    acme1["experimental"] = json!({"modes": {
        "fast": {"service_tier": "priority", "body": {"service_tier": "priority"}, "headers": {"x-old": "1"}},
        "pro": {"body": {"reasoning": {"mode": "pro"}}},
        "ultrafast": {},
        "flex": {}
    }});
    let catalog = json!({"acme": {"id": "acme", "name": "Acme", "env": ["ACME_API_KEY"], "models": {
        "acme-1": acme1,
        "acme-2": source_model("acme-2", tiers(json!({"service_tier": ["flex"]}))),
        "acme-2-flex": source_model("acme-2-flex", json!({})),
        "broken": source_model("broken", tiers(json!({"service_tier": "flex"}))),
        "kimi": source_model("kimi", json!({"experimental": {"modes": {"priority": {"body": {"service_tier": "priority"}}}}}))
    }}});
    let plain = decode_snapshot(&catalog.to_string()).unwrap();
    let models = &plain[0].models;
    assert_eq!(
        models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        [
            "acme-1", "acme-1-fast", "acme-1-pro", "acme-1-ultrafast", "acme-1-flex", "acme-2", "acme-2-flex", "broken", "kimi",
            "kimi-priority"
        ]
    );
    let model = |id: &str| models.iter().find(|m| m.id == id).unwrap();
    let json = serde_json::to_value(model("acme-1-fast")).unwrap();
    assert_eq!(json["body"], json!({"service_tier": "priority"}));
    assert_eq!(json["headers"], json!({"x-old": "1"}));
    assert!(json.get("experimental").is_none());
    assert_eq!((model("acme-1-fast").cost[0].input, model("acme-1-fast").cost[0].output), (4.0, 20.0));
    assert_eq!(model("acme-1-ultrafast").cost[0].input, 12.0);
    assert_eq!(model("acme-1-flex").cost[0].input, 2.0);
}

/// provider.test.ts: "lets either SAP AI Core package build its own URL instead of using the catalog template"
/// (2.4.5, #67848)
#[test]
fn lets_either_sap_ai_core_package_build_its_own_url() {
    let snapshots = decode_snapshot(include_str!("fixtures/catalog/models-dev-reasoning.json")).unwrap();
    let sap = snapshots.iter().find(|s| s.info.id == "sap-ai-core").expect("sap-ai-core");
    let info = serde_json::to_value(&sap.info).unwrap();
    assert_eq!(info["settings"]["baseURL"], Value::Null);
    for (id, package) in [("gemini-2.5-flash", "@jerome-benoit/sap-ai-provider-v2"), ("amazon--nova-lite", "@jerome-benoit/sap-ai-provider")] {
        let model = sap.models.iter().find(|m| m.id == id).unwrap_or_else(|| panic!("{id}"));
        assert_eq!(model.package.clone().unwrap_or_else(|| sap.info.package.clone()), format!("aisdk:{package}"));
        assert_eq!(serde_json::to_value(model).unwrap()["settings"]["baseURL"], Value::Null);
    }
}

/// plugin/models-dev.test.ts: "uses the recommended API and its variants" (2.4.5, #67250: shipped by default). An
/// unusable recommended API falls back to the first usable one, and `google-vertex` keeps its first API (its Gemini
/// models stay on generate-content).
#[test]
fn uses_the_recommended_api_and_its_variants() {
    let acme = |provider: &str, recommended: &str| {
        let model = source_model("acme-1", json!({
            "name": "Acme One",
            "capabilities": {"tools": {"supported": true}, "reasoning": {"supported": true, "effort": ["low", "high"]}},
            "recommended_api": recommended,
            "api": {
                "generate-content": {"base_url": "https://api.acme.test/v1", "sdk": {"opencodeai": "@opencode/ai/providers/google"}},
                "interactions": {"base_url": "https://api.acme.test/v1beta", "sdk": {"opencodeai": "@opencode/ai/providers/google/interactions"}}
            }
        }));
        json!({provider: {"id": provider, "name": "Acme", "env": [], "models": {"acme-1": model}}})
    };
    let catalog = |data: Value| {
        let data = normalize(&decode_catalog(&data.to_string()).unwrap());
        let mut plugins: Vec<Box<dyn CatalogPlugin>> = vec![Box::new(ModelsDevPlugin::new(&data)), Box::new(Activate)];
        Catalog::build(&mut plugins, &Access::new())
    };
    let c = catalog(acme("acme", "interactions"));
    let model = c.model("acme", "acme-1").unwrap();
    assert_eq!(model.package.as_deref().or(Some(c.provider("acme").unwrap().package.as_str())), Some("@opencode/ai/providers/google/interactions"));
    let base_url = |c: &Catalog, p: &str| {
        let model = c.model(p, "acme-1").unwrap();
        model.settings.as_ref().and_then(|s| s.get("baseURL").cloned())
            .or_else(|| c.provider(p).unwrap().settings.as_ref().and_then(|s| s.get("baseURL").cloned()))
    };
    assert_eq!(base_url(&c, "acme"), Some(json!("https://api.acme.test/v1beta")));
    let low = |c: &Catalog, p: &str| {
        variants(c, p, "acme-1").as_array().unwrap().iter().find(|v| v["id"] == "low").map(|v| v["settings"].clone())
    };
    assert_eq!(low(&c, "acme"), Some(json!({"thinkingLevel": "low", "thinkingSummaries": "auto"})));

    // A recommended API the model doesn't list is ignored.
    let c = catalog(acme("acme", "responses"));
    assert_eq!(base_url(&c, "acme"), Some(json!("https://api.acme.test/v1")));
    assert_eq!(low(&c, "acme"), Some(json!({"thinkingConfig": {"includeThoughts": true, "thinkingLevel": "low"}})));

    // google-vertex never takes it.
    let data = normalize(&decode_catalog(&acme("google-vertex", "interactions").to_string()).unwrap());
    let vertex = data.iter().find(|s| s.info.id == "google-vertex").unwrap();
    let model = vertex.models.iter().find(|m| m.id == "acme-1").unwrap();
    assert_ne!(model.package.clone().unwrap_or_else(|| vertex.info.package.clone()), "@opencode/ai/providers/google/interactions");
}

/// models.test.ts (2.4.3) "lists each service tier as a model of its own, marked as a speed of the model", as it
/// stands after 2.4.6 removed `model_speeds`: a model's `capabilities.service_tier` list adds no models and no
/// settings (no tier-synthesized `-fast`/`-flex` models, no `tierRequest`), nothing is marked with a speed, and
/// only the modes the catalog lists are models of their own, saying how to ask for themselves.
#[test]
fn service_tiers_add_no_models_only_modes_do() {
    let api = |protocol: &str, package: &str| json!({protocol: {"base_url": "https://api.acme.test/v1", "sdk": {"opencodeai": package}}});
    let tiers = |list: Value| json!({"tools": {"supported": true}, "reasoning": {"supported": false}, "service_tier": list});
    let opencode = api("chat-completions", "@opencode/ai/providers/openai-compatible");
    let catalog = json!({"acme": {"id": "acme", "name": "Acme", "env": ["ACME_API_KEY"], "models": {
        "acme-1": source_model("acme-1", json!({
            "name": "Acme One", "api": opencode,
            "capabilities": tiers(json!(["ultrafast", "priority", "flex"])),
            "cost": {"text": {"input": {"price": 2}, "output": {"price": 10}}, "multipliers": [
                {"when": {"service_tier": {"equals": "priority"}}, "factor": 2},
                // Only the multiplier whose dates hold today applies.
                {"when": {"service_tier": {"equals": "ultrafast"}, "date": {"lt": "2020-01-01"}}, "factor": 3},
                {"when": {"service_tier": {"equals": "ultrafast"}, "date": {"gte": "2020-01-01"}}, "factor": 6}
            ]},
            "experimental": {"modes": {
                "fast": {"service_tier": "priority", "body": {"service_tier": "priority"}, "headers": {"x-old": "1"}},
                "pro": {"body": {"reasoning": {"mode": "pro"}}}
            }}
        })),
        // A real model already has the ID a tier model would have taken.
        "acme-2": source_model("acme-2", json!({"api": opencode, "capabilities": tiers(json!(["flex"]))})),
        "acme-2-flex": source_model("acme-2-flex", json!({"api": opencode})),
        "claude": source_model("claude", json!({"capabilities": tiers(json!(["fast"])), "api": api("messages", "@opencode/ai/providers/anthropic")})),
        "nova": source_model("nova", json!({"capabilities": tiers(json!(["priority", "ultrafast"])), "api": api("converse", "@opencode/ai/providers/amazon-bedrock")})),
        // No tier list: its mode still says how to ask for the speed.
        "kimi": source_model("kimi", json!({"api": opencode, "experimental": {"modes": {"priority": {"body": {"service_tier": "priority"}}}}})),
        // An AI SDK package: tiers added nothing for it before, and still add nothing.
        "sdk": source_model("sdk", json!({"capabilities": tiers(json!(["priority"])),
            "api": {"chat-completions": {"base_url": "https://api.acme.test/v1", "sdk": {"aisdk": "@acme/ai-sdk-provider"}}}}))
    }}})
    .to_string();
    let data = decode_snapshot(&catalog).unwrap();
    let acme = &data[0];
    let model = |id: &str| acme.models.iter().find(|m| m.id == id).cloned().unwrap();
    let listed: Vec<(String, String)> = acme.models.iter().map(|m| (m.id.clone(), m.name.clone())).collect();
    let expected: Vec<(&str, &str)> = vec![
        ("acme-1", "Acme One"),
        ("acme-1-fast", "Acme One Fast"),
        ("acme-1-pro", "Acme One Pro"),
        ("acme-2", "acme-2"),
        ("acme-2-flex", "acme-2-flex"),
        ("claude", "claude"),
        ("nova", "nova"),
        ("kimi", "kimi"),
        ("kimi-priority", "kimi Priority"),
        ("sdk", "sdk"),
    ];
    assert_eq!(listed, expected.into_iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<Vec<_>>());
    // Nothing is marked as a speed of another model.
    assert!(acme.models.iter().all(|m| serde_json::to_value(m).unwrap().get("experimental").is_none()));
    // The mode is a model: its own body and headers, and its tier's multiplier on the base prices.
    let fast = model("acme-1-fast");
    assert_eq!(fast.model_id, "acme-1");
    assert_eq!(serde_json::to_value(&fast.body).unwrap(), json!({"service_tier": "priority"}));
    assert_eq!(serde_json::to_value(&fast.headers).unwrap(), json!({"x-old": "1"}));
    assert!(fast.settings.as_ref().and_then(|s| s.get("serviceTier")).is_none());
    assert_eq!((fast.cost[0].input, fast.cost[0].output), (4.0, 20.0));
    assert_eq!(serde_json::to_value(&model("acme-1-pro").body).unwrap(), json!({"reasoning": {"mode": "pro"}}));
    // No tier-synthesized models on the Messages or Converse routes either.
    assert!(acme.models.iter().all(|m| m.id != "claude-fast" && m.id != "nova-ultrafast" && m.id != "acme-1-flex"));
    let kimi = model("kimi-priority");
    assert_eq!(serde_json::to_value(&kimi.body).unwrap(), json!({"service_tier": "priority"}));
}

/// models-dev.ts `get()`: the catalog is normalized once and cached. The model's `service_tier` capability adds
/// no speed model (2.4.6 removed `model_speeds` and the second catalog view).
#[tokio::test]
async fn caches_the_catalog() {
    let cache = Arc::new(MemoryCache::default());
    let catalog = json!({"acme": {"id": "acme", "name": "Acme", "env": ["ACME_API_KEY"], "models": {
        "acme-1": source_model("acme-1", json!({
            "api": {"chat-completions": {"base_url": "https://api.acme.test/v1", "sdk": {"opencodeai": "@opencode/ai/providers/openai-compatible"}}},
            "capabilities": {"tools": {"supported": true}, "reasoning": {"supported": false}, "service_tier": ["priority"]}
        }))
    }}});
    write_cache(&cache, &catalog, now()).await;
    let service = ModelsDev::new(options(false, true), cache, MockHttp::new(&catalog, 200));
    let ids = |data: &[Snapshot]| data[0].models.iter().map(|m| m.id.clone()).collect::<Vec<_>>();
    let catalog = service.get().await.unwrap();
    assert_eq!(ids(&catalog), ["acme-1"]);
    assert!(Arc::ptr_eq(&catalog, &service.get().await.unwrap()));
}
