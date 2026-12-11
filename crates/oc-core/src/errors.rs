//! `toSessionError` for provider errors (`core/session/to-session-error.ts`).

use oc_ai::{AIError, ErrorKind};
use oc_schema::types::{ErrorResponse, SessionError};
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

const TOKEN_SHARING: &[(&str, &str)] = &[
    ("subscription_sharing_user_not_eligible", "ChatGPT token sharing isn't available for this account. Connect with an API key or choose another provider."),
    ("subscription_sharing_usage_limit_exceeded", "ChatGPT usage limit reached. Check ChatGPT Settings → Usage for details."),
    (
        "subscription_sharing_workplace_individual_usage_limit_exceeded",
        "You've reached the usage limit your ChatGPT workspace admin set for you. Ask them to raise it in the OpenAI Admin Console.",
    ),
    ("subscription_sharing_usage_unavailable", "ChatGPT usage can't be checked right now. Try again later."),
    ("subscription_sharing_unsupported_capability", "This request uses a feature ChatGPT token sharing doesn't support. Remove the unsupported feature and try again."),
    ("subscription_sharing_route_not_supported", "ChatGPT token sharing doesn't support this API route. Check the configured endpoint and HTTP method."),
    ("subscription_sharing_invalid_user", "This ChatGPT connection is no longer valid. Reconnect to ChatGPT."),
    ("subscription_sharing_user_unavailable", "Your ChatGPT account is temporarily unavailable. Try again later."),
    ("chatpass_v2_scope_not_authorized", "This ChatGPT connection isn't authorized for this request. Reconnect to ChatGPT or choose another connection."),
    ("chatpass_v2_invalid_authorization_context", "This ChatGPT connection isn't authorized for this request. Reconnect to ChatGPT or choose another connection."),
];

/// The next step OpenCode Console offers on a Go refusal (`schema/go-refusal.ts`): clients label it by kind and
/// open its URL.
#[derive(Debug, Clone, PartialEq)]
pub struct GoAction {
    pub kind: String,
    pub url: String,
}

/// What OpenCode Console's Go refusal says in its envelope's top-level `metadata`, from a provider error body.
/// A field the gateway adds later, or one of the wrong shape, decodes as absent instead of discarding the rest.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GoRefusal {
    pub workspace: Option<String>,
    pub reason: Option<String>,
    pub resumes_at: Option<f64>,
    pub limit_name: Option<String>,
    pub product: Option<String>,
    pub action: Option<GoAction>,
    pub secondary: Option<GoAction>,
}

const GO_REASONS: &[&str] = &["none", "upcoming", "lapsed", "paused", "ended"];
const GO_ACTION_KINDS: &[&str] = &["renew", "pay", "update_payment", "resume", "extra_usage", "upgrade"];

/// Any provider can send an error body, so only an action that opens OpenCode Console over HTTPS is offered.
fn go_action(value: Option<&Value>) -> Option<GoAction> {
    let o = value.and_then(Value::as_object)?;
    let kind = o.get("kind").and_then(Value::as_str).filter(|k| GO_ACTION_KINDS.contains(k))?;
    let url = url::Url::parse(o.get("url").and_then(Value::as_str)?).ok()?;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let host = url.host_str()?;
    (host == "opencode.ai" || host.ends_with(".opencode.ai")).then(|| GoAction { kind: kind.into(), url: url.to_string() })
}

/// `GoRefusal.decode(body)`: the refusal in a provider error body, or `None` without top-level `metadata`.
pub fn decode_go_refusal(body: Option<&str>) -> Option<GoRefusal> {
    static WORKSPACE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^(org|wrk)_[A-Za-z0-9_-]+$").unwrap());
    let value: Value = serde_json::from_str(body?).ok()?;
    let metadata = value.get("metadata")?.as_object()?;
    let text = |key: &str| metadata.get(key).and_then(Value::as_str).map(String::from);
    Some(GoRefusal {
        workspace: text("workspace").filter(|w| WORKSPACE.is_match(w)),
        reason: text("reason").filter(|r| GO_REASONS.contains(&r.as_str())),
        resumes_at: metadata.get("resumesAt").and_then(Value::as_str).and_then(oc_ai::js_date::parse),
        limit_name: text("limitName"),
        product: text("product"),
        action: go_action(metadata.get("action")),
        secondary: go_action(metadata.get("secondary")),
    })
}

/// `GoRefusal.goPage`: the workspace's Go page in OpenCode Console, or Console's own Go page unnamed.
pub fn go_page(workspace: Option<&str>) -> String {
    match workspace {
        Some(w) => {
            let mut encoded = String::new();
            for b in w.bytes() {
                let c = b as char;
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '!' | '~' | '*' | '\'' | '(' | ')') {
                    encoded.push(c);
                } else {
                    encoded.push_str(&format!("%{b:02X}"));
                }
            }
            format!("https://opencode.ai/console/{encoded}/go")
        }
        None => "https://opencode.ai/console/go".into(),
    }
}

pub fn from_ai(e: &AIError) -> SessionError {
    // OpenCode Console refuses a lapsed, paused or ended Go subscription with 403 and says why in its metadata, so
    // it reads as Go's standing, not as a credential to replace.
    let go_access = matches!(e.kind, ErrorKind::Authentication)
        && e.http.as_ref().is_some_and(|h| h.status == 403)
        && decode_go_refusal(e.body.as_deref()).is_some_and(|r| r.reason.is_some() && r.workspace.is_some());
    let kind = match &e.kind {
        ErrorKind::RateLimit { .. } => "provider.rate-limit",
        ErrorKind::Authentication => {
            if go_access {
                "provider.go-access"
            } else {
                "provider.auth"
            }
        }
        ErrorKind::QuotaExceeded { .. } => "provider.quota",
        ErrorKind::ContentPolicy => "provider.content-filter",
        ErrorKind::Transport { .. } => "provider.transport",
        ErrorKind::ProviderInternal { .. } => "provider.internal",
        ErrorKind::InvalidProviderOutput { .. } => "provider.invalid-output",
        ErrorKind::InvalidRequest { .. } => "provider.invalid-request",
        ErrorKind::UnsupportedOperation { .. } => "provider.unsupported-operation",
        ErrorKind::NoRoute { .. } => "provider.no-route",
        ErrorKind::UnknownProvider => "provider.unknown",
        ErrorKind::Timeout { .. } => "provider.timeout",
        // `toSessionError` (2.5.1): an AnswerCutOff reads as its stop, a JobIncomplete as an invalid request.
        ErrorKind::AnswerCutOff { stop, .. } => match stop {
            oc_ai::error::CutOffStop::ContentFilter => "provider.content-filter",
            oc_ai::error::CutOffStop::OutputLimit => "output-limit",
        },
        ErrorKind::JobIncomplete { .. } => "provider.invalid-request",
    };
    let message = e
        .body
        .as_deref()
        .and_then(|b| TOKEN_SHARING.iter().find(|(code, _)| b.contains(code)).map(|(_, m)| m.to_string()))
        .unwrap_or_else(|| e.message.clone());
    let retry_after_ms = match &e.kind {
        ErrorKind::RateLimit { retry_after_ms, .. }
        | ErrorKind::QuotaExceeded { retry_after_ms }
        | ErrorKind::ProviderInternal { retry_after_ms } => {
            retry_after_ms.filter(|ms| ms.is_finite() && *ms >= 0.0).map(|ms| ms.ceil() as u64)
        }
        _ => None,
    };
    let error = SessionError {
        kind: kind.into(),
        message,
        status: e.http.as_ref().map(|h| h.status),
        response: e.body.clone().map(|body| ErrorResponse { body }),
        retry_after_ms,
    };
    let body = e.body.as_deref().unwrap_or_default();
    // ChatGPT's usage limit arrives in HTTP and stream errors alike, whatever their reason, so its code decides the type.
    if body.contains("subscription_sharing_usage_limit_exceeded") {
        return SessionError { kind: "provider.chatgpt-limit".into(), ..error };
    }
    if body.contains("subscription_sharing_workplace_individual_usage_limit_exceeded") {
        return SessionError { kind: "provider.chatgpt-workspace-limit".into(), ..error };
    }
    // Names the network as the problem, so a DNS outage doesn't read like a broken model or provider.
    if let ErrorKind::Transport { url, .. } = &e.kind
        && crate::retry::is_unreachable(e)
    {
        let host = url.as_deref().and_then(|u| url::Url::parse(u).ok()).and_then(|u| u.host_str().map(String::from)).filter(|h| !h.is_empty());
        let host = host.as_deref().unwrap_or("the provider");
        return SessionError { message: format!("Can't reach {host}. Check the network connection. ({})", e.message), ..error };
    }
    if !matches!(e.kind, ErrorKind::QuotaExceeded { .. }) {
        return error;
    }
    // The OpenCode free tier's quota error asks the user to connect a provider or subscribe.
    if body.contains("FreeUsageLimitError") {
        return SessionError { kind: "provider.free-limit".into(), message: FREE_USAGE_LIMIT_MESSAGE.into(), ..error };
    }
    // OpenCode Console names what a refusing budget covers, in its envelope's metadata or, for Google
    // clients, ErrorInfo.
    if body.contains("BudgetLimitError") {
        static COVERAGE_MODELS: Lazy<Regex> = Lazy::new(|| Regex::new(r#""coverage"\s*:\s*"models""#).unwrap());
        return if COVERAGE_MODELS.is_match(body) {
            SessionError { kind: "provider.model-budget-limit".into(), message: MODEL_BUDGET_LIMIT_MESSAGE.into(), ..error }
        } else {
            SessionError { kind: "provider.budget-limit".into(), message: BUDGET_LIMIT_MESSAGE.into(), ..error }
        };
    }
    // OpenCode Console names the Go limit that refused the request (5 hour, weekly or monthly) in its envelope's
    // metadata.
    if body.contains("GoUsageLimitError") {
        static LIMIT_NAME: Lazy<Regex> = Lazy::new(|| Regex::new(r#""limitName"\s*:\s*"([^"]+)""#).unwrap());
        let name = LIMIT_NAME.captures(body).map(|c| format!("{} ", &c[1])).unwrap_or_default();
        return SessionError {
            kind: "provider.go-limit".into(),
            message: format!(
                "OpenCode Go {name}usage limit reached. Switch to a free model, or turn on Extra Usage on the Go page in OpenCode Console to keep going."
            ),
            ..error
        };
    }
    error
}

const FREE_USAGE_LIMIT_MESSAGE: &str =
    "Free usage limit reached. Connect a provider or subscribe to OpenCode Go to keep going, or switch models.";
const BUDGET_LIMIT_MESSAGE: &str = "Workspace usage limit reached. Model use is paused until the limit resets.";
const MODEL_BUDGET_LIMIT_MESSAGE: &str = "You've reached the spend limit for this model. Switch models to keep going.";

/// Generic fallback (`{type:"unknown", message}`).
pub fn unknown(e: &anyhow::Error) -> SessionError {
    if let Some(ai) = e.downcast_ref::<AIError>() {
        return from_ai(ai);
    }
    if let Some(step) = e.downcast_ref::<StepFailed>() {
        return step.0.clone();
    }
    SessionError::new("unknown", e.to_string())
}

/// `StepFailedError`
#[derive(Debug, Clone, thiserror::Error)]
#[error("{}", .0.message)]
pub struct StepFailed(pub SessionError);

#[cfg(test)]
mod tests {
    use super::*;
    use indexmap::IndexMap;
    use serde_json::json;

    fn ai(kind: ErrorKind, message: &str) -> AIError {
        AIError::new(kind, message)
    }

    // session-error.test.ts: provider session errors carry `retryAfterMs` when the AI error has it.
    #[test]
    fn retry_after_on_provider_errors() {
        let json = |e: SessionError| serde_json::to_value(e).unwrap();
        assert_eq!(
            json(from_ai(&ai(ErrorKind::RateLimit { retry_after_ms: Some(123.0), rate_limit: None }, "rate"))),
            json!({"type": "provider.rate-limit", "message": "rate", "retryAfterMs": 123})
        );
        assert_eq!(
            json(from_ai(&ai(ErrorKind::QuotaExceeded { retry_after_ms: Some(456.0) }, "quota"))),
            json!({"type": "provider.quota", "message": "quota", "retryAfterMs": 456})
        );
        assert_eq!(
            json(from_ai(&ai(ErrorKind::ProviderInternal { retry_after_ms: Some(789.0) }, "internal"))),
            json!({"type": "provider.internal", "message": "internal", "retryAfterMs": 789})
        );
        assert_eq!(json(from_ai(&ai(ErrorKind::Authentication, "auth"))), json!({"type": "provider.auth", "message": "auth"}));
    }

    // "separates the free usage limit from paid rate limits, Go quota, and other providers' 429s"
    #[test]
    fn free_usage_limit() {
        let fail = |url: &str, body: serde_json::Value, retry_after: &str| {
            let mut headers = IndexMap::new();
            headers.insert("retry-after".to_string(), retry_after.to_string());
            oc_ai::error::http_failure(
                "Rate limit exceeded. Please try again later.".into(),
                Some(url),
                Some(429),
                &headers,
                Some(body.to_string()),
            )
        };
        let free_body = json!({"type": "error", "error": {"type": "FreeUsageLimitError", "message": "Rate limit exceeded. Please try again later."}});
        let free = fail("https://opencode.ai/inference/openai/v1/chat/completions", free_body.clone(), "3600");
        assert!(!free.is_retryable());
        assert_eq!(
            serde_json::to_value(from_ai(&free)).unwrap(),
            json!({
                "type": "provider.free-limit",
                "message": "Free usage limit reached. Connect a provider or subscribe to OpenCode Go to keep going, or switch models.",
                "status": 429,
                "response": {"body": free_body.to_string()},
                "retryAfterMs": 3_600_000,
            })
        );
        let paid = fail(
            "https://opencode.ai/inference/openai/v1/chat/completions",
            json!({"error": {"type": "server_error", "message": "Upstream request failed: Rate limit exceeded."}}),
            "45",
        );
        assert!(paid.is_retryable());
        let e = from_ai(&paid);
        assert_eq!((e.kind.as_str(), e.retry_after_ms), ("provider.rate-limit", Some(45_000)));
        let go_body = json!({
            "type": "error",
            "error": {"type": "GoUsageLimitError", "message": "Go usage limit exceeded"},
            "metadata": {"workspace": "wrk_go_limit", "limitName": "5 hour"},
        });
        let go = fail("https://opencode.ai/inference/go/openai/v1/chat/completions", go_body.clone(), "120");
        assert!(!go.is_retryable());
        assert_eq!(
            serde_json::to_value(from_ai(&go)).unwrap(),
            json!({
                "type": "provider.go-limit",
                "message": "OpenCode Go 5 hour usage limit reached. Switch to a free model, or turn on Extra Usage on the Go page in OpenCode Console to keep going.",
                "status": 429,
                "response": {"body": go_body.to_string()},
                "retryAfterMs": 120_000,
            })
        );
        let unnamed = fail(
            "https://opencode.ai/inference/go/openai/v1/chat/completions",
            json!({"type": "error", "error": {"type": "GoUsageLimitError", "message": "Go usage limit exceeded"}}),
            "120",
        );
        assert_eq!(
            from_ai(&unnamed).message,
            "OpenCode Go usage limit reached. Switch to a free model, or turn on Extra Usage on the Go page in OpenCode Console to keep going."
        );
        let credit = oc_ai::error::http_failure(
            "Credit limit exceeded.".into(),
            Some("https://opencode.ai/inference/openai/v1/chat/completions"),
            Some(402),
            &IndexMap::new(),
            Some(json!({"type": "error", "error": {"type": "CreditLimitExceeded", "message": "Credit limit exceeded."}}).to_string()),
        );
        assert_eq!(from_ai(&credit).kind, "provider.quota");
        let other = fail(
            "https://api.openai.com/v1/chat/completions",
            json!({"error": {"type": "rate_limit_error", "message": "Too many requests"}}),
            "10",
        );
        assert!(other.is_retryable());
        let e = from_ai(&other);
        assert_eq!((e.kind.as_str(), e.retry_after_ms), ("provider.rate-limit", Some(10_000)));
    }

    // "tells a budget on the requested model from one pausing all model use"
    #[test]
    fn budget_limits() {
        let refuse = |body: &serde_json::Value| {
            oc_ai::error::http_failure(
                "A budget policy for this model has been reached.".into(),
                Some("https://opencode.ai/inference/openai/v1/chat/completions"),
                Some(429),
                &IndexMap::new(),
                Some(body.to_string()),
            )
        };
        let model_body = json!({
            "type": "error",
            "error": {"type": "BudgetLimitError", "message": "A budget policy for this model has been reached."},
            "metadata": {"coverage": "models", "resetsAt": "2026-11-01T00:00:00.000Z"},
        });
        let model = refuse(&model_body);
        assert!(!model.is_retryable());
        assert_eq!(
            serde_json::to_value(from_ai(&model)).unwrap(),
            json!({
                "type": "provider.model-budget-limit",
                "message": "You've reached the spend limit for this model. Switch models to keep going.",
                "status": 429,
                "response": {"body": model_body.to_string()},
            })
        );
        // Google clients get Google's envelope, with the same metadata in its ErrorInfo.
        let all = refuse(&json!({
            "error": {
                "code": 429,
                "status": "RESOURCE_EXHAUSTED",
                "message": "Policy budget exceeded",
                "details": [{
                    "@type": "type.googleapis.com/google.rpc.ErrorInfo",
                    "reason": "BudgetLimitError",
                    "domain": "opencode.ai",
                    "metadata": {"coverage": "all", "resetsAt": "2026-11-01T00:00:00.000Z"},
                }],
            }
        }));
        assert!(!all.is_retryable());
        let e = from_ai(&all);
        assert_eq!(e.kind, "provider.budget-limit");
        assert_eq!(e.message, "Workspace usage limit reached. Model use is paused until the limit resets.");
    }

    // "types the ChatGPT usage limit whichever way the failure arrives"
    #[test]
    fn chatgpt_limit() {
        let body = json!({"error": {"code": "subscription_sharing_usage_limit_exceeded", "message": "Limit"}}).to_string();
        for kind in [ErrorKind::RateLimit { retry_after_ms: None, rate_limit: None }, ErrorKind::UnknownProvider] {
            let mut error = AIError::new(kind, "Request failed");
            error.body = Some(body.clone());
            assert_eq!(
                serde_json::to_value(from_ai(&error)).unwrap(),
                json!({
                    "type": "provider.chatgpt-limit",
                    "message": "ChatGPT usage limit reached. Check ChatGPT Settings → Usage for details.",
                    "response": {"body": body},
                })
            );
        }
    }

    // "types the ChatGPT workspace usage limit" (2.4.1) and "explains ChatGPT token-sharing failures".
    #[test]
    fn workspace_individual_limit() {
        let mut error = AIError::new(ErrorKind::RateLimit { retry_after_ms: None, rate_limit: None }, "Too many requests");
        error.body = Some(json!({"error": {"code": "subscription_sharing_workplace_individual_usage_limit_exceeded", "message": "Limit"}}).to_string());
        let e = from_ai(&error);
        assert_eq!(e.kind, "provider.chatgpt-workspace-limit");
        assert!(e.message.contains("workspace admin"));
        assert_eq!(e.message, "You've reached the usage limit your ChatGPT workspace admin set for you. Ask them to raise it in the OpenAI Admin Console.");
        assert!(oc_ai::catalog::openai::token_sharing_forbids_retry(error.body.as_deref()));
    }

    fn refusal_body(metadata: serde_json::Value) -> String {
        json!({"error": {"type": "permission_error", "message": "…"}, "metadata": metadata}).to_string()
    }

    // go-refusal.test.ts: reads the standing, when Go resumes and the action OpenCode Console offers.
    #[test]
    fn go_refusal_decode_reads_the_standing() {
        let r = decode_go_refusal(Some(&refusal_body(json!({
            "workspace": "wrk_go",
            "reason": "paused",
            "resumesAt": "2027-01-10T00:00:00.000Z",
            "action": {"kind": "resume", "url": "https://opencode.ai/console/wrk_go/go"}
        }))))
        .unwrap();
        assert_eq!(
            r,
            GoRefusal {
                workspace: Some("wrk_go".into()),
                reason: Some("paused".into()),
                resumes_at: oc_ai::js_date::parse("2027-01-10T00:00:00.000Z"),
                action: Some(GoAction { kind: "resume".into(), url: "https://opencode.ai/console/wrk_go/go".into() }),
                ..Default::default()
            }
        );
        assert!(r.resumes_at.is_some());
        // A usage limit's window, plan and both actions.
        let r = decode_go_refusal(Some(&refusal_body(json!({
            "workspace": "wrk_go",
            "limitName": "5 hour",
            "product": "go",
            "action": {"kind": "extra_usage", "url": "https://opencode.ai/console/wrk_go/go"},
            "secondary": {"kind": "upgrade", "url": "https://opencode.ai/console/wrk_go/go?upgrade=1"}
        }))))
        .unwrap();
        assert_eq!(r.limit_name.as_deref(), Some("5 hour"));
        assert_eq!(r.product.as_deref(), Some("go"));
        assert_eq!(r.action.as_ref().map(|a| a.kind.as_str()), Some("extra_usage"));
        assert_eq!(r.secondary.as_ref().map(|a| a.url.as_str()), Some("https://opencode.ai/console/wrk_go/go?upgrade=1"));
    }

    // go-refusal.test.ts: drops an unknown or malformed field and keeps the rest.
    #[test]
    fn go_refusal_decode_drops_malformed_fields() {
        let r = decode_go_refusal(Some(&refusal_body(json!({
            "workspace": "wrk_go", "reason": "later", "resumesAt": "soon", "action": {"kind": "teleport", "url": "x"}
        }))))
        .unwrap();
        assert_eq!(r, GoRefusal { workspace: Some("wrk_go".into()), ..Default::default() });
    }

    // go-refusal.test.ts: offers only actions that open OpenCode Console over HTTPS.
    #[test]
    fn go_refusal_decode_only_offers_console_https_actions() {
        let action = |url: &str| {
            decode_go_refusal(Some(&refusal_body(json!({"reason": "ended", "action": {"kind": "renew", "url": url}}))))
                .and_then(|r| r.action)
                .map(|a| a.url)
        };
        assert_eq!(action("https://opencode.ai/console/wrk_go/go?comeback=1").as_deref(), Some("https://opencode.ai/console/wrk_go/go?comeback=1"));
        assert_eq!(action("https://dev.opencode.ai/console/wrk_go/go").as_deref(), Some("https://dev.opencode.ai/console/wrk_go/go"));
        assert_eq!(action("https://opencode.ai.example.com/go"), None);
        assert_eq!(action("https://user:pass@opencode.ai/console/wrk_go/go"), None);
        assert_eq!(action("http://opencode.ai/console/wrk_go/go"), None);
        assert_eq!(action("javascript:alert(1)"), None);
    }

    // go-refusal.test.ts: ignores bodies without metadata and workspace IDs that aren't one.
    #[test]
    fn go_refusal_decode_ignores_bodies_without_metadata() {
        assert_eq!(decode_go_refusal(None), None);
        assert_eq!(decode_go_refusal(Some("not json")), None);
        assert_eq!(decode_go_refusal(Some(&json!({"error": {"message": "nope"}}).to_string())), None);
        let r = decode_go_refusal(Some(&refusal_body(json!({"workspace": "../../evil"})))).unwrap();
        assert_eq!(r.workspace, None);
    }

    #[test]
    fn go_refusal_page_links() {
        assert_eq!(go_page(Some("wrk_go")), "https://opencode.ai/console/wrk_go/go");
        assert_eq!(go_page(None), "https://opencode.ai/console/go");
    }

    // session-error.test.ts (2.4.6, #68522): types OpenCode Go's refusals apart from bad credentials.
    #[test]
    fn go_refusals_type_apart_from_bad_credentials() {
        const MESSAGE: &str = "An active OpenCode Go subscription is required to use OpenCode Go models.";
        let refuse = |body: serde_json::Value, status: u16| {
            from_ai(&oc_ai::error::http_failure(MESSAGE.into(), Some("https://opencode.ai/zen/go/v1/chat/completions"), Some(status), &IndexMap::new(), Some(body.to_string())))
        };
        let metadata = json!({
            "workspace": "wrk_go",
            "reason": "ended",
            "action": {"kind": "renew", "url": "https://opencode.ai/console/wrk_go/go?comeback=1"}
        });
        let openai = json!({"error": {"type": "permission_error", "message": MESSAGE}, "metadata": metadata});
        assert_eq!(
            serde_json::to_value(refuse(openai.clone(), 403)).unwrap(),
            json!({"type": "provider.go-access", "message": MESSAGE, "status": 403, "response": {"body": openai.to_string()}})
        );
        assert_eq!(refuse(json!({"type": "error", "error": {"type": "permission_error", "message": MESSAGE}, "metadata": metadata}), 403).kind, "provider.go-access");
        assert_eq!(refuse(json!({"error": {"code": 403, "status": "UNKNOWN", "message": MESSAGE}, "metadata": metadata}), 403).kind, "provider.go-access");
        // A Go Teams caller mismatch carries no standing, and any other 403 stays a credential problem.
        assert_eq!(refuse(json!({"error": {"type": "permission_error", "message": MESSAGE}}), 403).kind, "provider.auth");
        assert_eq!(refuse(json!({"error": {"type": "permission_error", "message": MESSAGE}, "metadata": {"workspace": "wrk_go"}}), 403).kind, "provider.auth");
        assert_eq!(refuse(json!({"error": {"type": "permission_error", "message": MESSAGE}, "metadata": {"reason": "ended"}}), 403).kind, "provider.auth");
        // The 403 gate: the same refusal at another status stays an auth error.
        assert_eq!(refuse(openai, 401).kind, "provider.auth");
    }
}
