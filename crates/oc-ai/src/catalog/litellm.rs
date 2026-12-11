//! LiteLLM catalog data: the proxy's model discovery (`/v1/model/info`, falling back to `/v1/models`) decoding and
//! grouping, and the provider/model transforms of the `opencode.provider.litellm` plugin (#68347:
//! `packages/core/src/plugin/provider/litellm.ts`). The HTTP load is in core's `litellm` module; the SSO sign-in
//! is in [`crate::credentials::flows::litellm`].
//!
//! The identity branch of upstream's plugin (a provider naming an identity sends that identity's token) is
//! M3.3: [`Configured`] carries the named identity, and core's runtime (`oc_core::litellm`) sends its token as
//! the discovery key. Without a named identity, discovery authenticates with the connection and config only.

use indexmap::IndexMap;
use serde_json::Value;

use super::config::fold_settings;
use super::registry::{CatalogPlugin, ProviderEditor};
use super::types::{merge_headers, Activation, Capabilities, Cost, CostCache, HeaderMap, ProviderInfo};
use crate::json::Object;

pub const PROVIDER_ID: &str = "litellm";
/// Every discovered model runs on the OpenAI-compatible package at `<root>/v1`.
pub const MODEL_PACKAGE: &str = "@opencode/ai/providers/openai-compatible";

/// `model_info` of one deployment (`Deployment.model_info` upstream).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DeploymentInfo {
    pub mode: Option<String>,
    pub max_input_tokens: Option<f64>,
    pub max_output_tokens: Option<f64>,
    pub supports_function_calling: Option<bool>,
    pub supports_vision: Option<bool>,
    pub supports_pdf_input: Option<bool>,
    pub supports_reasoning: Option<bool>,
    pub input_cost_per_token: Option<f64>,
    pub output_cost_per_token: Option<f64>,
    pub cache_read_input_token_cost: Option<f64>,
    pub cache_creation_input_token_cost: Option<f64>,
}

/// One proxy deployment (`Deployment` upstream): a model name backed by one upstream model.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Deployment {
    pub model_name: String,
    /// `litellm_params.model`.
    pub model: Option<String>,
    pub info: Option<DeploymentInfo>,
}

/// A discovered chat model (`Discovered` upstream).
#[derive(Debug, Clone, PartialEq)]
pub struct Discovered {
    pub id: String,
    pub claude: bool,
    pub context: Option<i64>,
    pub output: Option<i64>,
    pub tools: bool,
    pub vision: bool,
    pub pdf: bool,
    pub reasoning: bool,
    pub cost: Option<Cost>,
}

/// The plugin's loaded state: the discovery cache key, the models' API base (`<root>/v1`) and the grouped models.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct State {
    pub key: String,
    pub base_url: String,
    pub models: Vec<Discovered>,
}

/// What the location's config documents say about the `litellm` provider (`readConfigured` upstream).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Configured {
    /// `settings.baseURL` as written (resolved where it is used).
    pub base_url: Option<String>,
    /// `settings.apiKey` when a non-empty string.
    pub api_key: Option<String>,
    pub headers: Option<HeaderMap>,
    /// Environment variable names from every document's `providers.litellm.env`.
    pub env_names: Vec<String>,
    /// The identity the last document naming one names for this provider (`identity` in
    /// `providers.litellm`; M3.3). The token itself is resolved by core's identity service —
    /// gated on the `identities` flag there, never here.
    pub identity: Option<String>,
}

/// `readConfigured`: settings folded over the documents, headers merged (`Provider.mergeHeaders`), env lists joined.
pub fn configured(sections: &[Value]) -> Configured {
    let settings = fold_settings(sections, PROVIDER_ID, None);
    let string = |key: &str| settings.as_ref().and_then(|s| s.get(key)).and_then(Value::as_str).map(str::to_string);
    let mut headers: Option<HeaderMap> = None;
    let mut env_names = Vec::new();
    // `items.findLast(item.identity)`: the last document that names an identity wins; documents
    // naming none leave it alone.
    let mut identity: Option<String> = None;
    for section in sections {
        let Some(provider) = section.get(PROVIDER_ID) else { continue };
        if let Some(raw) = provider.get("headers").and_then(Value::as_object) {
            let parsed: HeaderMap = raw.iter().filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string()))).collect();
            headers = merge_headers(headers.as_ref(), Some(&parsed));
        }
        if let Some(env) = provider.get("env").and_then(Value::as_array) {
            env_names.extend(env.iter().filter_map(Value::as_str).map(str::to_string));
        }
        if let Some(named) = provider.get("identity").and_then(Value::as_str).filter(|v| !v.is_empty()) {
            identity = Some(named.to_string());
        }
    }
    Configured {
        base_url: string("baseURL").filter(|url| !url.is_empty()),
        api_key: string("apiKey").filter(|key| !key.is_empty()),
        headers,
        env_names,
        identity,
    }
}

// ------------------------------------------------------------------------------------------------
// Decoding (effect Schema semantics: unknown keys are ignored, an optional key may be absent or null, and any
// mistyped field rejects the whole entry)
// ------------------------------------------------------------------------------------------------

/// Optional-nullable field: absent or null → `Some(None)`, present with the right type → `Some(Some(v))`, else `None`.
fn optional<T>(object: &Object, key: &str, decode: impl Fn(&Value) -> Option<T>) -> Option<Option<T>> {
    match object.get(key) {
        None | Some(Value::Null) => Some(None),
        Some(value) => decode(value).map(Some),
    }
}

fn string(value: &Value) -> Option<String> {
    value.as_str().map(str::to_string)
}

fn non_empty(value: &Value) -> Option<String> {
    value.as_str().filter(|v| !v.is_empty()).map(str::to_string)
}

fn number(value: &Value) -> Option<f64> {
    value.as_f64()
}

fn boolean(value: &Value) -> Option<bool> {
    value.as_bool()
}

fn decode_info(value: &Value) -> Option<Option<DeploymentInfo>> {
    match value {
        Value::Null => Some(None),
        Value::Object(object) => {
            let info = DeploymentInfo {
                mode: optional(object, "mode", string)?,
                max_input_tokens: optional(object, "max_input_tokens", number)?,
                max_output_tokens: optional(object, "max_output_tokens", number)?,
                supports_function_calling: optional(object, "supports_function_calling", boolean)?,
                supports_vision: optional(object, "supports_vision", boolean)?,
                supports_pdf_input: optional(object, "supports_pdf_input", boolean)?,
                supports_reasoning: optional(object, "supports_reasoning", boolean)?,
                input_cost_per_token: optional(object, "input_cost_per_token", number)?,
                output_cost_per_token: optional(object, "output_cost_per_token", number)?,
                cache_read_input_token_cost: optional(object, "cache_read_input_token_cost", number)?,
                cache_creation_input_token_cost: optional(object, "cache_creation_input_token_cost", number)?,
            };
            Some(Some(info))
        }
        _ => None,
    }
}

/// `decodeDeployment`: one `/v1/model/info` entry, `None` when it does not match the schema.
pub fn decode_deployment(value: &Value) -> Option<Deployment> {
    let object = value.as_object()?;
    let model_name = non_empty(object.get("model_name")?)?;
    let model = match object.get("litellm_params") {
        None | Some(Value::Null) => None,
        Some(Value::Object(params)) => optional(params, "model", string)?,
        Some(_) => return None,
    };
    let info = match object.get("model_info") {
        None | Some(Value::Null) => None,
        Some(raw) => decode_info(raw)?,
    };
    Some(Deployment { model_name, model, info })
}

/// `decodeListed`: one `/v1/models` entry, mapped onto a deployment with only its limits.
pub fn decode_listed(value: &Value) -> Option<Deployment> {
    let object = value.as_object()?;
    Some(Deployment {
        model_name: non_empty(object.get("id")?)?,
        model: None,
        info: Some(DeploymentInfo {
            mode: optional(object, "mode", string)?,
            max_input_tokens: optional(object, "max_input_tokens", number)?,
            max_output_tokens: optional(object, "max_output_tokens", number)?,
            ..DeploymentInfo::default()
        }),
    })
}

// ------------------------------------------------------------------------------------------------
// Grouping
// ------------------------------------------------------------------------------------------------

/// LiteLLM omits `mode` for deployments it has no metadata for, which are usually custom chat models, and serves
/// chat completions for "responses" models through its Responses API bridge.
const CHAT_MODES: &[&str] = &["chat", "responses"];

/// `group`: one model name can be several deployments that LiteLLM balances between, so a request may reach any
/// of them: the model gets the smallest limits and only the capabilities all of them report. Non-chat deployments
/// (embeddings, audio, …) drop the model.
pub fn group(deployments: &[Deployment]) -> Vec<Discovered> {
    let mut by_name: IndexMap<&str, Vec<&Deployment>> = IndexMap::new();
    for deployment in deployments {
        by_name.entry(deployment.model_name.as_str()).or_default().push(deployment);
    }
    let mut out = Vec::new();
    for (id, items) in by_name {
        let empty = DeploymentInfo::default();
        let infos: Vec<&DeploymentInfo> = items.iter().map(|d| d.info.as_ref().unwrap_or(&empty)).collect();
        if !infos.iter().all(|info| info.mode.as_deref().is_none_or(|mode| CHAT_MODES.contains(&mode))) {
            continue;
        }
        let all = |supports: &dyn Fn(&DeploymentInfo) -> Option<bool>| infos.iter().all(|info| supports(info) == Some(true));
        let first = infos[0];
        // A price below zero or not finite is not a price: the deployment is listed without cost.
        let priced = |v: f64| v.is_finite() && v >= 0.0;
        let cost = match (first.input_cost_per_token, first.output_cost_per_token) {
            (Some(input), Some(output)) if priced(input) && priced(output) => Some(Cost {
                tier: None,
                input: price(input),
                output: price(output),
                // Without a cache price, cached tokens are priced as input so a cost is never understated.
                cache: CostCache {
                    read: price(first.cache_read_input_token_cost.filter(|v| priced(*v)).unwrap_or(input)),
                    write: price(first.cache_creation_input_token_cost.filter(|v| priced(*v)).unwrap_or(input)),
                },
            }),
            _ => None,
        };
        out.push(Discovered {
            id: id.to_string(),
            claude: items[0].model.as_deref().unwrap_or(id).to_lowercase().contains("claude"),
            context: least(infos.iter().map(|i| i.max_input_tokens)),
            output: least(infos.iter().map(|i| i.max_output_tokens)),
            tools: all(&|info| info.supports_function_calling),
            vision: all(&|info| info.supports_vision),
            pdf: all(&|info| info.supports_pdf_input),
            reasoning: all(&|info| info.supports_reasoning),
            cost,
        });
    }
    out
}

/// `least`: the smallest known positive limit, floored, as upstream's `Math.floor(Math.min(...))`.
fn least(values: impl Iterator<Item = Option<f64>>) -> Option<i64> {
    values.filter_map(|v| v.filter(|n| *n > 0.0)).reduce(f64::min).map(|n| n.floor() as i64)
}

/// `price`: LiteLLM prices per token; OpenCode per million. Rounding drops the float noise of the conversion.
fn price(per_token: f64) -> f64 {
    (per_token * 1e12).round() / 1e6
}

// ------------------------------------------------------------------------------------------------
// The catalog plugin
// ------------------------------------------------------------------------------------------------

/// The provider and model transforms of `opencode.provider.litellm` (`ctx.provider.transform` upstream).
pub struct LiteLLM {
    pub state: Option<State>,
}

impl CatalogPlugin for LiteLLM {
    fn providers(&mut self, editor: &mut ProviderEditor) {
        let Some(state) = &self.state else { return };
        if state.models.is_empty() {
            return;
        }
        editor.update(PROVIDER_ID, |provider: &mut ProviderInfo| {
            provider.name = "LiteLLM".into();
            provider.integration_id = Some(PROVIDER_ID.into());
            provider.package = MODEL_PACKAGE.into();
            // Discovery succeeded, so the provider works without a stored key too, as a proxy without a master key does.
            provider.activation = Activation::Enabled;
            let mut settings = provider.settings.take().unwrap_or_default();
            settings.insert("baseURL".into(), Value::String(state.base_url.clone()));
            settings.insert("provider".into(), Value::String(PROVIDER_ID.into()));
            provider.settings = Some(settings);
        });
        for item in &state.models {
            editor.update_model(PROVIDER_ID, &item.id, |model| {
                model.model_id = item.id.clone();
                model.name = item.id.clone();
                // Tools and media stay off unless LiteLLM reports them, so a text-only model never receives an image.
                let mut input = vec!["text".to_string()];
                if item.vision {
                    input.push("image".into());
                }
                if item.pdf {
                    input.push("pdf".into());
                }
                model.capabilities = Capabilities { tools: item.tools, freeform: None, input, output: vec!["text".into()], temperature: None };
                if let Some(context) = item.context {
                    model.limit.context = context;
                }
                if let Some(output) = item.output {
                    model.limit.output = output;
                }
                if let Some(cost) = &item.cost {
                    model.cost = vec![cost.clone()];
                }
                // LiteLLM forwards Claude's `cache_control` breakpoints to Anthropic, Bedrock and Vertex.
                if item.claude {
                    let mut compatibility = model.compatibility.take().unwrap_or_default();
                    // `{cacheFormat: "anthropic", ...model.compatibility}` upstream: an existing spelling wins.
                    if compatibility.cache_format.is_none() {
                        compatibility.cache_format = Some("anthropic".into());
                    }
                    model.compatibility = Some(compatibility);
                }
                if item.reasoning {
                    let mut probe = model.clone();
                    probe.package = Some(MODEL_PACKAGE.into());
                    model.variants = super::variant::resolve_default(&probe);
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The fixture captured from LiteLLM 1.112.1 in upstream's `provider-litellm.test.ts` (null fields dropped),
    /// trimmed to the fields the schemas read.
    fn captured_info() -> Value {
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

    #[test]
    fn decodes_deployments_like_the_schema() {
        let info = captured_info();
        let data = info["data"].as_array().unwrap();
        // The nameless and mistyped entries are rejected whole; the rest decode.
        let decoded: Vec<Deployment> = data.iter().filter_map(decode_deployment).collect();
        assert_eq!(decoded.len(), 6);
        assert_eq!(decode_deployment(&json!({"model_name": ""})), None);
        assert_eq!(decode_deployment(&json!({"model_name": "m", "model_info": {"mode": 1}})), None);
        assert_eq!(decode_deployment(&json!({"model_name": "m", "model_info": null})).unwrap().info, None);
        assert_eq!(decode_listed(&json!({"id": "x"})).map(|d| d.model_name), Some("x".into()));
        assert_eq!(decode_listed(&json!({"id": "x", "max_input_tokens": "1"})), None);
    }

    #[test]
    fn groups_deployments_with_the_smallest_limits_and_shared_capabilities() {
        let info = captured_info();
        let data = info["data"].as_array().unwrap();
        let deployments: Vec<Deployment> = data.iter().filter_map(decode_deployment).collect();
        let discovered = group(&deployments);
        let ids: Vec<&str> = discovered.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, ["claude-sonnet", "stub-chat", "bare-custom"]);

        let claude = &discovered[0];
        assert!(claude.claude && claude.tools && claude.vision && claude.pdf && claude.reasoning);
        assert_eq!((claude.context, claude.output), (Some(200_000), Some(64_000)));
        let cost = claude.cost.as_ref().unwrap();
        assert_eq!((cost.input, cost.output, cost.cache.read, cost.cache.write), (3.0, 15.0, 0.3, 3.75));

        // Two deployments share this name, so it gets the smaller of their limits. Without cache prices, cached
        // tokens are priced as input rather than as free.
        let stub = &discovered[1];
        assert_eq!((stub.context, stub.output), (Some(32_768), Some(4_096)));
        assert!(stub.tools && !stub.vision && !stub.pdf && !stub.reasoning && !stub.claude);
        let cost = stub.cost.as_ref().unwrap();
        assert_eq!((cost.input, cost.output, cost.cache.read, cost.cache.write), (1.0, 2.0, 1.0, 1.0));

        let bare = &discovered[2];
        assert_eq!((bare.context, bare.output, bare.cost.as_ref()), (None, None, None));
        assert!(!bare.tools);
    }

    #[test]
    fn listed_models_fall_back_without_capabilities() {
        let body = json!({"data": [
            {"id": "stub-chat", "max_input_tokens": 65536, "max_output_tokens": 8192},
            {"id": "claude-sonnet", "mode": "chat", "max_input_tokens": 200000, "max_output_tokens": 64000},
        ]});
        let deployments: Vec<Deployment> = body["data"].as_array().unwrap().iter().filter_map(decode_listed).collect();
        let discovered = group(&deployments);
        let claude = discovered.iter().find(|d| d.id == "claude-sonnet").unwrap();
        assert!(!claude.tools && !claude.vision && !claude.pdf && !claude.reasoning);
        assert_eq!((claude.context, claude.output), (Some(200_000), Some(64_000)));
        assert!(claude.claude);
    }

    fn litellm_editor() -> ProviderEditor {
        let mut editor = ProviderEditor::new();
        let mut info = ProviderInfo::empty(PROVIDER_ID);
        info.settings = Some(serde_json::json!({"apiKey": "sk-key"}).as_object().cloned().unwrap());
        editor.add(info, vec![], None);
        editor
    }

    #[test]
    fn transforms_the_provider_and_its_models() {
        let info = captured_info();
        let data = info["data"].as_array().unwrap();
        let deployments: Vec<Deployment> = data.iter().filter_map(decode_deployment).collect();
        let discovered = group(&deployments);
        let mut editor = litellm_editor();
        LiteLLM { state: Some(State { key: "k".into(), base_url: "http://proxy.test/v1".into(), models: discovered }) }.providers(&mut editor);
        let record = editor.get(PROVIDER_ID).unwrap();
        assert_eq!(record.provider.name, "LiteLLM");
        assert_eq!(record.provider.integration_id.as_deref(), Some(PROVIDER_ID));
        assert_eq!(record.provider.package, MODEL_PACKAGE);
        assert_eq!(record.provider.activation, Activation::Enabled);
        // Existing settings survive; the discovery base URL and provider name are overlaid.
        assert_eq!(
            serde_json::to_value(record.provider.settings.as_ref().unwrap()).unwrap(),
            json!({"apiKey": "sk-key", "baseURL": "http://proxy.test/v1", "provider": "litellm"})
        );

        let claude = &record.models["claude-sonnet"];
        assert_eq!(claude.capabilities.tools, true);
        assert_eq!(claude.capabilities.input, ["text", "image", "pdf"]);
        assert_eq!(claude.capabilities.output, ["text"]);
        assert_eq!((claude.limit.context, claude.limit.output), (200_000, 64_000));
        assert_eq!(claude.cost.len(), 1);
        assert_eq!(claude.compatibility.as_ref().and_then(|c| c.cache_format.as_deref()), Some("anthropic"));
        let variant_ids: Vec<&str> = claude.variants.iter().map(|v| v.id.as_str()).collect();
        assert_eq!(variant_ids, ["low", "medium", "high"]);

        let stub = &record.models["stub-chat"];
        assert_eq!(stub.capabilities.input, ["text"]);
        assert_eq!(stub.compatibility.as_ref().and_then(|c| c.cache_format.as_deref()), None);
        assert!(stub.variants.is_empty());
    }

    #[test]
    fn an_empty_state_leaves_the_provider_alone() {
        let mut editor = litellm_editor();
        LiteLLM { state: Some(State::default()) }.providers(&mut editor);
        assert_eq!(editor.get(PROVIDER_ID).unwrap().provider.package, "");
        LiteLLM { state: None }.providers(&mut editor);
        assert_eq!(editor.get(PROVIDER_ID).unwrap().provider.package, "");
    }

    #[test]
    fn configured_folds_settings_headers_and_env() {
        let sections = vec![
            json!({"litellm": {"settings": {"baseURL": "http://a.test", "apiKey": "k1"}, "headers": {"X-Tenant": "one"}, "env": ["MY_KEY"], "identity": "vault"}}),
            json!({"litellm": {"settings": {"baseURL": "http://b.test/v1"}, "headers": {"x-tenant": "two", "X-Other": "x"}, "env": ["OTHER_KEY"], "identity": "acme"}}),
            json!({"litellm": {"settings": {"baseURL": "http://c.test"}}}),
            json!({"other": {"settings": {"baseURL": "http://ignored.test"}}}),
        ];
        let configured = configured(&sections);
        assert_eq!(configured.base_url.as_deref(), Some("http://c.test"));
        assert_eq!(configured.api_key.as_deref(), Some("k1"));
        assert_eq!(configured.headers.as_ref().unwrap().get("x-tenant").map(String::as_str), Some("two"));
        assert_eq!(configured.headers.as_ref().unwrap().get("X-Other").map(String::as_str), Some("x"));
        assert_eq!(configured.env_names, ["MY_KEY", "OTHER_KEY"]);
        // findLast: the last document naming an identity wins; a later document naming none keeps it.
        assert_eq!(configured.identity.as_deref(), Some("acme"));
    }
}
