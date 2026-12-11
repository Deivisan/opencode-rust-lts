//! Shared OIDC identity sign-in (`packages/core/src/identity.ts` `Identity.signIn` +
//! `packages/core/src/identity/oidc.ts`, 2.5.1 M3.2): discovery from the configured issuer, authorization
//! code + PKCE S256 over a loopback listener (or a pasted redirect, the HOST path when the browser is on
//! another machine), and refresh bound to the issuing issuer/client.
//!
//! The method is **listed** on each provider that names the identity (`integration_id` = provider id, so
//! `/connect` offers "Sign in with <name>" there), but its credential persists **once** under
//! `identity:<identity id>` ([`OAuthMethod::credential_integration_id`]), so every consumer shares the
//! one sign-in. There is no `command` identity here (M3 option B: schema-rejected upstream in M3.1) and
//! nothing is spawned.
//!
//! Discovery is the small port of `oc-mcp`'s `discover_metadata` (RFC 8414 / OIDC candidate URLs, in the
//! same order, with the same issuer validation), kept local because `oc-ai` does not depend on `oc-mcp`;
//! the issuer comparison tolerates trailing slashes, exactly like [`owns`].

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Map, Value};
use tokio_util::sync::CancellationToken;

use super::{Received, await_deferred, bind};
use crate::credentials::callback::{Handler, Once, Request, Response};
use crate::credentials::form::FormAnswer;
use crate::credentials::http::{FlowContext, transport};
use crate::credentials::integration::{AuthorizeResult, FlowError, FlowResult, OAuthMethod, OAuthMethodInfo, SubmitFn};
use crate::credentials::page::{self, CallbackPageOptions};
use crate::credentials::pkce;
use crate::credentials::redirect::{self, Params};
use crate::credentials::{CredentialValue, EnvSource, Metadata, OAuthValue, now_ms};

pub const METHOD_ID: &str = "oidc";
/// Scope requested when the identity configures none (`DEFAULT_SCOPE` upstream).
pub const DEFAULT_SCOPE: &str = "openid";
const UNKNOWN_LIFETIME_MS: u64 = 60 * 60 * 1000;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// OAuth errors after which only a new sign-in helps (`rejections` upstream).
const REFRESH_REJECTIONS: [&str; 3] = ["invalid_grant", "invalid_client", "unauthorized_client"];

/// The integration holding an identity's credentials (`identity.ts` `integrationID`): a namespace of its
/// own, so an identity named like a provider (`openai`) never reads or replaces that provider's
/// credentials.
pub fn storage_integration_id(identity_id: &str) -> String {
    format!("identity:{identity_id}")
}

/// An `oidc` identity definition as the flow needs it. This mirrors `oc_config::schema::IdentityOidc`
/// field for field; `oc-ai` does not depend on `oc-config`, so `oc-core` (which does) converts at
/// registration time.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct IdentityOidcConfig {
    /// Display name shown in /connect ("Sign in with <name>") and as `experimental.identity`.
    pub name: String,
    /// OpenID Connect issuer URL; endpoints are discovered from it.
    pub issuer: String,
    /// Client ID registered with the identity provider.
    pub client_id: String,
    /// Client secret, for identity providers that require one. A public client with PKCE is preferred.
    pub client_secret: Option<String>,
    /// Scope to request; defaults to "openid". Sent on refresh too (Entra ID refuses a scopeless refresh).
    pub scope: Option<String>,
    /// Which token to send: `"access"` (the default) or `"id"` (`Config.Identity.Token`). Only affects the
    /// persisted expiry here (the earlier of access/ID token); token selection is M3.3.
    pub token: Option<String>,
    /// Port for the sign-in callback on 127.0.0.1, for providers that register a fixed redirect.
    pub callback_port: Option<u16>,
    /// Redirect URI registered with the identity provider (strictly validated loopback `http://`).
    /// Defaults to `http://127.0.0.1:<port>/callback`.
    pub redirect_uri: Option<String>,
}

impl IdentityOidcConfig {
    fn scope(&self) -> &str {
        self.scope.as_deref().filter(|s| !s.is_empty()).unwrap_or(DEFAULT_SCOPE)
    }

    fn wants_id_token(&self) -> bool {
        self.token.as_deref() == Some("id")
    }
}

/// Claims decoded from an ID token **without verifying its signature** — display (`label`) and expiry
/// scheduling only, never an authorization decision (upstream `claims`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct IdTokenClaims {
    pub email: Option<String>,
    pub preferred_username: Option<String>,
    pub name: Option<String>,
    /// `exp` in epoch seconds.
    pub exp: Option<f64>,
}

/// Unverified ID-token claims (`exp`/`email`/`preferred_username`/`name` when they are strings/number).
pub fn id_token_claims(jwt: &str) -> Option<IdTokenClaims> {
    let claims = pkce::jwt_claims(jwt)?;
    let string = |key: &str| claims.get(key).and_then(Value::as_str).map(str::to_string);
    Some(IdTokenClaims {
        email: string("email"),
        preferred_username: string("preferred_username"),
        name: string("name"),
        exp: claims.get("exp").and_then(Value::as_f64),
    })
}

/// The `exp` claim of a JWT in epoch ms, unverified (`Identity.expiry` upstream).
pub fn jwt_expiry_ms(jwt: &str) -> Option<u64> {
    let exp = id_token_claims(jwt)?.exp?;
    (exp > 0.0).then(|| (exp * 1000.0) as u64)
}

/// Issuer for comparison: trailing slashes stripped (`replace(/\/+$/, "")` upstream).
pub fn normalize_issuer(issuer: &str) -> &str {
    issuer.trim_end_matches('/')
}

/// Whether a credential is a sign-in for this identity: made by this method (`oidc`) for the same issuer
/// (normalized) and the same client (upstream `Identity.owns`). A credential left by another definition
/// of the same identity id is never sent, and its refresh token is never used.
pub fn owns(config: &IdentityOidcConfig, value: &OAuthValue) -> bool {
    value.method_id == METHOD_ID
        && value.meta_str("issuer").is_some_and(|issuer| normalize_issuer(issuer) == normalize_issuer(&config.issuer))
        && value.meta_str("client_id") == Some(config.client_id.as_str())
}

/// Whether the credential was invalidated by a refused refresh (`metadata.rejected`).
pub fn is_rejected(value: &OAuthValue) -> bool {
    value.metadata.as_ref().and_then(|m| m.get("rejected")) == Some(&Value::Bool(true))
}

/// The credential a refused refresh leaves: still the selected one (so no other account takes over), but
/// unusable — access/refresh cleared, `expires` 0 (so it is never refreshed again), `rejected` set.
pub fn invalidated(value: OAuthValue) -> OAuthValue {
    let mut metadata = value.metadata.clone().unwrap_or_default();
    metadata.insert("rejected".into(), json!(true));
    OAuthValue { access: String::new(), refresh: String::new(), expires: 0, metadata: Some(metadata), ..value }
}

/// The shared OIDC sign-in method for one provider that names an identity.
pub struct IdentityOidcFlow {
    pub ctx: FlowContext,
    pub env: EnvSource,
    pub config: IdentityOidcConfig,
    pub identity_id: String,
    pub provider_id: String,
    /// Display name of the sign-in (`config.name` at construction).
    pub name: String,
}

impl IdentityOidcFlow {
    pub fn new(
        ctx: FlowContext,
        env: EnvSource,
        config: IdentityOidcConfig,
        identity_id: impl Into<String>,
        provider_id: impl Into<String>,
    ) -> Self {
        let name = config.name.clone();
        Self { ctx, env, config, identity_id: identity_id.into(), provider_id: provider_id.into(), name }
    }

    fn page_options(&self) -> CallbackPageOptions<'_> {
        CallbackPageOptions::provider(&self.name)
    }
}

// ---------------------------------------------------------------------------------------------
// Discovery (minimal port of `oc-mcp::oauth::discovery::discover_metadata`)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
struct DiscoveryMetadata {
    #[allow(dead_code)] // kept for the issuer-mismatch diagnostic; endpoints are what callers use
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    token_endpoint_auth_methods_supported: Option<Vec<String>>,
}

/// `buildDiscoveryUrls`: RFC 8414 first, then OIDC (both orderings for tenant paths).
fn build_discovery_urls(issuer: &str) -> FlowResult<Vec<(String, &'static str)>> {
    let parsed = url::Url::parse(issuer).map_err(|_| FlowError::new(format!("Invalid URL: {issuer}")))?;
    let origin = parsed.origin().ascii_serialization();
    let join = |path: &str| format!("{origin}{path}");
    if parsed.path() == "/" {
        return Ok(vec![
            (join("/.well-known/oauth-authorization-server"), "oauth"),
            (join("/.well-known/openid-configuration"), "oidc"),
        ]);
    }
    let path = parsed.path().trim_end_matches('/');
    Ok(vec![
        (join(&format!("/.well-known/oauth-authorization-server{path}")), "oauth"),
        (join(&format!("/.well-known/openid-configuration{path}")), "oidc"),
        (join(&format!("{path}/.well-known/openid-configuration")), "oidc"),
    ])
}

fn valid_url(value: &str) -> bool {
    match url::Url::parse(value) {
        Ok(url) => !matches!(url.scheme(), "javascript" | "data" | "vbscript"),
        Err(_) => false,
    }
}

fn string_array(object: &Map<String, Value>, key: &str) -> bool {
    object.get(key).is_some_and(|v| v.as_array().is_some_and(|a| a.iter().all(Value::is_string)))
}

/// `parse_oauth` / `parse_oidc` (`oc-mcp` discovery): the required fields per candidate kind.
fn parse_metadata(body: Value, kind: &str) -> Option<DiscoveryMetadata> {
    let object = body.as_object()?;
    let string = |key: &str| object.get(key).and_then(Value::as_str).map(str::to_string);
    let issuer = string("issuer")?;
    let authorization_endpoint = string("authorization_endpoint").filter(|v| valid_url(v))?;
    let token_endpoint = string("token_endpoint").filter(|v| valid_url(v))?;
    if !string_array(object, "response_types_supported") {
        return None;
    }
    if kind == "oidc" {
        string("jwks_uri").filter(|v| valid_url(v))?;
        if !string_array(object, "subject_types_supported") || !string_array(object, "id_token_signing_alg_values_supported") {
            return None;
        }
    }
    let token_endpoint_auth_methods_supported = object.get("token_endpoint_auth_methods_supported").and_then(Value::as_array).map(
        |a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect(),
    );
    Some(DiscoveryMetadata { issuer, authorization_endpoint, token_endpoint, token_endpoint_auth_methods_supported })
}

/// Discovery from the configured issuer; no metadata anywhere names the identity in the error
/// (upstream `discover`). The issuer echoed in the first usable document must match the configured one
/// (trailing slashes forgiven, like `oc-mcp`'s `discover_metadata` retry and [`owns`]).
async fn discover(ctx: &FlowContext, config: &IdentityOidcConfig) -> FlowResult<DiscoveryMetadata> {
    for (url, kind) in build_discovery_urls(&config.issuer)? {
        let exchange = ctx.http.get(&url).header("Accept", "application/json").header("User-Agent", &ctx.user_agent).send();
        let response = match tokio::time::timeout(REQUEST_TIMEOUT, exchange).await {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => return Err(transport(error)),
            Err(_) => return Err(FlowError::new("TimeoutError")),
        };
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            if (400..500).contains(&status) || status == 502 {
                continue;
            }
            return Err(FlowError::new(format!(
                "HTTP {status} trying to load {} metadata from {url}",
                if kind == "oauth" { "OAuth" } else { "OpenID provider" }
            )));
        }
        let body = response.json::<Value>().await.map_err(transport)?;
        let metadata = parse_metadata(body, kind)
            .ok_or_else(|| FlowError::new(format!("Invalid {} metadata from {url}", if kind == "oauth" { "OAuth" } else { "OpenID provider" })))?;
        if normalize_issuer(&metadata.issuer) != normalize_issuer(&config.issuer) {
            return Err(FlowError::new(format!(
                "Issuer mismatch in authorization server metadata (RFC 8414 §3.3): expected {}, received {}",
                serde_json::to_string(&config.issuer).unwrap_or_default(),
                serde_json::to_string(&metadata.issuer).unwrap_or_default()
            )));
        }
        return Ok(metadata);
    }
    Err(FlowError::new(format!("No OpenID configuration found for {} at {}", config.name, config.issuer)))
}

// ---------------------------------------------------------------------------------------------
// Token endpoint
// ---------------------------------------------------------------------------------------------

/// `select_auth_method` without a registered client method (the MCP SDK logic `oidc.ts` inherits
/// through `exchangeAuthorization`/`refreshAuthorization`): `client_secret_basic` when the metadata
/// supports it (or lists nothing), else `client_secret_post`, else `none`. A public client (no
/// secret) is `none` + PKCE.
fn select_auth_method(has_secret: bool, supported: &[String]) -> &'static str {
    if supported.is_empty() {
        return if has_secret { "client_secret_basic" } else { "none" };
    }
    if has_secret && supported.iter().any(|s| s == "client_secret_basic") {
        return "client_secret_basic";
    }
    if has_secret && supported.iter().any(|s| s == "client_secret_post") {
        return "client_secret_post";
    }
    if supported.iter().any(|s| s == "none") {
        return "none";
    }
    if has_secret { "client_secret_post" } else { "none" }
}

/// Token response fields the flow keeps (`OAuthTokens` upstream).
#[derive(Debug, Clone, PartialEq)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: Option<f64>,
    id_token: Option<String>,
    scope: Option<String>,
}

enum TokenError {
    /// The provider refused (`invalid_grant`/`invalid_client`/`unauthorized_client`): on refresh this
    /// invalidates the credential in place.
    Rejected,
    Failed(String),
}

/// The token request (`executeTokenRequest`): form POST to the discovered endpoint, client auth per
/// [`select_auth_method`]. Error bodies are reduced to their `error`/`error_description`; bodies and
/// tokens never reach logs or error messages beyond the provider's own description.
async fn token_request(
    ctx: &FlowContext,
    config: &IdentityOidcConfig,
    metadata: &DiscoveryMetadata,
    pairs: &[(&str, &str)],
) -> Result<TokenResponse, TokenError> {
    let secret = config.client_secret.as_deref().filter(|s| !s.is_empty());
    let supported = metadata.token_endpoint_auth_methods_supported.clone().unwrap_or_default();
    let method = select_auth_method(secret.is_some(), &supported);
    let mut params: Vec<(&str, &str)> = pairs.to_vec();
    let mut authorization: Option<String> = None;
    match method {
        "client_secret_basic" => {
            // `select_auth_method` only picks basic with a secret present.
            let secret = secret.unwrap_or_default();
            authorization = Some(format!(
                "Basic {}",
                base64::Engine::encode(&base64::engine::general_purpose::STANDARD, format!("{}:{secret}", config.client_id))
            ));
        }
        "client_secret_post" => {
            params.push(("client_id", config.client_id.as_str()));
            if let Some(secret) = secret {
                params.push(("client_secret", secret));
            }
        }
        _ => params.push(("client_id", config.client_id.as_str())),
    }
    let user_agent = ctx.user_agent.clone();
    let url = metadata.token_endpoint.clone();
    let exchange = async {
        let mut request = ctx
            .http
            .post(&url)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .header("Accept", "application/json")
            .header("User-Agent", &user_agent)
            .body(pkce::form_encode(&params));
        if let Some(authorization) = &authorization {
            request = request.header("Authorization", authorization);
        }
        let response = request.send().await.map_err(|e| TokenError::Failed(transport(e).message))?;
        let status = response.status().as_u16();
        let text = response.text().await.map_err(|e| TokenError::Failed(transport(e).message))?;
        Ok::<(u16, String), TokenError>((status, text))
    };
    let (status, text) = tokio::time::timeout(REQUEST_TIMEOUT, exchange)
        .await
        .map_err(|_| TokenError::Failed("TimeoutError".into()))??;
    let parsed: Option<Value> = serde_json::from_str(&text).ok();
    if !(200..300).contains(&status) {
        let field = |key: &str| {
            parsed.as_ref().and_then(|v| v.get(key)).and_then(Value::as_str).filter(|v| !v.is_empty()).map(str::to_string)
        };
        let error = field("error");
        let detail = field("error_description").or_else(|| error.clone()).unwrap_or_else(|| format!("HTTP {status}"));
        return Err(if error.as_deref().is_some_and(|e| REFRESH_REJECTIONS.contains(&e)) {
            TokenError::Rejected
        } else {
            TokenError::Failed(detail)
        });
    }
    let invalid = || TokenError::Failed("Invalid token response".into());
    let body = parsed.as_ref().ok_or_else(invalid)?;
    let string = |key: &str| body.get(key).and_then(Value::as_str).filter(|v| !v.is_empty()).map(str::to_string);
    let expires_in = match body.get("expires_in") {
        None => None,
        Some(v) => Some(v.as_f64().ok_or_else(invalid)?),
    };
    Ok(TokenResponse {
        access_token: string("access_token").ok_or_else(invalid)?,
        refresh_token: string("refresh_token"),
        expires_in,
        id_token: string("id_token"),
        scope: string("scope"),
    })
}

/// `toCredential` (oidc.ts): expiry from `expires_in`, else the access JWT's own `exp`, else one hour
/// for an opaque token with a refresh token, else 0 (sent until the gateway refuses it). With
/// `token: "id"` the persisted expiry is the earlier of access and ID token. A refresh that omits the
/// ID token keeps the previous one only while it is still valid.
fn to_credential(config: &IdentityOidcConfig, tokens: TokenResponse, previous: Option<&OAuthValue>) -> OAuthValue {
    let now = now_ms();
    let previous_id = previous.and_then(|p| p.meta_str("idToken").or_else(|| p.meta_str("id_token")));
    let reusable = previous_id.filter(|id| jwt_expiry_ms(id).is_some_and(|exp| exp > now));
    let id_token = tokens.id_token.clone().or_else(|| reusable.map(str::to_string));
    let refresh = tokens
        .refresh_token
        .clone()
        .or_else(|| previous.map(|p| p.refresh.clone()).filter(|r| !r.is_empty()))
        .unwrap_or_default();
    let access = match tokens.expires_in {
        Some(seconds) if seconds > 0.0 => now + (seconds * 1000.0) as u64,
        _ => jwt_expiry_ms(&tokens.access_token).unwrap_or(if refresh.is_empty() { 0 } else { now + UNKNOWN_LIFETIME_MS }),
    };
    let id = if config.wants_id_token() {
        id_token.as_deref().and_then(jwt_expiry_ms).unwrap_or(0)
    } else {
        0
    };
    let expires = match (access, id) {
        (0, 0) => 0,
        (access, 0) => access,
        (0, id) => id,
        (access, id) => access.min(id),
    };
    let mut metadata = Metadata::new();
    metadata.insert("issuer".into(), json!(config.issuer));
    metadata.insert("client_id".into(), json!(config.client_id));
    if let Some(scope) = &tokens.scope {
        metadata.insert("scope".into(), json!(scope));
    }
    if let Some(id_token) = &id_token {
        // Upstream stores the ID token as `idToken`; `id_token` is kept as its alias.
        metadata.insert("idToken".into(), json!(id_token));
        metadata.insert("id_token".into(), json!(id_token));
    }
    OAuthValue { method_id: METHOD_ID.into(), access: tokens.access_token, refresh, expires, metadata: Some(metadata) }
}

/// What a loopback/pasted redirect carries into the exchange.
struct ReceivedCode {
    code: String,
    iss: Option<String>,
}

#[async_trait]
impl OAuthMethod for IdentityOidcFlow {
    fn integration_id(&self) -> String {
        self.provider_id.clone()
    }

    fn credential_integration_id(&self) -> String {
        storage_integration_id(&self.identity_id)
    }

    fn shared_identity_name(&self) -> Option<String> {
        Some(self.name.clone())
    }

    fn info(&self) -> OAuthMethodInfo {
        OAuthMethodInfo::new(METHOD_ID, format!("Sign in with {}", self.name))
    }

    async fn authorize(&self, _answer: FormAnswer, scope: CancellationToken) -> FlowResult<AuthorizeResult> {
        let metadata = discover(&self.ctx, &self.config).await?;
        // `loopbackRedirect`: a custom redirect URI must be a loopback http:// URL with an explicit
        // port, coherent with callback_port. Anything else never reaches a listener.
        let custom = match self.config.redirect_uri.as_deref() {
            Some(uri) => {
                let invalid = |reason: &str| FlowError::new(format!("Invalid redirect_uri for {}: {uri} {reason}", self.name));
                let parsed = url::Url::parse(uri).map_err(|_| invalid("isn't an http:// URL"))?;
                if parsed.scheme() != "http" {
                    return Err(invalid("isn't an http:// URL"));
                }
                if !matches!(parsed.host_str(), Some("127.0.0.1" | "localhost")) {
                    return Err(invalid("isn't on 127.0.0.1 or localhost"));
                }
                let Some(port) = parsed.port() else {
                    return Err(invalid("names no port"));
                };
                if let Some(callback_port) = self.config.callback_port
                    && callback_port != port
                {
                    return Err(invalid(&format!("doesn't use callback_port {callback_port}")));
                }
                Some(parsed)
            }
            None => None,
        };
        let path = custom.as_ref().map(|url| url.path().to_string()).unwrap_or_else(|| "/callback".into());
        let path = if path.is_empty() { "/".to_string() } else { path };
        let state = pkce::random_state();
        let pkce_pair = pkce::base64_pkce(32);
        let (once, rx) = Once::<FlowResult<Received<ReceivedCode>>>::new();
        let submit: SubmitFn = redirect::submit(state.clone(), once.clone(), |code, params| {
            Received::pasted(ReceivedCode { code, iss: params.param("iss") })
        });
        let expected = state.clone();
        let provider = self.name.clone();
        let handler_path = path.clone();
        let handler: Handler = Arc::new(move |request: Request| {
            let once = once.clone();
            let state = expected.clone();
            let path = handler_path.clone();
            let provider = provider.clone();
            Box::pin(async move {
                let options = CallbackPageOptions::provider(&provider);
                if request.method != "GET" || request.path != path {
                    return Some(Response::new(404, ""));
                }
                // Browsers can reach the callback without OAuth parameters (prefetches, reloads);
                // keep waiting for the redirect.
                if request.param("state").is_none() && request.param("code").is_none() && request.param("error").is_none() {
                    return Some(Response::html(400, page::error("Missing authorization code", &options)));
                }
                if request.param("state").as_deref() != Some(state.as_str()) {
                    return Some(Response::html(400, page::error("This link belongs to a different sign-in", &options)));
                }
                if let Some(error) = request.param("error_description").or_else(|| request.param("error")) {
                    let declined = super::declined(&request, &state);
                    once.complete(Err(FlowError::new(error.clone())));
                    return Some(Response::html(400, super::refused_page(declined, &error, &options)));
                }
                let Some(code) = request.param("code").filter(|code| !code.is_empty()) else {
                    once.complete(Err(FlowError::new("Missing authorization code")));
                    return Some(Response::html(400, page::error("Missing authorization code", &options)));
                };
                let (responder, response) = tokio::sync::oneshot::channel();
                let received = ReceivedCode { code, iss: request.param("iss") };
                if !once.complete(Ok(Received { value: received, responder: Some(responder) })) {
                    return Some(Response::new(409, "OAuth callback already received"));
                }
                response.await.ok()
            })
        });
        let bind_host = custom.as_ref().and_then(|url| url.host_str()).unwrap_or("127.0.0.1");
        let bind_port = self.config.callback_port.or_else(|| custom.as_ref().and_then(|url| url.port())).unwrap_or(0);
        let bound = bind(
            bind_host,
            bind_port,
            Some(format!("Port {bind_port} for the {} sign-in callback is in use", self.name)),
        )
        .await?;
        let port = bound.port;
        bound.serve(handler, scope);
        if let Some(custom) = &custom
            && custom.port() != Some(port)
        {
            return Err(FlowError::new(format!(
                "The {} sign-in callback listens on {port}, not {}",
                self.name,
                custom.port().unwrap_or_default()
            )));
        }
        let redirect_uri = self.config.redirect_uri.clone().unwrap_or_else(|| format!("http://127.0.0.1:{port}{path}"));
        let separator = if metadata.authorization_endpoint.contains('?') { '&' } else { '?' };
        let mut url = format!(
            "{}{separator}{}",
            metadata.authorization_endpoint,
            pkce::form_encode(&[
                ("response_type", "code"),
                ("client_id", self.config.client_id.as_str()),
                ("redirect_uri", redirect_uri.as_str()),
                ("scope", self.config.scope()),
                ("state", state.as_str()),
                ("code_challenge", pkce_pair.challenge.as_str()),
                ("code_challenge_method", "S256"),
            ])
        );
        // Google issues a refresh token only when asked with its own access_type, not offline_access.
        if let Ok(parsed) = url::Url::parse(&url)
            && parsed.host_str() == Some("accounts.google.com")
            && !parsed.query().is_some_and(|q| q.split('&').any(|pair| pair.starts_with("access_type=")))
        {
            url.push_str("&access_type=offline");
        }
        let ctx = self.ctx.clone();
        let config = self.config.clone();
        let verifier = pkce_pair.verifier.clone();
        let callback = async move {
            let Received { value: received, responder } = await_deferred(rx).await?;
            let result = async {
                if let Some(iss) = &received.iss
                    && normalize_issuer(iss) != normalize_issuer(&config.issuer)
                {
                    return Err(FlowError::new(format!("The sign-in response came from a different issuer ({iss})")));
                }
                let tokens = token_request(
                    &ctx,
                    &config,
                    &metadata,
                    &[
                        ("grant_type", "authorization_code"),
                        ("code", received.code.as_str()),
                        ("redirect_uri", redirect_uri.as_str()),
                        ("code_verifier", verifier.as_str()),
                    ],
                )
                .await
                .map_err(|error| match error {
                    TokenError::Rejected => FlowError::new("The identity provider refused the sign-in"),
                    TokenError::Failed(message) => FlowError::new(message),
                })?;
                Ok(to_credential(&config, tokens, None))
            }
            .await;
            let options = CallbackPageOptions::provider(&config.name);
            let page = match &result {
                Ok(_) => Response::html(200, page::success(&options)),
                Err(error) => Response::html(400, page::error(&error.message, &options)),
            };
            Received::<()>::respond(responder, page);
            result
        };
        Ok(AuthorizeResult::auto(
            url,
            format!("Sign in to {} in your browser. This window will close automatically.", self.name),
            callback,
        )
        .with_submit(submit))
    }

    fn can_refresh(&self) -> bool {
        true
    }

    /// Renews with the config's scope (some providers refuse a scopeless refresh). The credential is
    /// re-checked against this issuer/client before anything is sent — a refresh token only ever goes
    /// to the endpoint of the identity that issued it. A refusal (`invalid_grant`/`invalid_client`/
    /// `unauthorized_client`, or no refresh token at all) returns the credential invalidated in place
    /// instead of failing, so the stored sign-in stops being usable without being replaced by another
    /// account; any other error is transient and propagates.
    async fn refresh(&self, value: OAuthValue) -> FlowResult<OAuthValue> {
        if !owns(&self.config, &value) {
            return Err(FlowError::new(format!("The credential wasn't issued by {} for this client", self.config.issuer)));
        }
        if is_rejected(&value) || value.refresh.is_empty() {
            return Ok(invalidated(value));
        }
        let metadata = discover(&self.ctx, &self.config).await?;
        let scope = self.config.scope().to_string();
        let result = token_request(
            &self.ctx,
            &self.config,
            &metadata,
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", value.refresh.as_str()),
                ("scope", scope.as_str()),
            ],
        )
        .await;
        match result {
            Ok(tokens) => Ok(to_credential(&self.config, tokens, Some(&value))),
            Err(TokenError::Rejected) => Ok(invalidated(value)),
            Err(TokenError::Failed(message)) => Err(FlowError::new(message)),
        }
    }

    /// `email · <name>` (else `preferred_username`, else `name` claim), from the unverified ID token;
    /// the identity name alone when there is no usable claim.
    fn label(&self, value: &OAuthValue) -> Option<String> {
        let id_token = value.meta_str("idToken").or_else(|| value.meta_str("id_token"));
        let who = id_token.and_then(id_token_claims).and_then(|claims| claims.email.or(claims.preferred_username).or(claims.name));
        Some(match who {
            Some(who) => format!("{who} · {}", self.name),
            None => self.name.clone(),
        })
    }

    /// The saved sign-in under a different issuer/client (a redefined identity) or a refused one needs
    /// a new sign-in; anything else is usable.
    fn shared_connection_status(&self, value: &CredentialValue) -> Option<crate::credentials::integration::ConnectionStatus> {
        let oauth = value.as_oauth()?;
        if !owns(&self.config, &oauth) {
            return Some(crate::credentials::integration::ConnectionStatus::needs_auth(
                "The saved sign-in is for a different identity provider",
                None,
            ));
        }
        if is_rejected(&oauth) {
            return Some(crate::credentials::integration::ConnectionStatus::needs_auth(
                format!("Sign in to {} in /connect", self.name),
                None,
            ));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> IdentityOidcConfig {
        IdentityOidcConfig {
            name: "Acme SSO".into(),
            issuer: "https://acme.okta.com/".into(),
            client_id: "client-1".into(),
            client_secret: None,
            scope: None,
            token: None,
            callback_port: None,
            redirect_uri: None,
        }
    }

    fn credential(issuer: &str, client_id: &str) -> OAuthValue {
        let mut metadata = Metadata::new();
        metadata.insert("issuer".into(), json!(issuer));
        metadata.insert("client_id".into(), json!(client_id));
        OAuthValue { method_id: METHOD_ID.into(), refresh: "r".into(), access: "a".into(), expires: 1, metadata: Some(metadata) }
    }

    #[test]
    fn owns_binds_issuer_and_client() {
        let config = config();
        // Trailing slashes do not matter on the issuer.
        assert!(owns(&config, &credential("https://acme.okta.com", "client-1")));
        assert!(owns(&config, &credential("https://acme.okta.com///", "client-1")));
        // Another issuer or client under the same identity id is never owned.
        assert!(!owns(&config, &credential("https://other.example.com", "client-1")));
        assert!(!owns(&config, &credential("https://acme.okta.com/", "client-2")));
        assert!(!owns(&config, &credential("", "client-1")));
        let mut wrong_method = credential("https://acme.okta.com/", "client-1");
        wrong_method.method_id = "browser".into();
        assert!(!owns(&config, &wrong_method));
        let bare = OAuthValue { metadata: None, ..credential("https://acme.okta.com/", "client-1") };
        assert!(!owns(&config, &bare));
    }

    #[test]
    fn invalidated_clears_tokens_and_marks_rejected() {
        let value = invalidated(credential("https://acme.okta.com/", "client-1"));
        assert_eq!(value.access, "");
        assert_eq!(value.refresh, "");
        assert_eq!(value.expires, 0);
        assert!(is_rejected(&value));
        assert_eq!(value.meta_str("issuer"), Some("https://acme.okta.com/"));
    }

    #[test]
    fn label_comes_from_unverified_id_token_claims() {
        let flow = IdentityOidcFlow::new(
            FlowContext::new("opencode/test"),
            Arc::new(|_| None),
            config(),
            "acme",
            "acme-ai",
        );
        let with_claims = |claims: Value| {
            let mut value = credential("https://acme.okta.com/", "client-1");
            let jwt = format!("eyJhbGciOiJub25lIn0.{}.sig", pkce::base64url(claims.to_string().as_bytes()));
            value.metadata.as_mut().unwrap().insert("idToken".into(), json!(jwt));
            value
        };
        assert_eq!(
            flow.label(&with_claims(json!({"email": "alice@acme.test", "preferred_username": "alice"}))).as_deref(),
            Some("alice@acme.test · Acme SSO")
        );
        assert_eq!(
            flow.label(&with_claims(json!({"preferred_username": "alice", "name": "Alice A"}))).as_deref(),
            Some("alice · Acme SSO")
        );
        assert_eq!(flow.label(&with_claims(json!({"name": "Alice A"}))).as_deref(), Some("Alice A · Acme SSO"));
        assert_eq!(flow.label(&with_claims(json!({"sub": "user"}))).as_deref(), Some("Acme SSO"));
        assert_eq!(flow.label(&credential("https://acme.okta.com/", "client-1")).as_deref(), Some("Acme SSO"));
        // Opaque (non-JWT) id tokens decode to nothing.
        let mut opaque = credential("https://acme.okta.com/", "client-1");
        opaque.metadata.as_mut().unwrap().insert("id_token".into(), json!("opaque"));
        assert_eq!(flow.label(&opaque).as_deref(), Some("Acme SSO"));
        assert_eq!(jwt_expiry_ms("opaque"), None);
        let jwt = format!("eyJhbGciOiJub25lIn0.{}.sig", pkce::base64url(br#"{"exp": 1700000000}"#));
        assert_eq!(jwt_expiry_ms(&jwt), Some(1_700_000_000_000));
    }

    #[test]
    fn auth_method_selection_mirrors_the_sdk() {
        assert_eq!(select_auth_method(false, &[]), "none");
        assert_eq!(select_auth_method(true, &[]), "client_secret_basic");
        assert_eq!(select_auth_method(true, &["client_secret_basic".into()]), "client_secret_basic");
        assert_eq!(select_auth_method(true, &["client_secret_post".into()]), "client_secret_post");
        assert_eq!(select_auth_method(true, &["client_secret_post".into(), "client_secret_basic".into()]), "client_secret_basic");
        assert_eq!(select_auth_method(true, &["none".into()]), "none");
        assert_eq!(select_auth_method(false, &["client_secret_basic".into()]), "none");
    }

    #[test]
    fn discovery_urls_match_oc_mcp() {
        let root = build_discovery_urls("https://auth.test").unwrap();
        let root: Vec<String> = root.into_iter().map(|(u, _)| u).collect();
        assert_eq!(
            root,
            vec!["https://auth.test/.well-known/oauth-authorization-server", "https://auth.test/.well-known/openid-configuration"]
        );
        let tenant = build_discovery_urls("https://auth.test/tenant/").unwrap();
        let tenant: Vec<String> = tenant.into_iter().map(|(u, _)| u).collect();
        assert_eq!(
            tenant,
            vec![
                "https://auth.test/.well-known/oauth-authorization-server/tenant",
                "https://auth.test/.well-known/openid-configuration/tenant",
                "https://auth.test/tenant/.well-known/openid-configuration",
            ]
        );
        assert!(build_discovery_urls("not a url").is_err());
    }

    #[test]
    fn to_credential_expiry_rules() {
        let config = config();
        let tokens = |expires_in: Option<f64>, access: &str| TokenResponse {
            access_token: access.into(),
            refresh_token: Some("refresh-1".into()),
            expires_in,
            id_token: None,
            scope: None,
        };
        let before = now_ms();
        let value = to_credential(&config, tokens(Some(3600.0), "opaque"), None);
        assert!((before + 3_600_000..=now_ms() + 3_600_000).contains(&value.expires));
        // No expires_in, opaque access, refresh present: one hour.
        let value = to_credential(&config, tokens(None, "opaque"), None);
        assert!((before + UNKNOWN_LIFETIME_MS..=now_ms() + UNKNOWN_LIFETIME_MS).contains(&value.expires));
        // JWT access exp applies; opaque without refresh never expires client-side.
        let jwt = format!("eyJhbGciOiJub25lIn0.{}.sig", pkce::base64url(br#"{"exp": 1700000000}"#));
        assert_eq!(to_credential(&config, tokens(None, &jwt), None).expires, 1_700_000_000_000);
        let mut no_refresh = tokens(None, "opaque");
        no_refresh.refresh_token = None;
        assert_eq!(to_credential(&config, no_refresh, None).expires, 0);
        // token: "id" persists the earlier of access and ID token.
        let mut id_config = config.clone();
        id_config.token = Some("id".into());
        let mut with_id = tokens(Some(7200.0), "opaque");
        with_id.id_token = Some(jwt.clone());
        assert_eq!(to_credential(&id_config, with_id, None).expires, 1_700_000_000_000);
    }
}
