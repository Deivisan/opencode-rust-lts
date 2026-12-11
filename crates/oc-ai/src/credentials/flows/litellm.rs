//! LiteLLM browser sign-in (`packages/core/src/plugin/provider/litellm.ts`, #68347): the proxy's own PKCE contract
//! (`/.well-known/litellm-cli-auth`, LiteLLM v1.99.0+) with dynamic client registration, a loopback callback, a
//! one-time-rotating refresh token and revocation of the refresh token. The catalog/discovery half is in
//! [`crate::catalog::litellm`]; the runtime refresh loop is in core's `litellm` module.
//!
//! The provider-named identity branch of upstream's plugin (`{identity:<id>}` headers and identity tokens) is not
//! here: identities are the separate M3 batch, which this fork has not ported yet.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use tokio_util::sync::CancellationToken;

use super::{Received, await_deferred, bind};
use crate::credentials::callback::{Handler, Once, Request, Response};
use crate::credentials::form::FormAnswer;
use crate::credentials::http::{FlowContext, transport};
use crate::credentials::integration::{AuthorizeResult, FlowError, FlowResult, OAuthMethod, OAuthMethodInfo, SubmitFn};
use crate::credentials::page::{self, CallbackPageOptions};
use crate::credentials::pkce;
use crate::credentials::redirect;
use crate::credentials::{EnvSource, Metadata, OAuthValue, now_ms};

pub const INTEGRATION_ID: &str = "litellm";
pub const METHOD_ID: &str = "browser";
/// LiteLLM's dashboard documents `LITELLM_API_KEY`; its own CLI and SDK read the `LITELLM_PROXY_*` names.
pub const KEY_ENV: &[&str] = &["LITELLM_API_KEY", "LITELLM_PROXY_API_KEY"];
pub const BASE_URL_ENV: &[&str] = &["LITELLM_BASE_URL", "LITELLM_PROXY_URL"];
pub const TOO_OLD: &str = "This LiteLLM proxy doesn't offer browser sign-in, which needs LiteLLM v1.99.0 or later. Connect with a LiteLLM API key instead.";
pub const INSTRUCTIONS: &str = "Sign in to LiteLLM in your browser and approve OpenCode. This window will close automatically.";

const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const TEAM_TIMEOUT: Duration = Duration::from_secs(5);
const REVOKE_TIMEOUT: Duration = Duration::from_secs(5);

/// The proxy root resolved from config/environment at registration time (`preset` upstream): the OAuth method's
/// form is shown only while it is empty, and `authorize` prefers it over the form answer, like upstream.
pub type BaseUrlPreset = Arc<Mutex<Option<String>>>;

/// An empty [`BaseUrlPreset`].
pub fn base_url_preset() -> BaseUrlPreset {
    Arc::new(Mutex::new(None))
}

/// `resolveRoot`: LiteLLM serves its OpenAI routes with and without `/v1`, so both spellings of the URL name the
/// same proxy. Anything but an http(s) URL has no root.
pub fn resolve_root(input: Option<&str>) -> Option<String> {
    let input = input?;
    let url = url::Url::parse(input.trim()).ok()?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return None;
    }
    let root = format!("{}{}", url.origin().ascii_serialization(), url.path()).trim_end_matches('/').to_string();
    Some(root.strip_suffix("/v1").map(str::to_string).unwrap_or(root))
}

/// The first set `BASE_URL_ENV` variable (`find(Boolean)` upstream: an empty value counts as unset), resolved.
pub fn env_root(env: &EnvSource) -> Option<String> {
    BASE_URL_ENV.iter().filter_map(|name| env(name)).find(|value| !value.is_empty()).as_deref().and_then(|v| resolve_root(Some(v)))
}

/// The raw first set `BASE_URL_ENV` variable, unresolved (the discovery load resolves the winning raw value once,
/// as upstream does).
pub fn env_base_url(env: &EnvSource) -> Option<String> {
    BASE_URL_ENV.iter().filter_map(|name| env(name)).find(|value| !value.is_empty())
}

/// `preset`: a configured `baseURL` wins over the environment.
pub fn preset_root(configured: Option<&str>, env: &EnvSource) -> Option<String> {
    resolve_root(configured).or_else(|| env_root(env))
}

/// `RenewalRefused.message` (the runtime reads it back from the authorization error to set the connection status).
pub fn renewal_refused_message(reason: &str) -> String {
    format!("LiteLLM refused to renew your sign-in ({reason}). Sign in with LiteLLM again.")
}

/// The refusal reason when `message` is a [`renewal_refused_message`].
pub fn renewal_refusal(message: &str) -> Option<String> {
    message.strip_prefix("LiteLLM refused to renew your sign-in (")?.strip_suffix("). Sign in with LiteLLM again.").map(str::to_string)
}

/// What renewing and revoking a sign-in need, kept on its credential (`SignIn` upstream).
#[derive(Debug, Clone, PartialEq)]
pub struct SignIn {
    pub base_url: String,
    pub client_id: String,
    pub token_endpoint: String,
    pub revocation_endpoint: String,
    pub resource: String,
    pub user_id: Option<String>,
    pub team_id: Option<String>,
    pub team_name: Option<String>,
}

fn meta_string(metadata: &Map<String, Value>, key: &str) -> Option<Option<String>> {
    match metadata.get(key) {
        None => Some(None),
        Some(Value::String(value)) => Some(Some(value.clone())),
        Some(_) => None,
    }
}

/// A required string that must not be empty (a corrupt metadata block degrades to `needs_auth`).
fn meta_required(metadata: &Map<String, Value>, key: &str) -> Option<String> {
    metadata.get(key).and_then(Value::as_str).filter(|v| !v.is_empty()).map(str::to_string)
}

/// `decodeSignIn`: the five endpoints as non-empty strings, the rest optional strings.
pub fn decode_sign_in(metadata: Option<&Metadata>) -> Option<SignIn> {
    let metadata = metadata?;
    Some(SignIn {
        base_url: meta_required(metadata, "baseURL")?,
        client_id: meta_required(metadata, "clientID")?,
        token_endpoint: meta_required(metadata, "tokenEndpoint")?,
        revocation_endpoint: meta_required(metadata, "revocationEndpoint")?,
        resource: meta_required(metadata, "resource")?,
        user_id: meta_string(metadata, "userID")?,
        team_id: meta_string(metadata, "teamID")?,
        team_name: meta_string(metadata, "teamName")?,
    })
}

impl SignIn {
    fn metadata(&self) -> Metadata {
        let mut metadata = Metadata::new();
        metadata.insert("baseURL".into(), json!(self.base_url));
        metadata.insert("clientID".into(), json!(self.client_id));
        metadata.insert("tokenEndpoint".into(), json!(self.token_endpoint));
        metadata.insert("revocationEndpoint".into(), json!(self.revocation_endpoint));
        metadata.insert("resource".into(), json!(self.resource));
        if let Some(user_id) = &self.user_id {
            metadata.insert("userID".into(), json!(user_id));
        }
        if let Some(team_id) = &self.team_id {
            metadata.insert("teamID".into(), json!(team_id));
        }
        if let Some(team_name) = &self.team_name {
            metadata.insert("teamName".into(), json!(team_name));
        }
        metadata
    }
}

/// The browser method's `baseURL` form field (`baseURLField` upstream).
pub fn base_url_field() -> Value {
    json!({
        "type": "string",
        "key": "baseURL",
        "title": "LiteLLM proxy URL",
        "placeholder": "e.g. http://localhost:4000",
        "pattern": "^https?://\\S+$",
        "required": true,
    })
}

pub struct LiteLLMBrowser {
    pub ctx: FlowContext,
    /// Posts never follow redirects (`redirect: "manual"` upstream): a 307/308 would replay the code, verifier or
    /// refresh token to wherever it points.
    pub post_http: Option<reqwest::Client>,
    pub env: EnvSource,
    pub preset: BaseUrlPreset,
}

impl LiteLLMBrowser {
    pub fn new(ctx: FlowContext, env: EnvSource, preset: BaseUrlPreset) -> Self {
        Self { ctx, post_http: no_redirect_client(), env, preset }
    }

    /// With an explicit POST client (tests serve the proxy over loopback with their own client).
    pub fn with_post_client(ctx: FlowContext, post_http: reqwest::Client, env: EnvSource, preset: BaseUrlPreset) -> Self {
        Self { ctx, post_http: Some(post_http), env, preset }
    }

    fn post_client(&self) -> FlowResult<reqwest::Client> {
        self.post_http.clone().ok_or_else(|| FlowError::new("Could not create the HTTP client for the LiteLLM sign-in"))
    }

    /// The proxy root this sign-in targets: the configured/environment preset, then the form answer, then the
    /// environment again (upstream's `configured ?? answer ?? env`).
    fn root(&self, answer: &FormAnswer) -> Option<String> {
        self.preset.lock().clone()
            .or_else(|| answer.get("baseURL").and_then(Value::as_str).and_then(|v| resolve_root(Some(v))))
            .or_else(|| env_root(&self.env))
    }

    fn form(&self) -> Option<Vec<Value>> {
        (self.preset.lock().is_none() && env_root(&self.env).is_none()).then(|| vec![base_url_field()])
    }
}

fn no_redirect_client() -> Option<reqwest::Client> {
    // `None` when the HTTP stack can't be built (e.g. a broken TLS setup on the device): the flow then fails
    // at use with a FlowError instead of panicking the shared server task (#review 2026-12-11).
    oc_util::http::client_builder().redirect(reqwest::redirect::Policy::none()).build().ok()
}

fn options() -> CallbackPageOptions<'static> {
    CallbackPageOptions::provider("LiteLLM")
}

/// An OAuth error LiteLLM answered with (`LiteLLM.Refusal` upstream).
#[derive(Debug, Clone, PartialEq)]
struct Refusal {
    code: Option<String>,
    reason: String,
}

impl Refusal {
    fn message(&self) -> String {
        format!("LiteLLM refused the sign-in: {}", self.reason)
    }
}

enum PostError {
    Refusal(Refusal),
    Failed(String),
}

impl From<PostError> for FlowError {
    fn from(error: PostError) -> Self {
        match error {
            PostError::Refusal(refusal) => FlowError::new(refusal.message()),
            PostError::Failed(message) => FlowError::new(message),
        }
    }
}

enum PostBody<'a> {
    Json(Value),
    Form(&'a [(&'a str, &'a str)]),
}

/// `post`: a POST answered with its body text, or a [`Refusal`] decoded from an error body.
async fn post(http: &reqwest::Client, user_agent: &str, url: &str, body: PostBody<'_>) -> Result<String, PostError> {
    let mut request = http.post(url).header("Accept", "application/json").header("User-Agent", user_agent);
    request = match body {
        PostBody::Json(value) => request.header("Content-Type", "application/json").body(value.to_string()),
        PostBody::Form(pairs) => request
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(pkce::form_encode(pairs)),
    };
    let exchange = async {
        let response = request.send().await.map_err(|e| PostError::Failed(transport(e).message))?;
        let status = response.status().as_u16();
        let text = response.text().await.map_err(|e| PostError::Failed(transport(e).message))?;
        Ok::<(u16, String), PostError>((status, text))
    };
    let (status, text) = tokio::time::timeout(REQUEST_TIMEOUT, exchange)
        .await
        .map_err(|_| PostError::Failed("TimeoutError".into()))??;
    if (200..300).contains(&status) {
        return Ok(text);
    }
    let detail = serde_json::from_str::<Value>(&text).ok();
    let field = |key: &str| detail.as_ref().and_then(|v| v.get(key)).and_then(Value::as_str).filter(|v| !v.is_empty()).map(str::to_string);
    let code = field("error");
    let reason = field("error_description").or_else(|| field("detail")).or_else(|| code.clone()).unwrap_or_else(|| format!("HTTP {status}"));
    Err(PostError::Refusal(Refusal { code, reason }))
}

/// The sign-in contract (`/.well-known/litellm-cli-auth`, `Contract` upstream).
#[derive(Debug, Clone, PartialEq)]
struct Contract {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    registration_endpoint: String,
    revocation_endpoint: String,
    resource: String,
    methods: Vec<String>,
}

fn decode_contract(value: &Value) -> Option<Contract> {
    let object = value.as_object()?;
    if object.get("contract_version")?.as_f64()? != 1.0 {
        return None;
    }
    let string = |key: &str| object.get(key)?.as_str().map(str::to_string);
    let methods = object.get("code_challenge_methods_supported")?.as_array()?;
    let mut supported = Vec::with_capacity(methods.len());
    for method in methods {
        supported.push(method.as_str()?.to_string());
    }
    Some(Contract {
        issuer: string("issuer")?,
        authorization_endpoint: string("authorization_endpoint")?,
        token_endpoint: string("token_endpoint")?,
        registration_endpoint: string("registration_endpoint")?,
        revocation_endpoint: string("revocation_endpoint")?,
        resource: string("resource")?,
        methods: supported,
    })
}

enum DiscoverError {
    /// An unreachable proxy (timeout or transport failure).
    Unreachable,
    /// Any other answer: the proxy predates browser sign-in.
    Old,
}

/// `discoverSignIn`: LiteLLM's own client checks the same — the document must be issued for the proxy it was read
/// from, and every endpoint must be on that origin, so a sign-in never sends a code or refresh token elsewhere.
async fn discover(ctx: &FlowContext, root: &str) -> FlowResult<Contract> {
    let exchange = async {
        let response = ctx
            .http
            .get(format!("{root}/.well-known/litellm-cli-auth"))
            .header("Accept", "application/json")
            .header("User-Agent", ctx.user_agent.clone())
            .send()
            .await
            .map_err(|_| DiscoverError::Unreachable)?;
        if !response.status().is_success() {
            return Err(DiscoverError::Old);
        }
        let body: Value = response.json().await.map_err(|_| DiscoverError::Old)?;
        decode_contract(&body).ok_or(DiscoverError::Old)
    };
    let contract = match tokio::time::timeout(REQUEST_TIMEOUT, exchange).await {
        Ok(Ok(contract)) => contract,
        Ok(Err(DiscoverError::Unreachable)) | Err(_) => {
            return Err(FlowError::new(format!("Couldn't reach the LiteLLM proxy at {root}. Check its URL and try again.")));
        }
        Ok(Err(DiscoverError::Old)) => return Err(FlowError::new(TOO_OLD)),
    };
    if !contract.methods.iter().any(|method| method.as_str() == "S256") {
        return Err(FlowError::new("This LiteLLM proxy doesn't support PKCE S256 sign-in"));
    }
    if resolve_root(Some(&contract.issuer)).as_deref() != Some(root) {
        return Err(FlowError::new(format!(
            "This LiteLLM proxy signs in at {}. Set that as its URL, then sign in again.",
            contract.issuer
        )));
    }
    let origin = url::Url::parse(root).map(|url| url.origin().ascii_serialization());
    let foreign: Vec<&str> = [
        contract.authorization_endpoint.as_str(),
        contract.token_endpoint.as_str(),
        contract.registration_endpoint.as_str(),
        contract.revocation_endpoint.as_str(),
        contract.resource.as_str(),
    ]
    .into_iter()
    .filter(|endpoint| {
        let parsed = url::Url::parse(endpoint).map(|url| url.origin().ascii_serialization());
        parsed.as_ref().ok() != origin.as_ref().ok()
    })
    .collect();
    if !foreign.is_empty() {
        let origin = origin.unwrap_or_else(|_| root.to_string());
        return Err(FlowError::new(format!("LiteLLM's sign-in names endpoints outside {origin}: {}", foreign.join(", "))));
    }
    Ok(contract)
}

/// Token response fields (`Tokens` upstream).
struct Tokens {
    access: String,
    expires_in: f64,
    refresh: String,
    user_id: Option<String>,
    team_id: Option<String>,
}

fn decode_tokens(value: &Value) -> Option<Tokens> {
    let object = value.as_object()?;
    let non_empty = |key: &str| object.get(key)?.as_str().filter(|v| !v.is_empty()).map(str::to_string);
    let expires_in = object.get("expires_in")?.as_f64().filter(|n| *n > 0.0)?;
    let optional = |key: &str| match object.get(key) {
        None | Some(Value::Null) => Some(None),
        Some(Value::String(value)) => Some(Some(value.clone())),
        Some(_) => None,
    };
    Some(Tokens {
        access: non_empty("access_token")?,
        expires_in,
        refresh: non_empty("refresh_token")?,
        user_id: optional("user_id")?,
        team_id: optional("team_id")?,
    })
}

/// `tokens`: exchanges a code or refresh token. A refresh token works once: LiteLLM refuses it after it rotates,
/// so the new pair is what the credential keeps. The sign-in details already on the credential carry over, as
/// upstream's spread of `sign` does.
async fn tokens(http: &reqwest::Client, user_agent: &str, sign: &SignIn, form: &[(&str, &str)]) -> Result<OAuthValue, PostError> {
    let text = post(http, user_agent, &sign.token_endpoint, PostBody::Form(form)).await?;
    let invalid = || PostError::Failed("Invalid LiteLLM token response".into());
    let body: Value = serde_json::from_str(&text).map_err(|_| invalid())?;
    let token = decode_tokens(&body).ok_or_else(invalid)?;
    let mut merged = sign.clone();
    if token.user_id.as_deref().is_some_and(|v| !v.is_empty()) {
        merged.user_id = token.user_id;
    }
    if token.team_id.as_deref().is_some_and(|v| !v.is_empty()) {
        merged.team_id = token.team_id;
    }
    Ok(OAuthValue {
        method_id: METHOD_ID.into(),
        access: token.access,
        refresh: token.refresh,
        expires: (now_ms() as f64 + token.expires_in * 1000.0).max(0.0) as u64,
        metadata: Some(merged.metadata()),
    })
}

/// `withTeamName`: the token response names the team only by ID. A member may read their team's info, which has
/// its name; a proxy that refuses leaves the ID to name it.
async fn with_team_name(ctx: &FlowContext, root: &str, credential: OAuthValue) -> OAuthValue {
    let Some(team_id) = decode_sign_in(credential.metadata.as_ref()).and_then(|sign| sign.team_id) else {
        return credential;
    };
    let exchange = async {
        let response = ctx
            .http
            .get(format!("{root}/team/info"))
            .query(&[("team_id", team_id.as_str())])
            .header("Accept", "application/json")
            .header("Authorization", format!("Bearer {}", credential.access))
            .header("User-Agent", ctx.user_agent.clone())
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        let body: Value = response.json().await.ok()?;
        body.get("team_info")?.get("team_alias")?.as_str().filter(|alias| !alias.is_empty()).map(str::to_string)
    };
    let team_name = tokio::time::timeout(TEAM_TIMEOUT, exchange).await.ok().flatten();
    match team_name {
        Some(team_name) => {
            let mut credential = credential;
            if let Some(metadata) = credential.metadata.as_mut() {
                metadata.insert("teamName".into(), json!(team_name));
            }
            credential
        }
        None => credential,
    }
}

#[async_trait]
impl OAuthMethod for LiteLLMBrowser {
    fn integration_id(&self) -> String {
        INTEGRATION_ID.into()
    }

    fn info(&self) -> OAuthMethodInfo {
        let info = OAuthMethodInfo::new(METHOD_ID, "Sign in with LiteLLM");
        match self.form() {
            Some(form) => info.with_form(form),
            None => info,
        }
    }

    async fn authorize(&self, answer: FormAnswer, scope: CancellationToken) -> FlowResult<AuthorizeResult> {
        let Some(root) = self.root(&answer) else {
            return Err(FlowError::new("Enter your LiteLLM proxy URL"));
        };
        let contract = discover(&self.ctx, &root).await?;
        let state = pkce::random_state();
        let pkce = pkce::base64_pkce(32);
        let (once, rx) = Once::<FlowResult<Received<String>>>::new();
        let submit: SubmitFn = redirect::submit(state.clone(), once.clone(), |code, _| Received::pasted(code));
        let expected = state.clone();
        let handler: Handler = Arc::new(move |request: Request| {
            let once = once.clone();
            let state = expected.clone();
            Box::pin(async move {
                if request.method != "GET" || request.path != "/callback" {
                    return Some(Response::new(404, ""));
                }
                if request.param("state").as_deref() != Some(state.as_str()) {
                    return Some(Response::html(400, page::error("Invalid OAuth state", &CallbackPageOptions::default())));
                }
                if let Some(error) = request.param("error_description").or_else(|| request.param("error")) {
                    once.complete(Err(FlowError::new(error.clone())));
                    return Some(Response::html(400, page::error(&error, &options())));
                }
                let Some(code) = request.param("code").filter(|code| !code.is_empty()) else {
                    return Some(Response::new(400, "Missing authorization code"));
                };
                let (responder, response) = tokio::sync::oneshot::channel();
                if !once.complete(Ok(Received { value: code, responder: Some(responder) })) {
                    return Some(Response::new(409, "OAuth callback already received"));
                }
                response.await.ok()
            })
        });
        let bound = bind("127.0.0.1", 0, None).await?;
        let port = bound.port;
        bound.serve(handler, scope);
        let redirect = format!("http://127.0.0.1:{port}/callback");
        let post_http = self.post_client()?;
        let registered = post(
            &post_http,
            &self.ctx.user_agent,
            &contract.registration_endpoint,
            PostBody::Json(json!({
                "client_name": "opencode",
                "redirect_uris": [redirect],
                "grant_types": ["authorization_code", "refresh_token"],
                "response_types": ["code"],
                "token_endpoint_auth_method": "none",
            })),
        )
        .await
        .map_err(FlowError::from)?;
        let invalid = || FlowError::new("Invalid LiteLLM registration response");
        let body: Value = serde_json::from_str(&registered).map_err(|_| invalid())?;
        let client_id = body
            .get("client_id")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
            .ok_or_else(invalid)?;
        let url = format!(
            "{}?{}",
            contract.authorization_endpoint,
            pkce::form_encode(&[
                ("response_type", "code"),
                ("client_id", client_id.as_str()),
                ("redirect_uri", redirect.as_str()),
                ("state", state.as_str()),
                ("code_challenge", pkce.challenge.as_str()),
                ("code_challenge_method", "S256"),
                ("resource", contract.resource.as_str()),
            ])
        );
        let sign = SignIn {
            base_url: root.clone(),
            client_id: client_id.clone(),
            token_endpoint: contract.token_endpoint.clone(),
            revocation_endpoint: contract.revocation_endpoint.clone(),
            resource: contract.resource.clone(),
            user_id: None,
            team_id: None,
            team_name: None,
        };
        let post_http = self.post_client()?;
        let user_agent = self.ctx.user_agent.clone();
        let ctx = self.ctx.clone();
        let callback = async move {
            let Received { value: code, responder } = await_deferred(rx).await?;
            let result = tokens(
                &post_http,
                &user_agent,
                &sign,
                &[
                    ("grant_type", "authorization_code"),
                    ("code", code.as_str()),
                    ("redirect_uri", redirect.as_str()),
                    ("client_id", client_id.as_str()),
                    ("code_verifier", pkce.verifier.as_str()),
                    ("resource", contract.resource.as_str()),
                ],
            )
            .await
            .map_err(FlowError::from);
            let result = match result {
                Ok(credential) => Ok(with_team_name(&ctx, &root, credential).await),
                Err(error) => Err(error),
            };
            let page = match &result {
                Ok(_) => Response::html(200, page::success(&options())),
                Err(error) => Response::html(400, page::error(&error.message, &options())),
            };
            Received::<()>::respond(responder, page);
            result
        };
        Ok(AuthorizeResult::auto(url, INSTRUCTIONS, callback).with_submit(submit))
    }

    fn can_refresh(&self) -> bool {
        true
    }

    /// `renew`: `invalid_grant` is final (a revoked, used or expired refresh token, or a user no longer in the
    /// team — [`renewal_refused_message`]); anything else, such as a proxy that is briefly down, may pass.
    async fn refresh(&self, value: OAuthValue) -> FlowResult<OAuthValue> {
        let Some(sign) = decode_sign_in(value.metadata.as_ref()) else {
            return Err(FlowError::new(renewal_refused_message("the sign-in is missing its LiteLLM details")));
        };
        let post_http = self.post_client()?;
        tokens(
            &post_http,
            &self.ctx.user_agent,
            &sign,
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", value.refresh.as_str()),
                ("client_id", sign.client_id.as_str()),
                ("resource", sign.resource.as_str()),
            ],
        )
        .await
        .map_err(|error| match error {
            PostError::Refusal(refusal) if refusal.code.as_deref() == Some("invalid_grant") => {
                FlowError::new(renewal_refused_message(&refusal.reason))
            }
            other => FlowError::from(other),
        })
    }

    fn can_revoke(&self) -> bool {
        true
    }

    /// The access token is a LiteLLM key that runs out within its expiry on its own; revoking the refresh token
    /// stops it from being renewed. Removal waits on this, so it gives up after 5 seconds.
    async fn revoke(&self, value: OAuthValue) -> FlowResult<()> {
        let Some(sign) = decode_sign_in(value.metadata.as_ref()) else {
            return Ok(());
        };
        let form = [
            ("token", value.refresh.as_str()),
            ("token_type_hint", "refresh_token"),
            ("client_id", sign.client_id.as_str()),
        ];
        let post_http = self.post_client()?;
        let exchange = post(&post_http, &self.ctx.user_agent, &sign.revocation_endpoint, PostBody::Form(&form));
        tokio::time::timeout(REVOKE_TIMEOUT, exchange).await.map_err(|_| FlowError::new("TimeoutError"))?.map_err(FlowError::from)?;
        Ok(())
    }

    /// `userID · teamName` (or team ID): who signed in and the team the consent page attributed it to.
    fn label(&self, value: &OAuthValue) -> Option<String> {
        let sign = decode_sign_in(value.metadata.as_ref())?;
        let label = [sign.user_id, sign.team_name.or(sign.team_id)]
            .into_iter()
            .flatten()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        (!label.is_empty()).then_some(label)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roots_resolve_like_upstream() {
        assert_eq!(resolve_root(Some("http://localhost:4000")), Some("http://localhost:4000".into()));
        assert_eq!(resolve_root(Some("http://localhost:4000/v1/")), Some("http://localhost:4000".into()));
        assert_eq!(resolve_root(Some(" https://proxy.example.com/prefix/v1 ")), Some("https://proxy.example.com/prefix".into()));
        assert_eq!(resolve_root(Some("https://proxy.example.com/prefix/")), Some("https://proxy.example.com/prefix".into()));
        assert_eq!(resolve_root(Some("ftp://proxy.example.com")), None);
        assert_eq!(resolve_root(Some("not a url")), None);
        assert_eq!(resolve_root(None), None);
        // Only one trailing `/v1` is stripped.
        assert_eq!(resolve_root(Some("http://h/v1/v1")), Some("http://h/v1".into()));
    }

    #[test]
    fn sign_in_metadata_round_trips_and_labels() {
        let sign = SignIn {
            base_url: "http://h".into(),
            client_id: "c".into(),
            token_endpoint: "http://h/token".into(),
            revocation_endpoint: "http://h/revoke".into(),
            resource: "http://h".into(),
            user_id: Some("alice@company.example".into()),
            team_id: Some("team-payments".into()),
            team_name: Some("Payments".into()),
        };
        assert_eq!(decode_sign_in(Some(&sign.metadata())), Some(sign.clone()));
        assert_eq!(
            renewal_refusal(&renewal_refused_message("the user is no longer a member")),
            Some("the user is no longer a member".into())
        );
        assert_eq!(decode_sign_in(Some(&Metadata::new())), None);
    }
}
