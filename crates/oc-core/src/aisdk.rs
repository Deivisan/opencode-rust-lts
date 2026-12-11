//! AI SDK bridge for `aisdk:` packages (`core/src/aisdk.ts` `AISDK.Service`, a location node):
//! [`oc_ai::aisdk::AiSdkBridge`] over the oc-plugin sidecar. The sidecar is started on demand,
//! also for locations without plugins; the location's plugins' `aisdk.sdk` / `aisdk.language`
//! hooks and the internal provider plugins that register them (cohere, gitlab, perplexity,
//! sap-ai-core, vercel, dynamic) run there, gated like the other built-ins.

use std::sync::Arc;

use async_trait::async_trait;
use futures::StreamExt;
use futures::future::BoxFuture;
use oc_ai::aisdk::{AiSdkBridge, BridgeError, PartStream, StreamCall};
use oc_ai::error::TransportOperation;
use oc_ai::route::transport::{HttpHook, WireRequest, WireResponse};
use oc_plugin::{AisdkError, AisdkHttp, AisdkStreamRequest, LocationRef};
use serde_json::{Value, json};

use crate::plugins::Plugins;

/// The bridge of one location.
pub struct LocationBridge {
    plugins: Arc<Plugins>,
    key: String,
}

impl LocationBridge {
    pub fn new(plugins: Arc<Plugins>, key: impl Into<String>) -> Self {
        Self { plugins, key: key.into() }
    }

    fn location(&self) -> LocationRef {
        LocationRef::new(self.key.clone())
    }
}

fn operation(name: &str) -> TransportOperation {
    if name == "request" { TransportOperation::Request } else { TransportOperation::Read }
}

fn bridge_error(error: AisdkError) -> BridgeError {
    match error {
        AisdkError::Provider { operation: op, shape } => BridgeError::Provider { operation: operation(&op), shape },
        // A model that failed to load at stream time (e.g. after a sidecar restart).
        AisdkError::Init { detail } => BridgeError::Provider {
            operation: TransportOperation::Request,
            shape: json!({ "kind": "unknown", "message": detail.unwrap_or_else(|| "Provider request failed".into()) }),
        },
        AisdkError::Host(message) => BridgeError::Host(message),
    }
}

impl AiSdkBridge for LocationBridge {
    fn load(&self, model: Value) -> BoxFuture<'static, Result<(), Option<String>>> {
        let plugins = self.plugins.clone();
        let location = self.location();
        let enabled = plugins.enabled(&self.key);
        Box::pin(async move {
            let host = plugins.host_or_create().clone();
            host.aisdk_load(&location, model, enabled).await.map_err(|error| match error {
                AisdkError::Init { detail } => detail,
                AisdkError::Provider { shape, .. } => shape.get("message").and_then(Value::as_str).map(String::from),
                AisdkError::Host(message) => Some(message),
            })
        })
    }

    fn stream(&self, call: StreamCall) -> BoxFuture<'static, Result<PartStream, BridgeError>> {
        let plugins = self.plugins.clone();
        let location = self.location();
        let enabled = plugins.enabled(&self.key);
        // The identity placeholder strip rides on this call's hook: the routed `Authorization`
        // (when the model carries one) is read fresh from the model being streamed.
        let authorization = identity_authorization(&call.model);
        // Review 2026-12-11 (ALTO): an identity resolution must always strip the placeholder, even
        // when the location has no `session.http` plugin (the default) — otherwise the sidecar sends
        // `apiKey: "opencode-identity-bearer"` straight to the gateway and the routed bearer is lost.
        let identity = authorization.is_some()
            || call.model.pointer("/settings/apiKey").and_then(Value::as_str)
                == Some(oc_ai::catalog::resolve::IDENTITY_KEY);
        Box::pin(async move {
            let host = plugins.host_or_create().clone();
            let http: Option<Arc<dyn AisdkHttp>> = match (call.hook, identity) {
                (Some(hook), _) => Some(Arc::new(HookBridge { hook, authorization: authorization.clone() })),
                (None, true) => Some(Arc::new(HookBridge { hook: Arc::new(PassthroughHook), authorization: authorization.clone() })),
                (None, false) => None,
            };
            let parts = host
                .aisdk_stream(AisdkStreamRequest { location, model: call.model, options: call.options, http, enabled })
                .await
                .map_err(bridge_error)?;
            let parts: PartStream = Box::pin(parts.map(|item| item.map_err(bridge_error)));
            Ok(parts)
        })
    }
}

/// `session.http.*` hooks (oc-ai [`HttpHook`]) seen from the sidecar's fetch middleware. When the
/// streamed model is an identity resolution, `authorization` carries its routed bearer (upstream
/// `aisdk.ts` `identityBearer`): the placeholder key the sidecar package was built with is
/// stripped from the request URL and headers before the hook sends it, so neither the placeholder
/// nor a duplicated bearer reaches the wire — and with a referencing header there is no routed
/// `Authorization`, so only the strip happens (#69406).
struct HookBridge {
    hook: Arc<dyn HttpHook>,
    authorization: Option<String>,
}

/// A hook that changes nothing: installed so an identity AI SDK resolution always strips the
/// placeholder from the wire, even when the location has no `session.http` plugin.
struct PassthroughHook;

#[async_trait]
impl HttpHook for PassthroughHook {
    async fn request(&self, request: WireRequest) -> Result<WireRequest, String> {
        Ok(request)
    }
    async fn response(&self, _request: &WireRequest, response: WireResponse) -> Result<WireResponse, String> {
        Ok(response)
    }
    fn wants_response(&self) -> bool {
        false
    }
}

/// The routed `Authorization` of an identity model (`settings.apiKey` is the placeholder), read
/// from its headers; `None` for ordinary models and for referencing-header resolutions, whose
/// headers deliberately carry no `Authorization`.
fn identity_authorization(model: &Value) -> Option<String> {
    if model.get("settings").and_then(|s| s.get("apiKey")).and_then(Value::as_str) != Some(oc_ai::catalog::resolve::IDENTITY_KEY) {
        return None;
    }
    model
        .get("headers")?
        .as_object()?
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("authorization"))
        .and_then(|(_, value)| value.as_str())
        .map(str::to_string)
        .filter(|value| !value.is_empty() && !value.contains(oc_ai::catalog::resolve::IDENTITY_KEY))
}

/// Removes the identity placeholder from a wire request (upstream `identityBearer`): query
/// parameters and headers carrying it are dropped, and `authorization` — when the resolution
/// routed one — replaces any `Authorization` value. A request without the placeholder and
/// without a routed authorization passes through unchanged.
fn strip_identity_placeholder(
    url: &str,
    headers: &indexmap::IndexMap<String, String>,
    authorization: Option<&str>,
) -> (String, indexmap::IndexMap<String, String>) {
    let placeholder = oc_ai::catalog::resolve::IDENTITY_KEY;
    let (base, fragment) = match url.split_once('#') {
        Some((base, fragment)) => (base, Some(fragment)),
        None => (url, None),
    };
    let mut cleaned = match base.split_once('?') {
        Some((path, query)) => {
            let kept: Vec<&str> =
                query.split('&').filter(|pair| !pair.split_once('=').map(|(_, value)| value).unwrap_or("").contains(placeholder)).collect();
            if kept.is_empty() { path.to_string() } else { format!("{path}?{}", kept.join("&")) }
        }
        None => base.to_string(),
    };
    if let Some(fragment) = fragment {
        cleaned.push('#');
        cleaned.push_str(fragment);
    }
    let mut out: indexmap::IndexMap<String, String> =
        headers.iter().filter(|(_, value)| !value.contains(placeholder)).map(|(k, v)| (k.clone(), v.clone())).collect();
    if let Some(authorization) = authorization {
        out.retain(|key, _| !key.eq_ignore_ascii_case("authorization"));
        out.insert("authorization".into(), authorization.to_string());
    }
    (cleaned, out)
}

fn headers(value: &Value) -> indexmap::IndexMap<String, String> {
    value
        .as_object()
        .map(|o| o.iter().map(|(k, v)| (k.to_ascii_lowercase(), v.as_str().map(String::from).unwrap_or_else(|| v.to_string()))).collect())
        .unwrap_or_default()
}

fn wire_request(value: &Value) -> WireRequest {
    WireRequest {
        url: value.get("url").and_then(Value::as_str).unwrap_or_default().to_string(),
        method: value.get("method").and_then(Value::as_str).unwrap_or("GET").to_string(),
        headers: headers(value.get("headers").unwrap_or(&Value::Null)),
        body: value.get("body").and_then(Value::as_str).map(String::from),
    }
}

fn request_json(request: &WireRequest) -> Value {
    json!({ "url": request.url, "method": request.method, "headers": request.headers, "body": request.body })
}

#[async_trait]
impl AisdkHttp for HookBridge {
    async fn request(&self, request: Value) -> Result<Value, String> {
        let mut wire = wire_request(&request);
        let (url, headers) = strip_identity_placeholder(&wire.url, &wire.headers, self.authorization.as_deref());
        wire.url = url;
        wire.headers = headers;
        let (out, answer) = self.hook.request_or_answer(wire).await?;
        let mut sent = request_json(&out);
        // The response a request hook answered with: the sidecar then sends nothing (2.4.5, #67635).
        if let Some(answer) = answer {
            sent["response"] = json!({ "status": answer.status, "statusText": answer.status_text, "headers": answer.headers, "body": answer.body });
        }
        Ok(sent)
    }

    async fn response(&self, request: Value, response: Value) -> Result<Value, String> {
        let response = WireResponse {
            status: response.get("status").and_then(Value::as_u64).unwrap_or(200) as u16,
            status_text: response.get("statusText").and_then(Value::as_str).unwrap_or_default().to_string(),
            headers: headers(response.get("headers").unwrap_or(&Value::Null)),
            body: response.get("body").and_then(Value::as_str).map(String::from),
        };
        let out = self.hook.response(&wire_request(&request), response).await?;
        Ok(json!({ "status": out.status, "statusText": out.status_text, "headers": out.headers, "body": out.body }))
    }

    fn wants_response(&self) -> bool {
        self.hook.wants_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oc_ai::catalog::resolve::IDENTITY_KEY;
    use serde_json::json;

    fn map(pairs: &[(&str, &str)]) -> indexmap::IndexMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    /// The placeholder never reaches the wire: query params and headers carrying it are dropped,
    /// the routed bearer (when the resolution routed one) replaces `Authorization`, and a
    /// referencing-header resolution (`authorization: None`) adds none back.
    #[test]
    fn strip_removes_the_placeholder_and_routes_the_bearer() {
        let sent = map(&[
            ("authorization", &format!("Bearer {IDENTITY_KEY}")),
            ("x-api-key", IDENTITY_KEY),
            ("x-custom", "identity-tok"),
            ("content-type", "application/json"),
        ]);
        let (url, out) = strip_identity_placeholder(
            &format!("https://gateway.test/v1/chat?key={IDENTITY_KEY}&stream=true#frag"),
            &sent,
            Some("Bearer identity-tok"),
        );
        assert_eq!(url, "https://gateway.test/v1/chat?stream=true#frag");
        assert_eq!(out.get("x-custom").map(String::as_str), Some("identity-tok"));
        assert_eq!(out.get("x-api-key"), None);
        let authorizations: Vec<&String> = out.keys().filter(|k| k.eq_ignore_ascii_case("authorization")).collect();
        assert_eq!(authorizations.len(), 1);
        assert_eq!(out["authorization"], "Bearer identity-tok");
        assert!(!out.values().any(|v| v.contains(IDENTITY_KEY)));

        let (_, out) = strip_identity_placeholder("https://gateway.test/v1/chat", &sent, None);
        assert_eq!(out.get("authorization"), None, "referencing-header case: no bearer is added back");
        assert_eq!(out.get("x-custom").map(String::as_str), Some("identity-tok"));
    }

    #[test]
    fn strip_leaves_ordinary_requests_unchanged() {
        let sent = map(&[("authorization", "Bearer real-key"), ("x-custom", "v")]);
        let (url, out) = strip_identity_placeholder("https://gateway.test/v1/chat?stream=true", &sent, None);
        assert_eq!(url, "https://gateway.test/v1/chat?stream=true");
        assert_eq!(out, sent);
    }

    /// The routed bearer is read off the model being streamed, only while its key is the
    /// placeholder — a referencing-header model (no `Authorization` in its headers) routes none.
    #[test]
    fn identity_authorization_reads_only_placeholder_models() {
        let routed = json!({
            "settings": {"apiKey": IDENTITY_KEY},
            "headers": {"Authorization": "Bearer identity-tok", "x-api-key": "identity-tok"},
        });
        assert_eq!(identity_authorization(&routed).as_deref(), Some("Bearer identity-tok"));

        let referencing = json!({
            "settings": {"apiKey": IDENTITY_KEY},
            "headers": {"x-api-key": "identity-tok"},
        });
        assert_eq!(identity_authorization(&referencing), None);

        let ordinary = json!({
            "settings": {"apiKey": "real-key"},
            "headers": {"Authorization": "Bearer real-key"},
        });
        assert_eq!(identity_authorization(&ordinary), None);
    }
}
