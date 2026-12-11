//! `AIError` and provider-failure classification (`packages/ai/src/schema/errors.ts`,
//! `packages/ai/src/provider-error.ts`).

use indexmap::IndexMap;
use once_cell::sync::Lazy;
use regex::Regex;
use serde::Serialize;
use serde_json::Value;
use std::fmt;

/// `ProviderFailureClassification`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FailureClassification {
    ContextOverflow,
    PayloadTooLarge,
    /// The request carries more images, PDFs, audio or video than the provider allows (2.4.6, #68824).
    MediaLimit,
    /// The provider rejected reasoning state sent back to it, such as a thinking signature (2.4.5, #68182).
    InvalidReasoning,
}

impl FailureClassification {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ContextOverflow => "context-overflow",
            Self::PayloadTooLarge => "payload-too-large",
            Self::MediaLimit => "media-limit",
            Self::InvalidReasoning => "invalid-reasoning",
        }
    }
}

/// `HttpContext`: response URL, status and (lower-cased) headers.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HttpContext {
    pub url: String,
    pub status: u16,
    pub headers: IndexMap<String, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HttpRateLimitDetails {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<IndexMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining: Option<IndexMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset: Option<IndexMap<String, String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TransportType {
    Http,
    Websocket,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TransportOperation {
    Request,
    Read,
    Write,
}

/// `TimeoutScope` (2.5.1, #69285): which HTTP limit elapsed for a `Transport` `code: "Timeout"` failure
/// (`headers` / `chunk` / `total`), or a caller-supplied job-poll deadline (`poll`, the `Timeout` reason).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TimeoutScope {
    Headers,
    Chunk,
    Total,
    Poll,
}

impl TimeoutScope {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Headers => "headers",
            Self::Chunk => "chunk",
            Self::Total => "total",
            Self::Poll => "poll",
        }
    }
}

/// `AnswerCutOff.stop` (2.5.1, #69259): why a model stopped before finishing its answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CutOffStop {
    OutputLimit,
    ContentFilter,
}

impl CutOffStop {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::OutputLimit => "output-limit",
            Self::ContentFilter => "content-filter",
        }
    }
}

/// `JobIncomplete.state` (2.5.1, #69276): a queued job that has no result yet or will never have one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum JobIncompleteState {
    Running,
    Cancelled,
    Expired,
}

impl JobIncompleteState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Cancelled => "cancelled",
            Self::Expired => "expired",
        }
    }
}

/// Error reason, mirroring `AIErrorReason` tags.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "_tag")]
pub enum ErrorKind {
    InvalidRequest {
        #[serde(skip_serializing_if = "Option::is_none")]
        parameter: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        classification: Option<FailureClassification>,
    },
    UnsupportedOperation {
        operation: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        route: Option<String>,
    },
    NoRoute {
        route: String,
        provider: String,
        model: String,
    },
    Authentication,
    RateLimit {
        #[serde(rename = "retryAfterMs", skip_serializing_if = "Option::is_none")]
        retry_after_ms: Option<f64>,
        #[serde(rename = "rateLimit", skip_serializing_if = "Option::is_none")]
        rate_limit: Option<HttpRateLimitDetails>,
    },
    QuotaExceeded {
        #[serde(rename = "retryAfterMs", skip_serializing_if = "Option::is_none")]
        retry_after_ms: Option<f64>,
    },
    ContentPolicy,
    ProviderInternal {
        #[serde(rename = "retryAfterMs", skip_serializing_if = "Option::is_none")]
        retry_after_ms: Option<f64>,
    },
    Transport {
        transport: TransportType,
        operation: TransportOperation,
        #[serde(skip_serializing_if = "Option::is_none")]
        code: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        url: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        phase: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        delivery: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        recovery: Option<String>,
        /// Which HTTP limit elapsed, when `code` is `"Timeout"` (2.5.1, #69285).
        #[serde(skip_serializing_if = "Option::is_none")]
        timeout: Option<TimeoutScope>,
    },
    /// The model stopped before finishing its answer, at its output limit or a content filter (2.5.1, #69259).
    /// Only a plain-text call (`Client::text`, upstream's `ai.text`) fails with it, since its string cannot carry
    /// `finish.reason`; `partial` is the text that arrived.
    AnswerCutOff {
        stop: CutOffStop,
        partial: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        raw: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        #[serde(rename = "maxTokens", skip_serializing_if = "Option::is_none")]
        max_tokens: Option<f64>,
    },
    /// `result()` read a queued job that is still running, or was cancelled or expired (2.5.1, #69276).
    JobIncomplete {
        state: JobIncompleteState,
        #[serde(rename = "jobId")]
        job_id: String,
    },
    InvalidProviderOutput {
        /// Only `"incomplete-stream"`.
        #[serde(skip_serializing_if = "Option::is_none")]
        classification: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        route: Option<String>,
    },
    UnknownProvider,
    Timeout {
        #[serde(rename = "timeoutMs", skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<f64>,
    },
}

impl ErrorKind {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::InvalidRequest { .. } => "InvalidRequest",
            Self::UnsupportedOperation { .. } => "UnsupportedOperation",
            Self::NoRoute { .. } => "NoRoute",
            Self::Authentication => "Authentication",
            Self::RateLimit { .. } => "RateLimit",
            Self::QuotaExceeded { .. } => "QuotaExceeded",
            Self::ContentPolicy => "ContentPolicy",
            Self::ProviderInternal { .. } => "ProviderInternal",
            Self::Transport { .. } => "Transport",
            Self::AnswerCutOff { .. } => "AnswerCutOff",
            Self::JobIncomplete { .. } => "JobIncomplete",
            Self::InvalidProviderOutput { .. } => "InvalidProviderOutput",
            Self::UnknownProvider => "UnknownProvider",
            Self::Timeout { .. } => "Timeout",
        }
    }
}

/// The single error type of this crate (`AIError` with its `reason`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AIError {
    #[serde(flatten)]
    pub kind: ErrorKind,
    pub message: String,
    /// Complete original response body or triggering event.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http: Option<HttpContext>,
    /// Diagnostic rendering of the underlying cause.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
}

/// Alias used by the session runner.
pub type ProviderError = AIError;

impl fmt::Display for AIError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for AIError {}

impl AIError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self { kind, message: message.into(), body: None, http: None, cause: None }
    }
    pub fn with_body(mut self, body: impl Into<String>) -> Self {
        self.body = Some(body.into());
        self
    }
    pub fn with_http(mut self, http: Option<HttpContext>) -> Self {
        if self.http.is_none() {
            self.http = http;
        }
        self
    }
    pub fn with_cause(mut self, cause: impl fmt::Display) -> Self {
        self.cause = Some(cause.to_string());
        self
    }
    pub fn tag(&self) -> &'static str {
        self.kind.tag()
    }

    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::InvalidRequest { parameter: None, classification: None }, message)
    }
    pub fn unsupported(operation: &str, message: impl Into<String>, provider: Option<&str>, route: Option<&str>) -> Self {
        Self::new(
            ErrorKind::UnsupportedOperation {
                operation: operation.into(),
                provider: provider.map(Into::into),
                route: route.map(Into::into),
            },
            message,
        )
    }
    /// `eventError(route, message, body?)` → InvalidProviderOutput.
    pub fn invalid_output(route: &str, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::InvalidProviderOutput { classification: None, route: Some(route.into()) }, message)
    }
    pub fn incomplete_stream(route: &str, message: impl Into<String>) -> Self {
        Self::new(
            ErrorKind::InvalidProviderOutput {
                classification: Some("incomplete-stream".into()),
                route: Some(route.into()),
            },
            message,
        )
    }
    pub fn authentication(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Authentication, message)
    }
    pub fn unknown_provider(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::UnknownProvider, message)
    }
    pub fn provider_internal(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::ProviderInternal { retry_after_ms: None }, message)
    }
    pub fn transport(
        operation: TransportOperation,
        message: impl Into<String>,
        code: Option<&str>,
        url: Option<&str>,
    ) -> Self {
        Self::new(
            ErrorKind::Transport {
                transport: TransportType::Http,
                operation,
                code: code.map(Into::into),
                url: url.map(Into::into),
                phase: None,
                delivery: None,
                recovery: None,
                timeout: None,
            },
            message,
        )
    }

    /// A transport failure at one of the executor's HTTP limits (`code: "Timeout"` with its `timeout` scope,
    /// 2.5.1 #69285).
    pub fn transport_timeout(operation: TransportOperation, message: impl Into<String>, url: Option<&str>, scope: TimeoutScope) -> Self {
        Self::new(
            ErrorKind::Transport {
                transport: TransportType::Http,
                operation,
                code: Some("Timeout".into()),
                url: url.map(Into::into),
                phase: None,
                delivery: None,
                recovery: None,
                timeout: Some(scope),
            },
            message,
        )
    }

    /// `AnswerCutOff` (2.5.1, #69259): a plain-text answer cut off by the output limit or a content filter.
    pub fn answer_cut_off(
        message: impl Into<String>,
        stop: CutOffStop,
        partial: impl Into<String>,
        raw: Option<String>,
        detail: Option<String>,
        max_tokens: Option<f64>,
    ) -> Self {
        Self::new(ErrorKind::AnswerCutOff { stop, partial: partial.into(), raw, detail, max_tokens }, message)
    }

    /// `JobIncomplete` (2.5.1, #69276): `result()` read a job that is still running, or was cancelled or expired.
    pub fn job_incomplete(state: JobIncompleteState, job_id: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::JobIncomplete { state, job_id: job_id.into() }, message)
    }

    pub fn classification(&self) -> Option<FailureClassification> {
        match &self.kind {
            ErrorKind::InvalidRequest { classification, .. } => *classification,
            _ => None,
        }
    }

    pub fn is_context_overflow(&self) -> bool {
        self.classification() == Some(FailureClassification::ContextOverflow)
    }

    pub fn is_payload_too_large(&self) -> bool {
        self.classification() == Some(FailureClassification::PayloadTooLarge)
    }

    pub fn is_media_limit(&self) -> bool {
        self.classification() == Some(FailureClassification::MediaLimit)
    }

    /// `retryAfterMs` for `RateLimit` / `ProviderInternal` reasons (the ones retries wait for; a
    /// `QuotaExceeded` reason also carries it, for the session error).
    pub fn retry_after_ms(&self) -> Option<f64> {
        match &self.kind {
            ErrorKind::RateLimit { retry_after_ms, .. } | ErrorKind::ProviderInternal { retry_after_ms } => {
                *retry_after_ms
            }
            _ => None,
        }
    }

    /// `retryHint`: the provider's `x-should-retry` answer for a failed response. A successful
    /// response's header was sent before the failure happened (a connection dropped while the body
    /// streams), so it says nothing about it.
    pub fn retry_hint(&self) -> Option<bool> {
        let http = self.http.as_ref().filter(|h| h.status >= 400)?;
        match http.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("x-should-retry")).map(|(_, v)| v.as_str()) {
            Some("true") => Some(true),
            Some("false") => Some(false),
            _ => None,
        }
    }

    /// `isRetryable(error)` (`provider-error.ts:81-112`).
    pub fn is_retryable(&self) -> bool {
        if let Some(hint) = self.retry_hint() {
            return hint;
        }
        match &self.kind {
            ErrorKind::RateLimit { .. } | ErrorKind::ProviderInternal { .. } => true,
            ErrorKind::Transport { delivery, operation, .. } => {
                delivery.as_deref() != Some("rejected")
                    && (delivery.as_deref() != Some("accepted") || *operation == TransportOperation::Read)
            }
            ErrorKind::InvalidProviderOutput { classification, .. } => {
                classification.as_deref() == Some("incomplete-stream")
            }
            ErrorKind::UnknownProvider => true,
            _ => false,
        }
    }

    /// Interrupted stream: incomplete-stream output or a transport read failure.
    pub fn is_interrupted_stream(&self) -> bool {
        match &self.kind {
            ErrorKind::InvalidProviderOutput { classification, .. } => {
                classification.as_deref() == Some("incomplete-stream")
            }
            ErrorKind::Transport { operation, .. } => *operation == TransportOperation::Read,
            _ => false,
        }
    }

    /// HTTP status of the failed response, when the failure came from one (`AIError.status`).
    pub fn status(&self) -> Option<u16> {
        self.http.as_ref().map(|h| h.status)
    }

    /// The provider's error code from the response body or `x-amzn-errortype`, or the transport's system error
    /// code (`AIError.code`).
    pub fn code(&self) -> Option<String> {
        if let ErrorKind::Transport { code: Some(code), .. } = &self.kind {
            return Some(code.clone());
        }
        let from_body = self.body.as_deref().and_then(|body| provider_codes_str(body).into_iter().next());
        from_body.or_else(|| {
            self.http
                .as_ref()
                .and_then(|http| http.headers.get("x-amzn-errortype"))
                .map(|value| aws_error_type_str(value))
        })
    }

    /// `retryAfterMs` as the details report it: a rate limit's own value, else its `rateLimit` details; a quota
    /// or provider-internal reason's own value. (The public [`AIError::retry_after_ms`] stays scoped to the
    /// retryable reasons, as before.)
    fn details_retry_after_ms(&self) -> Option<f64> {
        match &self.kind {
            ErrorKind::RateLimit { retry_after_ms, rate_limit } => {
                retry_after_ms.or_else(|| rate_limit.as_ref().and_then(|details| details.retry_after_ms))
            }
            ErrorKind::QuotaExceeded { retry_after_ms } | ErrorKind::ProviderInternal { retry_after_ms } => {
                *retry_after_ms
            }
            _ => None,
        }
    }

    /// `AIError.details` (2.5.1): what went wrong, as plain data discriminated by `kind`. Since #69285 an
    /// `InvalidProviderOutput` that doesn't decode is `invalid-output` (sending again won't fix it) while an
    /// `incomplete-stream` one stays `provider`; a `Timeout` reason reports scope `poll` and a transport timeout
    /// reports the executor limit that elapsed, when known.
    pub fn details(&self) -> AIErrorDetails {
        let report = ProviderReport { status: self.status(), code: self.code() };
        match &self.kind {
            ErrorKind::RateLimit { .. } => {
                AIErrorDetails::RateLimit { report, retry_after_ms: self.details_retry_after_ms() }
            }
            ErrorKind::QuotaExceeded { .. } => {
                AIErrorDetails::QuotaExceeded { report, retry_after_ms: self.details_retry_after_ms() }
            }
            ErrorKind::InvalidRequest { parameter, classification } => match classification {
                Some(FailureClassification::ContextOverflow) => AIErrorDetails::ContextOverflow { report },
                Some(FailureClassification::PayloadTooLarge) => AIErrorDetails::PayloadTooLarge { report },
                Some(FailureClassification::MediaLimit) => AIErrorDetails::MediaLimit { report },
                Some(FailureClassification::InvalidReasoning) => AIErrorDetails::InvalidReasoning { report },
                None => AIErrorDetails::InvalidRequest { report, parameter: parameter.clone() },
            },
            ErrorKind::Authentication => AIErrorDetails::Auth { report },
            ErrorKind::ContentPolicy => AIErrorDetails::ContentFilter { report, partial: None, raw: None, detail: None },
            ErrorKind::ProviderInternal { .. } => {
                AIErrorDetails::Provider { report, retry_after_ms: self.details_retry_after_ms() }
            }
            // A stream that ended early may finish when sent again; output that doesn't decode won't.
            ErrorKind::InvalidProviderOutput { classification, route } => {
                if classification.as_deref() == Some("incomplete-stream") {
                    AIErrorDetails::Provider { report, retry_after_ms: None }
                } else {
                    AIErrorDetails::InvalidOutput { report, route: route.clone() }
                }
            }
            ErrorKind::UnknownProvider => AIErrorDetails::Provider { report, retry_after_ms: None },
            ErrorKind::Timeout { timeout_ms } => {
                AIErrorDetails::Timeout { scope: Some(TimeoutScope::Poll), timeout_ms: *timeout_ms }
            }
            // The executor reports its request and response deadlines as a transport failure with code `Timeout`.
            ErrorKind::Transport { code, timeout, .. } => {
                if code.as_deref() == Some("Timeout") {
                    AIErrorDetails::Timeout { scope: *timeout, timeout_ms: None }
                } else {
                    AIErrorDetails::Network { code: self.code() }
                }
            }
            ErrorKind::UnsupportedOperation { operation, .. } => {
                AIErrorDetails::Unsupported { operation: operation.clone() }
            }
            ErrorKind::AnswerCutOff { stop, partial, raw, detail, max_tokens } => match stop {
                CutOffStop::OutputLimit => AIErrorDetails::OutputLimit {
                    partial: partial.clone(),
                    raw: raw.clone(),
                    detail: detail.clone(),
                    max_tokens: *max_tokens,
                },
                CutOffStop::ContentFilter => AIErrorDetails::ContentFilter {
                    report,
                    partial: Some(partial.clone()),
                    raw: raw.clone(),
                    detail: detail.clone(),
                },
            },
            ErrorKind::JobIncomplete { state, job_id } => {
                AIErrorDetails::JobIncomplete { state: *state, job_id: job_id.clone() }
            }
            ErrorKind::NoRoute { .. } => AIErrorDetails::Provider { report, retry_after_ms: None },
        }
    }
}

/// `ProviderReport`: fields of a failure the provider reported, in a failed response or a mid-stream error event.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ProviderReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

/// `AIErrorDetails` (2.5.1): what went wrong, as plain data. Narrow on [`AIErrorDetails::kind`] to read the
/// fields that kind of failure carries.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum AIErrorDetails {
    RateLimit {
        #[serde(flatten)]
        report: ProviderReport,
        #[serde(rename = "retryAfterMs", skip_serializing_if = "Option::is_none")]
        retry_after_ms: Option<f64>,
    },
    QuotaExceeded {
        #[serde(flatten)]
        report: ProviderReport,
        #[serde(rename = "retryAfterMs", skip_serializing_if = "Option::is_none")]
        retry_after_ms: Option<f64>,
    },
    ContextOverflow {
        #[serde(flatten)]
        report: ProviderReport,
    },
    PayloadTooLarge {
        #[serde(flatten)]
        report: ProviderReport,
    },
    MediaLimit {
        #[serde(flatten)]
        report: ProviderReport,
    },
    InvalidReasoning {
        #[serde(flatten)]
        report: ProviderReport,
    },
    InvalidRequest {
        #[serde(flatten)]
        report: ProviderReport,
        #[serde(skip_serializing_if = "Option::is_none")]
        parameter: Option<String>,
    },
    Auth {
        #[serde(flatten)]
        report: ProviderReport,
    },
    /// Blocked by the provider's content policy; from a plain-text call, a filter stopped the answer partway
    /// and `partial` holds what arrived.
    ContentFilter {
        #[serde(flatten)]
        report: ProviderReport,
        #[serde(skip_serializing_if = "Option::is_none")]
        partial: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        raw: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    /// A plain-text answer hit the output token limit before finishing; `partial` holds what arrived.
    OutputLimit {
        partial: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        raw: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        #[serde(rename = "maxTokens", skip_serializing_if = "Option::is_none")]
        max_tokens: Option<f64>,
    },
    /// The provider failed: a server error, an overload, a stream that ended early or an unrecognized error.
    Provider {
        #[serde(flatten)]
        report: ProviderReport,
        #[serde(rename = "retryAfterMs", skip_serializing_if = "Option::is_none")]
        retry_after_ms: Option<f64>,
    },
    /// The provider answered with output that doesn't decode; sending again won't fix it.
    InvalidOutput {
        #[serde(flatten)]
        report: ProviderReport,
        #[serde(skip_serializing_if = "Option::is_none")]
        route: Option<String>,
    },
    Timeout {
        #[serde(skip_serializing_if = "Option::is_none")]
        scope: Option<TimeoutScope>,
        #[serde(rename = "timeoutMs", skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<f64>,
    },
    Network {
        #[serde(skip_serializing_if = "Option::is_none")]
        code: Option<String>,
    },
    Unsupported {
        operation: String,
    },
    JobIncomplete {
        state: JobIncompleteState,
        #[serde(rename = "jobId")]
        job_id: String,
    },
}

impl AIErrorDetails {
    /// `AIErrorKind`: the `kind` tag of these details.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::RateLimit { .. } => "rate-limit",
            Self::QuotaExceeded { .. } => "quota-exceeded",
            Self::ContextOverflow { .. } => "context-overflow",
            Self::PayloadTooLarge { .. } => "payload-too-large",
            Self::MediaLimit { .. } => "media-limit",
            Self::InvalidReasoning { .. } => "invalid-reasoning",
            Self::InvalidRequest { .. } => "invalid-request",
            Self::Auth { .. } => "auth",
            Self::ContentFilter { .. } => "content-filter",
            Self::OutputLimit { .. } => "output-limit",
            Self::Provider { .. } => "provider",
            Self::InvalidOutput { .. } => "invalid-output",
            Self::Timeout { .. } => "timeout",
            Self::Network { .. } => "network",
            Self::Unsupported { .. } => "unsupported",
            Self::JobIncomplete { .. } => "job-incomplete",
        }
    }
}

/// `ProviderConfigurationError`: thrown while configuring a model, before any request exists.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{message}")]
pub struct ProviderConfigurationError {
    pub provider: String,
    pub message: String,
}

impl ProviderConfigurationError {
    pub fn new(provider: impl Into<String>, message: impl Into<String>) -> Self {
        Self { provider: provider.into(), message: message.into() }
    }
}

// ---------------------------------------------------------------------------------------------
// Classification
// ---------------------------------------------------------------------------------------------

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid regex")
}

static OVERFLOW_PATTERNS: Lazy<Vec<Regex>> = Lazy::new(|| {
    [
        r"(?i)prompt is too long",
        r"(?i)input is too long for (?:the )?(?:requested|selected) model",
        // OpenCode Go
        r"(?i)too large for the model'?s configured input limit",
        // Tencent TokenHub code 400003, which OpenCode Go passes through for Hy models.
        r"(?i)input tokens exceeds? the model'?s? context limit",
        r"(?i)exceeded this model context window limit",
        r"(?i)exceeds the context window",
        r"(?i)exceeds (?:the )?(?:model'?s )?maximum context length(?: of [\d,]+ tokens?|\s*\([\d,]+\))",
        r"(?i)input token count.*exceeds the maximum",
        r"(?i)number of input tokens exceeds maximum length",
        r"(?i)tokens in request more than max tokens allowed",
        r"(?i)maximum prompt length is \d+",
        r"(?i)reduce the length of the messages",
        r"(?i)requested input length \d+ exceeds maximum input length",
        r"(?i)maximum context length is \d+ tokens",
        r"(?i)exceeds (?:the )?maximum allowed input length of [\d,]+ tokens?",
        r"(?i)input(?: \(\d+ tokens\))? is longer than the model'?s context length",
        r"(?i)exceeds the limit of \d+",
        r"(?i)exceeds the available context size",
        r"(?i)greater than the context length",
        r"(?i)`inputs` tokens \+ `max_new_tokens` must be <= \d+",
        r"(?i)context window exceeds limit",
        // LiteLLM's ContextWindowExceededError
        r"(?i)context window exceeded",
        r"(?i)exceeded model token limit",
        r"(?i)context[_ ]length[_ ]exceeded",
        r"(?i)context length is only \d+ tokens",
        r"(?i)input length.*exceeds.*context length",
        // Z.ai code 1261 arrives as `Prompt too long`, `Prompt exceeds max length` or `Prompt 超长`.
        r"(?i)prompt (?:too long|exceeds max length|超长)",
        r"(?i)too large for model with \d+ maximum context length",
        r"(?i)prompt has [\d,]+ tokens?, but the configured context size is [\d,]+ tokens?",
        r"(?i)model_context_window_exceeded",
        r"(?i)range of input length should be",
        r"(?i)too many tokens",
        r"(?i)token limit exceeded",
    ]
    .iter()
    .map(|p| re(p))
    .collect()
});

static PAYLOAD_PATTERNS: Lazy<Vec<Regex>> = Lazy::new(|| {
    [
        r"(?i)request entity too large",
        r"(?i)payload too large",
        r"(?i)request too large",
        r"(?i)\bdecoded body exceeds \d+ bytes\b",
        r"(?i)\brequest bodies must be at most \d+(?:\.\d+)?\s*(?:b|bytes|kb|kib|mb|mib|gb|gib)\b",
        r"(?i)\bmessage size \(\d+ bytes\) exceeds [\d.]+\s*mb limit\b",
        r"(?i)\brequest body(?: is)? too large\b",
        r"(?i)\brequest size exceeds the limit of\b",
        r"(?i)\bexceeds the body size limit\b",
        r"(?i)\brequest exceeds the maximum (?:size|number of bytes)\b",
        // GitHub Copilot answers a body it can't read in time with HTTP 408 user_request_timeout and this hint.
        r"(?i)\buse a smaller request size\b",
    ]
    .iter()
    .map(|p| re(p))
    .collect()
});

const MEDIA_LIMIT_CODES: &[&str] = &["too_many_images", "too_many_videos", "too_many_pdfs", "too_many_audios"];

// Upstream `mediaLimitPatterns` (2.4.6, #68824). The `regex` crate has no look-ahead, so the three guarded
// patterns are matched without their `(?!\s*(?:pages?|tokens?|...))` tails and the guard is checked against
// the text right after the match (after the captured noun for the "number of … exceeds" pattern) instead.
static MEDIA_LIMIT_PLAIN: Lazy<Vec<Regex>> = Lazy::new(|| {
    [
        r"(?i)\btoo much media\b",
        r"(?i)\b(?:image|pdf|video|audio) count exceeds (?:the )?(?:max(?:imum)?|limit)\b",
        r"(?i)\brequest contains \d+ (?:images?|pdfs?|videos?|audios?),?\s*exceeding (?:the )?(?:max(?:imum)?|limit)\b",
        r"(?i)\b(?:images?|pdfs?|videos?|audios?) exceed(?:s|ed)? the api limit\b",
        r"(?i)\ba request may include (?:one|\d+) (?:images?|pdfs?|videos?|audios?)\b",
    ]
    .iter()
    .map(|p| re(p))
    .collect()
});

static MEDIA_LIMIT_GUARDED: Lazy<Vec<Regex>> = Lazy::new(|| {
    [
        r"(?i)\btoo many (?:images?|pdfs?|videos?|audios?|media files?)\b",
        r"(?i)\bexceed(?:s|ed|ing) (?:the )?max(?:imum)? (?:allowed )?(?:number|count) of (?:images?|pdfs?|videos?|audios?)\b",
    ]
    .iter()
    .map(|p| re(p))
    .collect()
});

static MEDIA_LIMIT_AT_MOST: Lazy<Regex> =
    Lazy::new(|| re(r"(?i)\bat most \d+ (?:new )?(?:image|pdf|video|audio)(?:s|\(s\))?\b"));
static MEDIA_LIMIT_NUMBER_OF: Lazy<Regex> = Lazy::new(|| {
    re(r"(?i)\b(?:total )?number of (?:the )?(?:input )?(images?|pdfs?|videos?|audios?)\b.{0,20}\bexceeds?\b.{0,25}\b(?:max(?:imum)?|limit)\b")
});

/// Upstream's `(?!` tails: a media noun followed by a size/page/token word is a single-file or generation
/// limit, not a count limit.
static MEDIA_LIMIT_GUARD_PAGES: Lazy<Regex> = Lazy::new(|| re(r"(?i)^\s*(?:pages?|tokens?|pixels?|px|bytes?)"));
static MEDIA_LIMIT_GUARD_SIZE: Lazy<Regex> =
    Lazy::new(|| re(r"(?i)^\s*(?:pixels?|px|mb|mib|kb|kib|gb|gib|bytes?|pages?|tokens?)"));

static EXCLUSIONS: Lazy<Vec<Regex>> = Lazy::new(|| {
    [
        r"(?i)^(throttling error|service unavailable):",
        r"(?i)rate limit",
        r"(?i)too many requests",
        // Request-body byte caps such as Z.ai's and Console's 64 MiB 413 are payload-too-large, not token overflow.
        r"(?i)\brequest size exceeds the limit of\b",
        r"(?i)\brequest bodies must be at most\b",
        r"(?i)max[_ ]tokens must be less than",
        // Bedrock phrases throttling as "Too many tokens[, per day], please wait..."; it is a 429 to retry.
        r"(?i)too many tokens(?: per day)?, please wait",
    ]
    .iter()
    .map(|p| re(p))
    .collect()
});

static NO_BODY: Lazy<Regex> = Lazy::new(|| re(r"(?i)^4(?:00|13)\s*(status code)?\s*\(no body\)"));

/// JS regex `.` does not match newlines; Rust's default `.` also excludes `\n` only. JS also excludes
/// `\r`, ` `, ` ` — irrelevant for the patterns used here.
pub fn is_context_overflow(message: &str) -> bool {
    !EXCLUSIONS.iter().any(|p| p.is_match(message))
        && (OVERFLOW_PATTERNS.iter().any(|p| p.is_match(message)) || NO_BODY.is_match(message))
}

pub fn is_payload_too_large(message: &str) -> bool {
    PAYLOAD_PATTERNS.iter().any(|p| p.is_match(message))
}

pub fn is_media_limit(message: &str) -> bool {
    if MEDIA_LIMIT_PLAIN.iter().any(|p| p.is_match(message)) {
        return true;
    }
    if MEDIA_LIMIT_GUARDED
        .iter()
        .any(|p| p.find_iter(message).any(|m| !MEDIA_LIMIT_GUARD_PAGES.is_match(&message[m.end()..])))
    {
        return true;
    }
    if MEDIA_LIMIT_AT_MOST
        .find_iter(message)
        .any(|m| !MEDIA_LIMIT_GUARD_SIZE.is_match(&message[m.end()..]))
    {
        return true;
    }
    MEDIA_LIMIT_NUMBER_OF
        .captures_iter(message)
        .any(|c| !MEDIA_LIMIT_GUARD_PAGES.is_match(&message[c.get(1).expect("noun group").end()..]))
}

const QUOTA_CODES: &[&str] = &[
    "insufficient_quota",
    "usage_not_included",
    "billing_error",
    "gousagelimiterror",
    "budgetlimiterror",
    "freeusagelimiterror",
    "creditlimitexceeded",
];
const AUTH_CODES: &[&str] = &["authentication_error", "permission_error", "permission_denied", "api_key_invalid"];
const SERVER_CODES: &[&str] = &[
    "api_error",
    "internal_error",
    "internalserverexception",
    "modelstreamerrorexception",
    "overloaded_error",
    "server_error",
    "server_is_overloaded",
    "slow_down",
    "serviceunavailableexception",
];
const INVALID_REQUEST_CODES: &[&str] =
    &["model_not_found", "invalid_prompt", "invalid_request", "invalid_request_error", "validationexception"];
const CONTENT_POLICY_CODES: &[&str] = &[
    "content_filter",
    "content_moderation",
    "responsibleaipolicyviolation",
    "content_policy_violation",
    "image_content_policy_violation",
    // OpenAI's cybersecurity safeguard, as an HTTP 400 or a mid-stream error frame.
    "cyber_policy",
    "refusal",
    "datainspectionfailed",
    "moderation_blocked",
    // Gemini Decisions rejects blocked input with these `error.code` strings on a 400.
    "safety",
    "prohibited_content",
    "blocklist",
    "image_safety",
    "content_blocked",
    // NewAPI-based proxies report their word filter as HTTP 500 with this `error.code`.
    "sensitive_words_detected",
];

static GATEWAY_CODE_LABEL: Lazy<Regex> = Lazy::new(|| re(r"^[^:\n]+: \[([A-Za-z0-9_.-]+)\]"));
static AUTH_TEXT: Lazy<Regex> = Lazy::new(|| re(r"(?i)incorrect api key provided"));
static RATE_LIMIT_TEXT: Lazy<Regex> =
    Lazy::new(|| re(r"(?i)rate increased too quickly|rate[-_\s]?limit|too[_\s]?many[_\s]?requests"));
// Upstream: `/insufficient[-_\s]?(?:quota|balance)|(?<!token_)quota[-_\s]?exceeded|...|(?<!rate[-_\s]?)limit
// exhausted|.../i`. The `regex` crate has no look-behind, so `quota exceeded` and `limit exhausted` are matched on
// their own and rejected after `token_` (Cerebras's per-minute throttle `token_quota_exceeded` is a rate limit) and
// after `rate` (an exhausted request rate limit stays retryable, #59816).
static QUOTA_TEXT: Lazy<Regex> = Lazy::new(|| {
    re(r"(?i)insufficient[-_\s]?(?:quota|balance)|budget exceeded|usage limit|package has expired|plan does not yet include")
});
static QUOTA_EXCEEDED_TEXT: Lazy<Regex> = Lazy::new(|| re(r"(?i)quota[-_\s]?exceeded"));
static LIMIT_EXHAUSTED_TEXT: Lazy<Regex> = Lazy::new(|| re(r"(?i)limit exhausted"));
static RATE_BEFORE: Lazy<Regex> = Lazy::new(|| re(r"(?i)rate[-_\s]?$"));

fn quota_text(text: &str) -> bool {
    QUOTA_TEXT.is_match(text)
        || QUOTA_EXCEEDED_TEXT.find_iter(text).any(|m| {
            let before = &text.as_bytes()[..m.start()];
            !(before.len() >= 6 && before[before.len() - 6..].eq_ignore_ascii_case(b"token_"))
        })
        || LIMIT_EXHAUSTED_TEXT.find_iter(text).any(|m| !RATE_BEFORE.is_match(&text[..m.start()]))
}
static CONTENT_POLICY_TEXT: Lazy<Regex> = Lazy::new(|| {
    re(r"(?i)violating our usage policy|blocked by content filtering policy|content[-_\s]?policy|rejected (?:as a result of our|by the) safety system|detected potentially unsafe or sensitive content|rejected in accordance with our terms of use")
});
// Anthropic: "messages.1.content.0: Invalid `signature` in `thinking` block".
static THINKING_SIGNATURE_TEXT: Lazy<Regex> = Lazy::new(|| re(r"(?i)invalid \W?signature\W? in \W?thinking\W? block"));
static SERVER_ERROR_TEXT: Lazy<Regex> = Lazy::new(|| {
    re(r"(?i)\b(?:try again|(?:please |you can )?retry (?:the |this |your )?request|try (?:the |this |your )?request again|(?:currently |temporarily )?at capacity|overloaded|temporarily unavailable|service[-_\s]?unavailable|(?:server|internal)[-_\s]?error|server (?:is )?busy|provider returned (?:an )?error|resource[-_\s]?exhausted|upstream (?:connect|connection|request)|request buffer limit while retrying upstream)\b")
});

/// Input to [`classify_provider_failure`] (`ProviderFailure`).
#[derive(Debug, Clone, Default)]
pub struct ProviderFailure {
    pub message: String,
    pub status: Option<u16>,
    pub raw_body: Option<String>,
    pub data: Option<Value>,
    pub http: Option<HttpContext>,
    pub cause: Option<String>,
    pub retry_after_ms: Option<f64>,
    pub rate_limit: Option<HttpRateLimitDetails>,
}

impl ProviderFailure {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), ..Default::default() }
    }
    pub fn status(mut self, status: Option<u16>) -> Self {
        self.status = status;
        self
    }
    pub fn raw_body(mut self, body: impl Into<String>) -> Self {
        self.raw_body = Some(body.into());
        self
    }
}

fn as_obj(v: Option<&Value>) -> Option<&serde_json::Map<String, Value>> {
    v.and_then(|v| v.as_object())
}

fn provider_codes_value(decoded: &Value) -> Vec<String> {
    let Some(obj) = decoded.as_object() else { return vec![] };
    let error = as_obj(obj.get("error"));
    let inner = error.and_then(|e| as_obj(e.get("innererror")));
    let metadata = error.and_then(|e| as_obj(e.get("metadata")));
    let response = as_obj(obj.get("response"));
    let response_error = response.and_then(|r| as_obj(r.get("error")));
    let exception = as_obj(obj.get("exception"));
    let mut out: Vec<String> = obj.get("code").and_then(Value::as_str).map(String::from).into_iter().collect();
    out.extend(aws_error_type(obj.get("__type")));
    out.extend(aws_error_type(obj.get("code")));
    let mut values: Vec<Option<&Value>> = vec![
        obj.get("error_type"),
        error.and_then(|e| e.get("code")),
        error.and_then(|e| e.get("type")),
        error.and_then(|e| e.get("status")),
        error.and_then(|e| e.get("error_type")),
    ];
    if let Some(details) = error.and_then(|e| e.get("details")).and_then(Value::as_array) {
        for detail in details {
            values.push(detail.as_object().and_then(|d| d.get("reason")));
        }
    }
    values.push(inner.and_then(|i| i.get("code")));
    values.push(metadata.and_then(|m| m.get("error_type")));
    values.push(response_error.and_then(|r| r.get("code")));
    values.push(response.and_then(|r| r.get("error_type")));
    values.push(exception.and_then(|e| e.get("type")));
    out.extend(values.into_iter().flatten().filter_map(|v| v.as_str().map(String::from)));
    out
}

/// `awsErrorType`: AWS restJson1 reports the modeled error in `X-Amzn-Errortype`, `__type` or `code`, possibly
/// namespaced (`ns#Name`) or suffixed (`Name:uri`). Keep the shape name only.
fn aws_error_type(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).map(aws_error_type_str)
}

fn aws_error_type_str(value: &str) -> String {
    let head = value.split(':').next().unwrap_or_default();
    match head.find('#') {
        Some(i) => head[i + 1..].to_string(),
        None => head.to_string(),
    }
}

fn provider_codes_str(text: &str) -> Vec<String> {
    match serde_json::from_str::<Value>(text) {
        Ok(v) => provider_codes_value(&v),
        Err(_) => vec![],
    }
}

/// `classifyProviderFailure` (`provider-error.ts`).
pub fn classify_provider_failure(input: ProviderFailure) -> AIError {
    let body = input.raw_body.clone().unwrap_or_default();
    let mut codes: Vec<String> = Vec::new();
    if let Some(data) = &input.data {
        match data {
            Value::String(s) => codes.extend(provider_codes_str(s)),
            other => codes.extend(provider_codes_value(other)),
        }
    }
    codes.extend(provider_codes_str(&body));
    codes.extend(provider_codes_str(&input.message));
    if let Some(cap) = GATEWAY_CODE_LABEL.captures(&input.message) {
        codes.push(cap[1].to_string());
    }
    if let Some(kind) = input.http.as_ref().and_then(|h| h.headers.get("x-amzn-errortype")) {
        codes.push(aws_error_type_str(kind));
    }
    let codes: Vec<String> = codes.into_iter().map(|c| c.to_lowercase()).collect();
    let has = |set: &[&str]| codes.iter().any(|c| set.contains(&c.as_str()));
    let text = [input.message.as_str(), body.as_str()].iter().filter(|s| !s.is_empty()).cloned().collect::<Vec<_>>().join("\n");
    let status = input.status;
    let client_scoped = status.map(|s| (400..500).contains(&s)).unwrap_or(true);

    let make = |kind: ErrorKind| AIError {
        kind,
        message: input.message.clone(),
        body: input.raw_body.clone(),
        http: input.http.clone(),
        cause: input.cause.clone(),
    };

    let throttling = codes.iter().any(|c| c == "throttlingexception");
    let media_status = status.is_none() || matches!(status, Some(400 | 413 | 422));
    if media_status
        && !throttling
        && (codes.iter().any(|c| MEDIA_LIMIT_CODES.contains(&c.as_str())) || is_media_limit(&text))
    {
        return make(ErrorKind::InvalidRequest {
            parameter: None,
            classification: Some(FailureClassification::MediaLimit),
        });
    }
    // Explicit byte-size failures before context-overflow so gateways that wrap a body cap in
    // context_length_exceeded (e.g. Console's 64 MiB 413) or request_too_large (Anthropic's 32 MB 413)
    // trim inline media before falling back to compaction. Bare 413 stays below so Workers AI token
    // 413s still classify as context-overflow.
    if status != Some(429)
        && !throttling
        && (codes.iter().any(|c| c == "request_too_large" || c == "user_request_timeout") || is_payload_too_large(&text))
    {
        return make(ErrorKind::InvalidRequest {
            parameter: None,
            classification: Some(FailureClassification::PayloadTooLarge),
        });
    }
    if client_scoped
        && (codes.iter().any(|c| c == "context_length_exceeded" || c == "model_context_window_exceeded")
            // 429 bodies are throttles even when their wording matches an overflow phrase (Cerebras's
            // "too many tokens processed"); text matching stays on for 4xx and statusless stream errors.
            || (status != Some(429) && !throttling && is_context_overflow(&text)))
    {
        return make(ErrorKind::InvalidRequest {
            parameter: None,
            classification: Some(FailureClassification::ContextOverflow),
        });
    }
    if status == Some(413) {
        return make(ErrorKind::InvalidRequest {
            parameter: None,
            classification: Some(FailureClassification::PayloadTooLarge),
        });
    }
    if client_scoped && status != Some(429) && THINKING_SIGNATURE_TEXT.is_match(&input.message) {
        return make(ErrorKind::InvalidRequest {
            parameter: None,
            classification: Some(FailureClassification::InvalidReasoning),
        });
    }
    if has(CONTENT_POLICY_CODES) || (client_scoped && CONTENT_POLICY_TEXT.is_match(&input.message)) {
        return make(ErrorKind::ContentPolicy);
    }
    if status == Some(402) || has(QUOTA_CODES) || (status == Some(429) && quota_text(&text)) {
        return make(ErrorKind::QuotaExceeded { retry_after_ms: input.retry_after_ms });
    }
    if status == Some(401) || status == Some(403) || has(AUTH_CODES) || (status == Some(400) && AUTH_TEXT.is_match(&text)) {
        return make(ErrorKind::Authentication);
    }
    if status == Some(429)
        || codes.iter().any(|c| c.contains("rate_limit") || c == "too_many_requests" || c == "throttlingexception")
        || RATE_LIMIT_TEXT.is_match(&text)
    {
        return make(ErrorKind::RateLimit { retry_after_ms: input.retry_after_ms, rate_limit: input.rate_limit.clone() });
    }
    let below_400 = status.map(|s| s < 400).unwrap_or(true);
    if status == Some(408)
        || status == Some(409)
        || status.map(|s| s >= 500).unwrap_or(false)
        || (below_400
            && ((!has(INVALID_REQUEST_CODES) && SERVER_ERROR_TEXT.is_match(&text))
                || codes.iter().any(|c| SERVER_CODES.contains(&c.as_str()) || c.contains("exhausted") || c.contains("unavailable"))))
    {
        return make(ErrorKind::ProviderInternal { retry_after_ms: input.retry_after_ms });
    }
    if has(INVALID_REQUEST_CODES) {
        return make(ErrorKind::InvalidRequest { parameter: None, classification: None });
    }
    if status.map(|s| (400..500).contains(&s)).unwrap_or(false) {
        return make(ErrorKind::InvalidRequest { parameter: None, classification: None });
    }
    make(ErrorKind::UnknownProvider)
}

fn non_blank(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).filter(|s| s.chars().any(|c| !c.is_whitespace())).map(String::from)
}

/// `providerErrorMessage(body)`: the human-readable message in common error body layouts.
pub fn provider_error_message(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    let obj = value.as_object()?;
    if let Some(m) = obj.get("error").and_then(|e| e.as_object()).and_then(|e| non_blank(e.get("message"))) {
        return Some(m);
    }
    if let Some(m) = non_blank(obj.get("error")) {
        return Some(m);
    }
    if let Some(m) = non_blank(obj.get("message")) {
        return Some(m);
    }
    if let Some(m) = non_blank(obj.get("Message")) {
        return Some(m);
    }
    if let Some(m) = non_blank(obj.get("detail")) {
        return Some(m);
    }
    if let Some(first) = obj.get("errors").and_then(Value::as_array).and_then(|a| a.first()) {
        if let Some(m) = first.as_object().and_then(|f| non_blank(f.get("message"))) {
            return Some(m);
        }
    }
    None
}

// ---------------------------------------------------------------------------------------------
// HTTP failure helpers (`route/executor.ts`)
// ---------------------------------------------------------------------------------------------

/// A non-negative whole number of milliseconds (`Math.min(MAX_SAFE_INTEGER, Math.max(0, Math.ceil(ms)))`).
fn clamp_retry_after_ms(millis: f64) -> f64 {
    millis.ceil().clamp(0.0, 9_007_199_254_740_991.0)
}

/// Parse `retry-after-ms` / `retry-after` (seconds or HTTP date) from lower-cased headers.
pub fn retry_after_ms(headers: &IndexMap<String, String>) -> Option<f64> {
    if let Some(ms) = headers.get("retry-after-ms").and_then(|v| v.trim().parse::<f64>().ok()) {
        if ms.is_finite() {
            return Some(clamp_retry_after_ms(ms));
        }
    }
    let value = headers.get("retry-after")?;
    if value.is_empty() {
        return None;
    }
    if let Ok(seconds) = value.trim().parse::<f64>() {
        if seconds.is_finite() {
            return Some(clamp_retry_after_ms(seconds * 1000.0));
        }
    }
    if let Ok(date) = chrono::DateTime::parse_from_rfc2822(value.trim()) {
        let diff = date.timestamp_millis() - chrono::Utc::now().timestamp_millis();
        return Some(clamp_retry_after_ms(diff as f64));
    }
    None
}

static OPENAI_LIMIT: Lazy<Regex> = Lazy::new(|| re(r"^x-ratelimit-limit-(.+)$"));
static OPENAI_REMAINING: Lazy<Regex> = Lazy::new(|| re(r"^x-ratelimit-remaining-(.+)$"));
static OPENAI_RESET: Lazy<Regex> = Lazy::new(|| re(r"^x-ratelimit-reset-(.+)$"));
static ANTHROPIC_RL: Lazy<Regex> = Lazy::new(|| re(r"^anthropic-ratelimit-(.+)-(limit|remaining|reset)$"));

pub fn rate_limit_details(headers: &IndexMap<String, String>, retry_after: Option<f64>) -> Option<HttpRateLimitDetails> {
    let mut limit = IndexMap::new();
    let mut remaining = IndexMap::new();
    let mut reset = IndexMap::new();
    for (name, value) in headers {
        if let Some(c) = OPENAI_LIMIT.captures(name) {
            limit.insert(c[1].to_string(), value.clone());
            continue;
        }
        if let Some(c) = OPENAI_REMAINING.captures(name) {
            remaining.insert(c[1].to_string(), value.clone());
            continue;
        }
        if let Some(c) = OPENAI_RESET.captures(name) {
            reset.insert(c[1].to_string(), value.clone());
            continue;
        }
        if let Some(c) = ANTHROPIC_RL.captures(name) {
            let target = match &c[2] {
                "limit" => &mut limit,
                "remaining" => &mut remaining,
                _ => &mut reset,
            };
            target.insert(c[1].to_string(), value.clone());
        }
    }
    if retry_after.is_none() && limit.is_empty() && remaining.is_empty() && reset.is_empty() {
        return None;
    }
    let opt = |m: IndexMap<String, String>| if m.is_empty() { None } else { Some(m) };
    Some(HttpRateLimitDetails { retry_after_ms: retry_after, limit: opt(limit), remaining: opt(remaining), reset: opt(reset) })
}

const MAX_BODY_CHARS: usize = 2000;
static HTML_START: Lazy<Regex> = Lazy::new(|| re(r"(?i)^<(?:!doctype|html)"));

/// `requestTarget(url)`: the origin and path of a request URL, without its query or fragment.
pub fn request_target(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(parsed) if parsed.origin().is_tuple() => format!("{}{}", parsed.origin().ascii_serialization(), parsed.path()),
        _ => url.split(['?', '#']).next().unwrap_or("").to_string(),
    }
}

/// `providerMessage(request, status, body)` for HTTP error responses. An empty body or an HTML
/// error page names the request (`POST https://host/path`) in place of the body.
pub fn http_status_message(method: &str, url: &str, status: u16, body: Option<&str>) -> String {
    let fallback = format!("Provider request failed with HTTP {status}");
    let text = body.map(str::trim).unwrap_or("");
    if let Some(message) = provider_error_message(text) {
        return message;
    }
    if text.is_empty() || HTML_START.is_match(text) {
        return format!("{fallback} ({method} {})", request_target(url));
    }
    let chars: Vec<char> = text.chars().collect();
    // JS `slice` counts UTF-16 units; char count is a close approximation.
    if chars.len() > MAX_BODY_CHARS {
        format!("{fallback}: {}…", chars[..MAX_BODY_CHARS].iter().collect::<String>())
    } else {
        format!("{fallback}: {text}")
    }
}

/// `httpFailure`: classify a failed HTTP response.
pub fn http_failure(
    message: String,
    url: Option<&str>,
    status: Option<u16>,
    headers: &IndexMap<String, String>,
    body: Option<String>,
) -> AIError {
    let headers: IndexMap<String, String> = headers.iter().map(|(k, v)| (k.to_lowercase(), v.clone())).collect();
    let retry_after = retry_after_ms(&headers);
    let rate_limit = rate_limit_details(&headers, retry_after);
    let http = match (status, url) {
        (Some(status), Some(url)) => Some(HttpContext { url: url.to_string(), status, headers: headers.clone() }),
        _ => None,
    };
    classify_provider_failure(ProviderFailure {
        message,
        status,
        raw_body: body,
        data: None,
        http,
        cause: None,
        retry_after_ms: retry_after,
        rate_limit,
    })
}

// Google AI Ultra plan copy (`core/src/plugin/provider/google-ai-plan.ts`, final 2.5.1 state): the plan plugin
// rewrites its 400/402/403/429 answers into Google's wording before they reach the classifier above. The plugin
// itself (OAuth + http hooks) is not ported yet; these pure helpers carry its final-state copy and allowance
// logic so the port lands verbatim, and the sign-in gate is gone with the retired `google_ai_plan` flag
// (`oc_config::flag`, 2.5.1 turns the sign-in on upstream).

/// `plan` / `name` / `label` of the Google AI Ultra plan sign-in.
pub const GOOGLE_AI_ULTRA_PLAN: &str = "Google AI Ultra";
/// `plansURL`: where the plan is sold (2.5.1 replaces the one.google.com link the message used to echo).
pub const GOOGLE_AI_PLANS_URL: &str = "https://ai.dev/ultra";
/// `guideURL`: Google's guide to using the plan in other apps, linked from the allowance message (2.5.1).
pub const GOOGLE_AI_GUIDE_URL: &str = "https://ai.dev/connect";
/// The expired sign-in message (`refresh`): since 2.5.1 it names `/connect`, like the other plan errors.
pub const GOOGLE_AI_SIGN_IN_EXPIRED: &str = "Your Google AI Ultra plan sign-in expired. Run /connect to sign in with Google again.";

/// `burst`: a per-minute limit, worded so a quota classifier keeps it retryable.
pub const GOOGLE_AI_BURST: &str = "Google is limiting requests right now. Retrying shortly.";

/// `unavailable`: a model or feature the plan doesn't include. Retrying never helps.
pub fn google_ai_unavailable() -> String {
    format!("This model or feature isn't available on the {GOOGLE_AI_ULTRA_PLAN} plan. Switch to another Gemini model or use a Gemini API key.")
}

/// One `google.rpc.QuotaFailure` violation (`quotaId` / `quotaValue`, the value already stringified as upstream's
/// `String(quotaValue)` reads it).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GoogleQuotaViolation {
    pub quota_id: Option<String>,
    pub quota_value: Option<String>,
}

static GOOGLE_ALLOWANCE_ID: Lazy<Regex> = Lazy::new(|| re(r"Month|Per30Days|Week|PerDay"));
static GOOGLE_ALLOWANCE_MESSAGE: Lazy<Regex> = Lazy::new(|| re(r"(?i)reached (?:your monthly|today's) .*?(?:allowance|limit)"));
static GOOGLE_SANITIZED_LIMIT: Lazy<Regex> =
    Lazy::new(|| re(r"(?i)rate limit exceeded(?: for model \S+)? \((?:limit: (\d+) )?(?:tokens|requests|usage|allowance) per (?:month|day)\)"));
static GOOGLE_UPGRADE_TIER: Lazy<Regex> = Lazy::new(|| re(r"(?i)please upgrade your tier"));
static GOOGLE_RETRY_IN_MESSAGE: Lazy<Regex> = Lazy::new(|| re(r"(?i)please retry in"));
static GOOGLE_UNSUPPORTED: Lazy<Regex> =
    Lazy::new(|| re(r"(?i)not supported for per-user quota|(?:isn't|aren't) supported for this request"));
static GOOGLE_REGION: Lazy<Regex> = Lazy::new(|| re(r"(?i)location is not supported|not available in your current location"));
static GOOGLE_CONFIG_ERROR: Lazy<Regex> = Lazy::new(|| re(r"(?i)scope|SERVICE_DISABLED|serviceusage|oauth client is not authorized"));

/// `describeLimit`: Google's three 429s — a model or feature the plan doesn't include (zero quota, or an upgrade
/// request with no retry time), the monthly allowance (its message, a non-minute quota, or a reset 5+ minutes
/// away) and a per-minute burst. Google may send a short default Retry-After with the allowance, so only 5+
/// minutes counts as a reset time. The monthly allowance is shared by every model, so its message never suggests
/// switching models or upgrading.
pub fn google_describe_limit(message: &str, violations: &[GoogleQuotaViolation], wait: f64) -> String {
    let allowance_id = |id: &str| GOOGLE_ALLOWANCE_ID.is_match(id);
    let allowance = GOOGLE_ALLOWANCE_MESSAGE.is_match(message);
    let sanitized = GOOGLE_SANITIZED_LIMIT.captures(message);
    let sanitized_limit = sanitized.as_ref().and_then(|captures| captures.get(1)).map(|limit| limit.as_str());
    let violation = violations.iter().find(|item| item.quota_id.as_deref().is_some_and(allowance_id)).or_else(|| violations.first());
    let upgrade_only = GOOGLE_UPGRADE_TIER.is_match(message) && !GOOGLE_RETRY_IN_MESSAGE.is_match(message) && wait <= 0.0;
    if sanitized_limit == Some("0")
        || (!allowance && (violation.and_then(|item| item.quota_value.as_deref()) == Some("0") || upgrade_only))
    {
        return google_ai_unavailable();
    }
    if !allowance && sanitized.is_none() && !violation.and_then(|item| item.quota_id.as_deref()).is_some_and(allowance_id) && wait < 300.0 {
        return GOOGLE_AI_BURST.to_string();
    }
    let reset = if wait >= 300.0 { format!(" It resets in {}.", google_duration(wait)) } else { String::new() };
    format!(
        "You've reached your monthly {GOOGLE_AI_ULTRA_PLAN} allowance in third-party apps.{reset} Switch to a Gemini API key (https://aistudio.google.com/apikey) or wait for it to reset. Learn more: {GOOGLE_AI_GUIDE_URL}"
    )
}

/// `describe` for the non-429 plan errors (400/402/403): the unsupported and region copy, nothing for scope /
/// disabled-API / client configuration problems, and the eligibility copy with the plan link otherwise.
pub fn google_describe(status: u16, message: &str, body: &str) -> Option<String> {
    if status == 400 {
        if GOOGLE_UNSUPPORTED.is_match(message) {
            return Some(google_ai_unavailable());
        }
        return GOOGLE_REGION.is_match(message)
            .then(|| "Gemini API access isn't available in your region. See https://ai.google.dev/gemini-api/docs/available-regions.".to_string());
    }
    // Scope, disabled-API and client errors are configuration problems, not plan eligibility.
    // The reason can sit in error.details, so check the whole body.
    if GOOGLE_CONFIG_ERROR.is_match(body) {
        return None;
    }
    Some(format!(
        "Your Google account doesn't have an eligible {GOOGLE_AI_ULTRA_PLAN} plan. Upgrade to {GOOGLE_AI_ULTRA_PLAN} at {GOOGLE_AI_PLANS_URL} or use a Gemini API key."
    ))
}

/// `retryAfter`: seconds or an HTTP date, relative to `now_ms` (epoch milliseconds).
pub fn google_retry_after(value: &str, now_ms: i64) -> f64 {
    if let Ok(seconds) = value.trim().parse::<f64>() {
        if seconds.is_finite() {
            return seconds;
        }
    }
    chrono::DateTime::parse_from_rfc2822(value.trim()).map_or(0.0, |date| ((date.timestamp_millis() - now_ms) as f64 / 1000.0).max(0.0))
}

static GOOGLE_DURATION_PART_OR_RETRY: Lazy<Regex> =
    Lazy::new(|| re(r"(?i)^((?:\d+(?:\.\d+)?[hms])+)$|retry in ((?:\d+(?:\.\d+)?[hms])+)"));
static GOOGLE_DURATION_PART: Lazy<Regex> = Lazy::new(|| re(r"(?i)(\d+(?:\.\d+)?)([hms])"));

/// `retryIn`: Google can put the reset time in RetryInfo (`"19104s"`) or the message (`"Please retry in 5h18m24s"`).
pub fn google_retry_in(text: &str) -> f64 {
    let trimmed = text.trim();
    let captures = GOOGLE_DURATION_PART_OR_RETRY.captures(trimmed);
    let value = captures.as_ref().and_then(|c| c.get(1).or_else(|| c.get(2))).map(|m| m.as_str());
    let Some(value) = value else { return 0.0 };
    GOOGLE_DURATION_PART
        .captures_iter(value)
        .map(|part| {
            let amount: f64 = part[1].parse().unwrap_or_default();
            amount
                * match part[2].to_ascii_lowercase().as_str() {
                    "h" => 3600.0,
                    "m" => 60.0,
                    _ => 1.0,
                }
        })
        .sum()
}

/// `duration` (`Math.max(1, Math.round(seconds / 60))` minutes, spelled `3d 5h`, `5h 18m` or `15m`).
pub fn google_duration(seconds: f64) -> String {
    let total = (seconds / 60.0).round().max(1.0) as i64;
    if total >= 1440 {
        format!("{}d {}h", total / 1440, (total % 1440) / 60)
    } else if total >= 60 {
        format!("{}h {}m", total / 60, total % 60)
    } else {
        format!("{total}m")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn classify(message: &str, status: Option<u16>, body: Option<&str>) -> AIError {
        classify_provider_failure(ProviderFailure {
            message: message.into(),
            status,
            raw_body: body.map(String::from),
            ..Default::default()
        })
    }

    #[test]
    fn overflow_detection() {
        assert!(is_context_overflow("prompt is too long: 210000 tokens > 200000 maximum"));
        assert!(is_context_overflow("This model's maximum context length is 128000 tokens"));
        assert!(is_context_overflow("400 status code (no body)"));
        assert!(!is_context_overflow("Rate limit: too many tokens"));
        let e = classify("prompt is too long", Some(400), None);
        assert!(e.is_context_overflow());
        let e = classify("x", Some(400), Some(r#"{"error":{"code":"context_length_exceeded","message":"x"}}"#));
        assert!(e.is_context_overflow());
    }

    #[test]
    fn status_classes() {
        assert_eq!(classify("bad key", Some(401), None).tag(), "Authentication");
        assert_eq!(classify("slow down", Some(429), None).tag(), "RateLimit");
        assert_eq!(classify("You exceeded your current quota", Some(429), Some(r#"{"error":{"code":"insufficient_quota"}}"#)).tag(), "QuotaExceeded");
        assert_eq!(classify("boom", Some(500), None).tag(), "ProviderInternal");
        assert_eq!(classify("Overloaded", None, Some(r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#)).tag(), "ProviderInternal");
        assert_eq!(classify("nope", Some(404), None).tag(), "InvalidRequest");
        assert_eq!(classify("weird", None, None).tag(), "UnknownProvider");
        assert_eq!(classify("too big", Some(413), None).classification(), Some(FailureClassification::PayloadTooLarge));
    }

    #[test]
    fn retryable() {
        assert!(classify("x", Some(429), None).is_retryable());
        assert!(!classify("x", Some(401), None).is_retryable());
        assert!(AIError::incomplete_stream("r", "x").is_retryable());
    }

    // provider-error.test.ts (2.5.1, #69285/#69259/#69276): provider kinds split by retryability, timeouts name
    // their scope, and the new reasons report their details.
    #[test]
    fn details_split_provider_kinds_and_name_timeout_scopes() {
        let transport_timeout = |scope: Option<TimeoutScope>| {
            let mut error = AIError::transport(TransportOperation::Read, "x", Some("Timeout"), None);
            if let ErrorKind::Transport { timeout, .. } = &mut error.kind {
                *timeout = scope;
            }
            error
        };
        let cases: Vec<(AIError, AIErrorDetails, bool)> = vec![
            (
                AIError::provider_internal("x"),
                AIErrorDetails::Provider { report: ProviderReport::default(), retry_after_ms: None },
                true,
            ),
            (
                AIError::unknown_provider("x"),
                AIErrorDetails::Provider { report: ProviderReport::default(), retry_after_ms: None },
                true,
            ),
            (
                AIError::incomplete_stream("r", "x"),
                AIErrorDetails::Provider { report: ProviderReport::default(), retry_after_ms: None },
                true,
            ),
            (
                AIError::invalid_output("openai-chat", "x"),
                AIErrorDetails::InvalidOutput {
                    report: ProviderReport::default(),
                    route: Some("openai-chat".into()),
                },
                false,
            ),
            (
                transport_timeout(Some(TimeoutScope::Headers)),
                AIErrorDetails::Timeout { scope: Some(TimeoutScope::Headers), timeout_ms: None },
                true,
            ),
            (
                transport_timeout(Some(TimeoutScope::Chunk)),
                AIErrorDetails::Timeout { scope: Some(TimeoutScope::Chunk), timeout_ms: None },
                true,
            ),
            (
                transport_timeout(Some(TimeoutScope::Total)),
                AIErrorDetails::Timeout { scope: Some(TimeoutScope::Total), timeout_ms: None },
                true,
            ),
            (
                transport_timeout(None),
                AIErrorDetails::Timeout { scope: None, timeout_ms: None },
                true,
            ),
            (
                AIError::new(ErrorKind::Timeout { timeout_ms: Some(1000.0) }, "x"),
                AIErrorDetails::Timeout { scope: Some(TimeoutScope::Poll), timeout_ms: Some(1000.0) },
                false,
            ),
            (
                AIError::answer_cut_off(
                    "The model stopped at its output limit before finishing (maxTokens 3)",
                    CutOffStop::OutputLimit,
                    "Hel",
                    Some("max_tokens".into()),
                    None,
                    Some(3.0),
                ),
                AIErrorDetails::OutputLimit {
                    partial: "Hel".into(),
                    raw: Some("max_tokens".into()),
                    detail: None,
                    max_tokens: Some(3.0),
                },
                false,
            ),
            (
                AIError::answer_cut_off(
                    "A content filter stopped the model before it finished",
                    CutOffStop::ContentFilter,
                    "Hel",
                    Some("content_filter".into()),
                    None,
                    None,
                ),
                AIErrorDetails::ContentFilter {
                    report: ProviderReport::default(),
                    partial: Some("Hel".into()),
                    raw: Some("content_filter".into()),
                    detail: None,
                },
                false,
            ),
            (
                AIError::job_incomplete(JobIncompleteState::Cancelled, "job-1", "generation was cancelled"),
                AIErrorDetails::JobIncomplete { state: JobIncompleteState::Cancelled, job_id: "job-1".into() },
                false,
            ),
        ];
        for (error, expected, retryable) in &cases {
            assert_eq!(&error.details(), expected, "{error:?}");
            assert_eq!(error.is_retryable(), *retryable, "{error:?}");
        }
        // The transport_timeout constructor stamps the scope on the reason itself.
        let error = AIError::transport_timeout(TransportOperation::Read, "x", Some("https://example.test"), TimeoutScope::Chunk);
        assert_eq!(error.details(), AIErrorDetails::Timeout { scope: Some(TimeoutScope::Chunk), timeout_ms: None });
        assert_eq!(AIError::job_incomplete(JobIncompleteState::Running, "j", "x").tag(), "JobIncomplete");
        assert_eq!(
            AIError::answer_cut_off("x", CutOffStop::OutputLimit, "", None, None, None).tag(),
            "AnswerCutOff"
        );
    }

    #[test]
    fn error_messages() {
        assert_eq!(provider_error_message(r#"{"error":{"message":"boom"}}"#).as_deref(), Some("boom"));
        let url = "https://provider.test/v1/chat";
        assert_eq!(
            http_status_message("POST", url, 502, Some("<!DOCTYPE html><html><body>Bad Gateway</body></html>")),
            "Provider request failed with HTTP 502 (POST https://provider.test/v1/chat)"
        );
        assert_eq!(http_status_message("POST", url, 500, Some("plain")), "Provider request failed with HTTP 500: plain");
        // executor.test.ts: an empty body names the method and URL without its query.
        let message = http_status_message("POST", "https://host.test/path?key=secret#fragment", 404, Some(""));
        assert_eq!(message, "Provider request failed with HTTP 404 (POST https://host.test/path)");
        assert!(!message.contains("secret"));
        assert_eq!(
            http_status_message("POST", url, 404, Some(r#"{"code":"not_found"}"#)),
            r#"Provider request failed with HTTP 404: {"code":"not_found"}"#
        );
        assert_eq!(request_target("http://127.0.0.1:8080/v1?x=1"), "http://127.0.0.1:8080/v1");
    }

    #[test]
    fn rate_limit_headers() {
        let mut h = IndexMap::new();
        h.insert("retry-after".to_string(), "2".to_string());
        h.insert("anthropic-ratelimit-requests-remaining".to_string(), "0".to_string());
        let d = rate_limit_details(&h, retry_after_ms(&h)).unwrap();
        assert_eq!(d.retry_after_ms, Some(2000.0));
        assert_eq!(d.remaining.unwrap().get("requests").unwrap(), "0");
    }

    #[test]
    fn overflow_messages_added_in_2_1() {
        for message in [
            "Prompt exceeds max length",
            "The input is too long for the selected model.",
            "This text request is too large for the model's configured input limit.",
            "[400003] Input tokens exceed the model context limit.",
            "The number of input tokens exceeds the model's context limit.",
            "input is too long for requested model",
        ] {
            assert!(is_context_overflow(message), "{message}");
        }
    }

    #[test]
    fn tencent_400003_through_opencode_go_is_context_overflow() {
        let body = r#"{"error":{"type":"server_error","message":"Upstream request failed: [400003] Input tokens exceed the model context limit."}}"#;
        let error = classify("Upstream request failed: [400003] Input tokens exceed the model context limit.", Some(400), Some(body));
        assert!(matches!(error.kind, ErrorKind::InvalidRequest { .. }));
        assert!(error.is_context_overflow());
    }

    #[test]
    fn retry_after_is_a_clamped_whole_number() {
        let mut h = IndexMap::new();
        h.insert("Retry-After".to_string(), "1e20".to_string());
        let e = http_failure("Huge retry-after".into(), Some("https://example.test"), Some(429), &h, None);
        assert!(matches!(e.kind, ErrorKind::RateLimit { retry_after_ms: Some(ms), .. } if ms == 9_007_199_254_740_991.0));
        let mut h = IndexMap::new();
        h.insert("retry-after-ms".to_string(), "1500.2".to_string());
        assert_eq!(retry_after_ms(&h), Some(1501.0));
        h.insert("retry-after-ms".to_string(), "-5".to_string());
        assert_eq!(retry_after_ms(&h), Some(0.0));
    }

    #[test]
    fn quota_exceeded_carries_retry_after() {
        let mut h = IndexMap::new();
        h.insert("retry-after".to_string(), "30".to_string());
        let body = r#"{"error":{"code":"insufficient_quota","message":"quota"}}"#;
        let e = http_failure("quota".into(), Some("https://example.test"), Some(429), &h, Some(body.into()));
        assert!(matches!(e.kind, ErrorKind::QuotaExceeded { retry_after_ms: Some(ms) } if ms == 30_000.0));
        assert_eq!(e.retry_after_ms(), None);
    }

    // provider-google-ai-plan.test.ts (2.5.1 final state): the monthly allowance, its reset spellings, the
    // per-minute burst that stays retryable, and the unsupported/eligibility copy with the plan links.
    #[test]
    fn google_ai_ultra_allowance_copy() {
        let violation = |id: &str, value: &str| GoogleQuotaViolation { quota_id: Some(id.into()), quota_value: Some(value.into()) };

        // The monthly allowance is shared by every model: no retry suggestion, no model switch, no upgrade link.
        let monthly = google_describe_limit(
            "You've reached your monthly Google AI Ultra allowance in third-party apps. Switch to a Gemini API key (https://aistudio.google.com/apikey) or wait for it to reset.",
            &[],
            277_200.0,
        );
        assert_eq!(
            monthly,
            "You've reached your monthly Google AI Ultra allowance in third-party apps. It resets in 3d 5h. Switch to a Gemini API key (https://aistudio.google.com/apikey) or wait for it to reset. Learn more: https://ai.dev/connect"
        );
        // A short default Retry-After isn't a reset time.
        let unknown_reset = google_describe_limit("You've reached your monthly Google AI Ultra allowance in third-party apps.", &[], 30.0);
        assert!(!unknown_reset.contains("It resets in"), "{unknown_reset}");
        assert!(unknown_reset.contains("monthly Google AI Ultra allowance"), "{unknown_reset}");
        // A long Retry-After alone, or a non-minute quota, also means the allowance.
        assert!(google_describe_limit("Resource exhausted.", &[], 3600.0).contains("It resets in 1h 0m."));
        let quota = google_describe_limit(
            "Resource exhausted.",
            &[violation("TokensPer30DaysPerUser", "1000")],
            google_retry_in("19104s"),
        );
        assert!(quota.contains("It resets in 5h 18m."), "{quota}");
        // A sanitized allowance message names a tier upgrade too, but with a retry time in the message.
        let message = "Rate limit exceeded for model gemini-4-hydrogen (tokens per month). Please retry in 5h18m24s or upgrade your tier at https://ai.dev/rate-limit.";
        let sanitized = google_describe_limit(message, &[], google_retry_in(message));
        assert!(sanitized.contains("monthly Google AI Ultra allowance"), "{sanitized}");
        assert!(sanitized.contains("It resets in 5h 18m."), "{sanitized}");
        // A per-minute burst stays the retryable copy.
        assert_eq!(google_describe_limit("Quota exceeded for quota metric", &[], 0.0), GOOGLE_AI_BURST);

        // A model or feature the plan doesn't include: zero quota, a zero sanitized limit, or upgrade-only.
        for copy in [
            google_describe_limit("Resource exhausted.", &[violation("GenerateRequestsPerMinutePerUser", "0")], 0.0),
            google_describe_limit("Rate limit exceeded (limit: 0 tokens per month).", &[], 0.0),
            google_describe_limit("This feature needs more quota. Please upgrade your tier.", &[], 0.0),
        ] {
            assert!(copy.contains("isn't available on the Google AI Ultra plan"), "{copy}");
            assert!(!copy.contains("ai.dev/ultra"), "{copy}");
        }

        // Plan errors link the plan page; scope/service configuration problems say nothing.
        let plan = google_describe(403, "Using your Google AI plan requires an active subscription: https://one.google.com/ai", "").unwrap();
        assert!(plan.contains("Upgrade to Google AI Ultra at https://ai.dev/ultra"), "{plan}");
        assert!(!plan.contains("one.google.com"), "{plan}");
        assert_eq!(google_describe(403, "Request had insufficient authentication scopes.", r#"{"error":{"message":"insufficient OTHER scope"}}"#), None);
        let unavailable = google_ai_unavailable();
        assert_eq!(google_describe(400, "This model is not supported for per-user quota", "").as_deref(), Some(unavailable.as_str()));
        let region = google_describe(400, "User location is not supported for the API use.", "").unwrap();
        assert!(region.contains("available-regions"), "{region}");

        // Retry-After seconds or HTTP date; RetryInfo and message durations.
        assert_eq!(google_retry_after("19104", 0), 19104.0);
        assert_eq!(google_retry_after("Wed, 21 Oct 2015 07:28:00 GMT", 1445412420_000), 60.0);
        assert_eq!(google_retry_after("garbage", 0), 0.0);
        assert_eq!(google_retry_in("Please retry in 5h18m24s"), 19104.0);
        assert_eq!(google_retry_in("nope"), 0.0);
        assert_eq!(google_duration(277_200.0), "3d 5h");
        assert_eq!(google_duration(3600.0), "1h 0m");
        assert_eq!(google_duration(900.0), "15m");
        assert!(GOOGLE_AI_SIGN_IN_EXPIRED.contains("Run /connect to sign in with Google again."));
    }
}
