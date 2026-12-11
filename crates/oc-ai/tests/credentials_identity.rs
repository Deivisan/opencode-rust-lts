//! Shared OIDC identity sign-in (2.5.1 M3.2): the `identity:<id>` flow against a fake IdP (discovery,
//! PKCE loopback + pasted redirect, bound refresh, in-place invalidation) and the shared-sign-in
//! persistence in the integration registry (stored once under `identity:<id>`, listed before the
//! provider's own connections, replaced on re-sign-in).

use async_trait::async_trait;
use oc_ai::credentials::callback::{self, Request, Response, sync_handler};
use oc_ai::credentials::flows::identity::{IdentityOidcConfig, IdentityOidcFlow, invalidated, owns};
use oc_ai::credentials::form::FormAnswer;
use oc_ai::credentials::http::FlowContext;
use oc_ai::credentials::integration::{
    AttemptStatus, AuthorizeResult, ConnectionInfo, FlowResult, Integrations, Method, OAuthConnect, OAuthMethod,
    OAuthMethodInfo,
};
use oc_ai::credentials::pkce;
use oc_ai::credentials::store::{CredentialStore, CredentialUpdate, MemoryCredentialStore};
use oc_ai::credentials::{Metadata, OAuthValue, map_env, now_ms};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio_util::sync::{CancellationToken, DropGuard};

const UA: &str = "opencode/test/1.0.0/cli";

fn ctx() -> FlowContext {
    FlowContext::with_client(reqwest::Client::builder().no_proxy().build().unwrap(), UA)
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).build().unwrap()
}

struct Mock {
    base: String,
    requests: Arc<Mutex<Vec<Request>>>,
    _guard: DropGuard,
}

impl Mock {
    fn requests_to(&self, path: &str) -> Vec<Request> {
        self.requests.lock().iter().filter(|r| r.path == path).cloned().collect()
    }
}

/// Hand-rolled HTTP mock (same shape as `credentials_flows.rs`): `route(request, nth call to this path)`.
async fn mock(route: impl Fn(&Request, usize) -> Response + Send + Sync + 'static) -> Mock {
    let requests = Arc::new(Mutex::new(Vec::<Request>::new()));
    let counts = Arc::new(Mutex::new(HashMap::<String, usize>::new()));
    let recorded = requests.clone();
    let handler = sync_handler(move |request| {
        let n = {
            let mut counts = counts.lock();
            let entry = counts.entry(request.path.clone()).or_insert(0);
            *entry += 1;
            *entry - 1
        };
        recorded.lock().push(request.clone());
        route(&request, n)
    });
    let bound = callback::bind("127.0.0.1", 0).await.unwrap();
    let base = format!("http://127.0.0.1:{}", bound.port);
    let scope = CancellationToken::new();
    bound.serve(handler, scope.clone());
    Mock { base, requests, _guard: scope.drop_guard() }
}

fn json_response(status: u16, value: Value) -> Response {
    Response::json(status, value.to_string())
}

fn query_pairs(url: &str) -> Vec<(String, String)> {
    url::Url::parse(url).unwrap().query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect()
}

fn param(url: &str, key: &str) -> String {
    query_pairs(url).into_iter().find(|(k, _)| k == key).map(|(_, v)| v).unwrap()
}

fn body_pairs(request: &Request) -> Vec<(String, String)> {
    url::form_urlencoded::parse(&request.body).map(|(k, v)| (k.into_owned(), v.into_owned())).collect()
}

fn body_field<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

fn fake_jwt(claims: Value) -> String {
    format!("eyJhbGciOiJub25lIn0.{}.sig", pkce::base64url(claims.to_string().as_bytes()))
}

fn exp_in(seconds: u64) -> u64 {
    now_ms() / 1000 + seconds
}

#[derive(Default)]
struct Idp {
    generation: Mutex<u32>,
    live_refresh: Mutex<String>,
    reject_refresh: Mutex<bool>,
}

impl Idp {
    fn issue(&self) -> Response {
        let mut generation = self.generation.lock();
        *generation += 1;
        let n = *generation;
        let refresh = format!("refresh-{n}");
        *self.live_refresh.lock() = refresh.clone();
        json_response(200, json!({
            "access_token": format!("access-{n}"),
            "token_type": "Bearer",
            "expires_in": 3600,
            "refresh_token": refresh,
            "id_token": fake_jwt(json!({"sub": "user", "email": "alice@acme.test", "exp": exp_in(3600)})),
        }))
    }
}

async fn idp() -> (Mock, Arc<Idp>) {
    let state = Arc::new(Idp::default());
    let base_cell: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let handler_state = state.clone();
    let handler_base = base_cell.clone();
    let server = mock(move |request, _| {
        let base = handler_base.lock().clone().unwrap();
        match request.path.as_str() {
            "/.well-known/oauth-authorization-server" => Response::new(404, ""),
            "/.well-known/openid-configuration" => json_response(200, json!({
                "issuer": base,
                "authorization_endpoint": format!("{base}/authorize"),
                "token_endpoint": format!("{base}/token"),
                "jwks_uri": format!("{base}/jwks"),
                "response_types_supported": ["code"],
                "subject_types_supported": ["public"],
                "id_token_signing_alg_values_supported": ["RS256"],
                "code_challenge_methods_supported": ["S256"],
            })),
            "/token" => {
                let form = body_pairs(request);
                match body_field(&form, "grant_type") {
                    Some("authorization_code") => handler_state.issue(),
                    Some("refresh_token") => {
                        if *handler_state.reject_refresh.lock() {
                            return json_response(400, json!({"error": "invalid_grant", "error_description": "Session not active"}));
                        }
                        let live_refresh = handler_state.live_refresh.lock().clone();
                        if body_field(&form, "refresh_token") != Some(live_refresh.as_str()) {
                            return json_response(400, json!({"error": "invalid_grant", "error_description": "stale"}));
                        }
                        if body_field(&form, "scope") != Some("openid") {
                            return json_response(400, json!({"error": "invalid_scope", "error_description": "scope required"}));
                        }
                        handler_state.issue()
                    }
                    _ => json_response(400, json!({"error": "unsupported_grant_type"})),
                }
            }
            _ => Response::new(404, ""),
        }
    })
    .await;
    *base_cell.lock() = Some(server.base.clone());
    (server, state)
}

fn flow_config(issuer: &str) -> IdentityOidcConfig {
    IdentityOidcConfig {
        name: "Acme SSO".into(),
        issuer: issuer.into(),
        client_id: "client-1".into(),
        client_secret: None,
        scope: None,
        token: None,
        callback_port: None,
        redirect_uri: None,
    }
}

/// The full loopback sign-in via the browser redirect, then bound refresh (happy, refused and
/// foreign-issuer) against the fake IdP.
#[tokio::test]
async fn oidc_sign_in_loopback_then_bound_refresh() {
    let (idp_server, idp) = idp().await;
    let flow = IdentityOidcFlow::new(ctx(), map_env([] as [(&str, &str); 0]), flow_config(&idp_server.base), "acme", "acme-ai");
    assert_eq!(flow.integration_id(), "acme-ai");
    assert_eq!(flow.credential_integration_id(), "identity:acme");
    assert_eq!(flow.info().id, "oidc");
    assert_eq!(flow.info().label, "Sign in with Acme SSO");

    let scope = CancellationToken::new();
    let authorization = flow.authorize(FormAnswer::new(), scope.clone()).await.unwrap();
    assert!(authorization.url.starts_with(&format!("{}/authorize?", idp_server.base)), "{}", authorization.url);
    assert_eq!(param(&authorization.url, "client_id"), "client-1");
    assert_eq!(param(&authorization.url, "scope"), "openid");
    assert_eq!(param(&authorization.url, "code_challenge_method"), "S256");
    assert_eq!(param(&authorization.url, "response_type"), "code");
    let state = param(&authorization.url, "state");
    assert_eq!(state.len(), 43, "state is 32 random bytes, base64url");
    let redirect_uri = param(&authorization.url, "redirect_uri");
    let authorize_challenge = param(&authorization.url, "code_challenge");
    assert!(redirect_uri.starts_with("http://127.0.0.1:"), "{redirect_uri}");

    // The browser comes back to the loopback callback with the code (the callback page is only
    // answered after the token exchange, so `finish` runs concurrently, as in production).
    let finish = tokio::spawn(authorization.finish(None));
    let callback_url = format!("{redirect_uri}?code=code-1&state={state}");
    let page = client().get(&callback_url).send().await.unwrap();
    assert_eq!(page.status().as_u16(), 200);
    let value = finish.await.unwrap().unwrap();
    assert_eq!(value.method_id, "oidc");
    assert_eq!(value.access, "access-1");
    assert_eq!(value.refresh, "refresh-1");
    assert!(value.expires > now_ms());
    assert_eq!(value.meta_str("issuer"), Some(idp_server.base.as_str()));
    assert_eq!(value.meta_str("client_id"), Some("client-1"));
    assert!(value.meta_str("idToken").is_some_and(|t| !t.is_empty()));
    assert!(value.meta_str("id_token").is_some_and(|t| !t.is_empty()));
    assert!(owns(&flow.config, &value));
    assert_eq!(flow.label(&value).as_deref(), Some("alice@acme.test · Acme SSO"));

    // PKCE: the verifier sent to the token endpoint matches the challenge in the authorize URL.
    let token_requests = idp_server.requests_to("/token");
    assert_eq!(token_requests.len(), 1);
    let form = body_pairs(&token_requests[0]);
    assert_eq!(body_field(&form, "grant_type"), Some("authorization_code"));
    assert_eq!(body_field(&form, "code"), Some("code-1"));
    assert_eq!(body_field(&form, "redirect_uri"), Some(redirect_uri.as_str()));
    assert!(body_field(&form, "client_secret").is_none());
    let verifier = body_field(&form, "code_verifier").unwrap();
    assert_eq!(verifier.len(), 43);
    assert_eq!(pkce::challenge(verifier), authorize_challenge);

    // Happy refresh: new pair, scope sent, previous ID token replaced by the fresh one.
    let refreshed = flow.refresh(value.clone()).await.unwrap();
    assert_eq!(refreshed.access, "access-2");
    assert_eq!(refreshed.refresh, "refresh-2");
    assert!(owns(&flow.config, &refreshed));

    // A credential issued by another issuer/client is never refreshed (no token request leaves).
    let mut foreign = value.clone();
    {
        let metadata: &mut Metadata = foreign.metadata.as_mut().unwrap();
        metadata.insert("issuer".into(), json!("https://other.example.com"));
    }
    let before = idp_server.requests_to("/token").len();
    let error = flow.refresh(foreign).await.unwrap_err();
    assert!(error.message.contains("wasn't issued by"), "{}", error.message);
    assert_eq!(idp_server.requests_to("/token").len(), before);
    // And another client under the same issuer.
    let mut foreign_client = value.clone();
    {
        let metadata: &mut Metadata = foreign_client.metadata.as_mut().unwrap();
        metadata.insert("client_id".into(), json!("someone-else"));
    }
    assert!(flow.refresh(foreign_client).await.is_err());
    assert_eq!(idp_server.requests_to("/token").len(), before);

    // Refused refresh: invalidated in place, and never attempted again.
    *idp.reject_refresh.lock() = true;
    let refused = flow.refresh(refreshed.clone()).await.unwrap();
    assert_eq!(refused.access, "");
    assert_eq!(refused.refresh, "");
    assert_eq!(refused.expires, 0);
    assert_eq!(refused.metadata.as_ref().unwrap().get("rejected"), Some(&Value::Bool(true)));
    assert_eq!(refused.method_id, "oidc");
    assert_eq!(refused.meta_str("issuer"), Some(idp_server.base.as_str()));
    let after_refusal = idp_server.requests_to("/token").len();
    let again = flow.refresh(refused).await.unwrap();
    assert_eq!(again.expires, 0);
    assert_eq!(idp_server.requests_to("/token").len(), after_refusal, "a rejected sign-in is not refreshed again");
}

/// The pasted-redirect fallback (browser on another machine — the HOST path) completes the sign-in.
#[tokio::test]
async fn oidc_sign_in_via_pasted_redirect() {
    let (idp_server, _state) = idp().await;
    let flow = IdentityOidcFlow::new(ctx(), map_env([] as [(&str, &str); 0]), flow_config(&idp_server.base), "acme", "acme-ai");
    let authorization = flow.authorize(FormAnswer::new(), CancellationToken::new()).await.unwrap();
    let state = param(&authorization.url, "state");
    let redirect_uri = param(&authorization.url, "redirect_uri");
    let submit = authorization.submit.clone().expect("paste fallback offered");
    // A paste from a different sign-in is rejected without ending this one.
    assert_eq!(
        submit(format!("{redirect_uri}?code=code-1&state=other")).await.unwrap_err(),
        "This URL belongs to a different sign-in"
    );
    submit(format!("{redirect_uri}?code=code-9&state={state}")).await.unwrap();
    let value = authorization.finish(None).await.unwrap();
    assert_eq!(value.access, "access-1");
    let form = body_pairs(&idp_server.requests_to("/token")[0]);
    assert_eq!(body_field(&form, "code"), Some("code-9"));
}

/// A custom `redirect_uri` is validated strictly before any listener is trusted, and discovery
/// failures name the identity.
#[tokio::test]
async fn oidc_redirect_uri_and_discovery_validation() {
    let (idp_server, _state) = idp().await;
    let invalid = |config: IdentityOidcConfig| {
        IdentityOidcFlow::new(ctx(), map_env([] as [(&str, &str); 0]), config, "acme", "acme-ai")
    };
    let mut https = flow_config(&idp_server.base);
    https.redirect_uri = Some("https://acme.example.com/callback".into());
    let error = invalid(https).authorize(FormAnswer::new(), CancellationToken::new()).await.unwrap_err();
    assert!(error.message.contains("isn't an http:// URL"), "{}", error.message);

    let mut off_loopback = flow_config(&idp_server.base);
    off_loopback.redirect_uri = Some("http://evil.example.com/callback".into());
    let error = invalid(off_loopback).authorize(FormAnswer::new(), CancellationToken::new()).await.unwrap_err();
    assert!(error.message.contains("isn't on 127.0.0.1 or localhost"), "{}", error.message);

    let mut no_port = flow_config(&idp_server.base);
    no_port.redirect_uri = Some("http://127.0.0.1/callback".into());
    let error = invalid(no_port).authorize(FormAnswer::new(), CancellationToken::new()).await.unwrap_err();
    assert!(error.message.contains("names no port"), "{}", error.message);

    let mut mismatched = flow_config(&idp_server.base);
    mismatched.redirect_uri = Some("http://127.0.0.1:9999/callback".into());
    mismatched.callback_port = Some(1234);
    let error = invalid(mismatched).authorize(FormAnswer::new(), CancellationToken::new()).await.unwrap_err();
    assert!(error.message.contains("doesn't use callback_port 1234"), "{}", error.message);

    // No discovery document anywhere: the error names the identity and the issuer.
    let mut unreachable = flow_config(&idp_server.base);
    unreachable.issuer = format!("{}/tenant", idp_server.base);
    let error = invalid(unreachable).authorize(FormAnswer::new(), CancellationToken::new()).await.unwrap_err();
    assert!(error.message.contains("No OpenID configuration found for Acme SSO at"), "{}", error.message);
}

// ---------------------------------------------------------------------------------------------
// Shared sign-in persistence in the integration registry
// ---------------------------------------------------------------------------------------------

struct SharedMethod {
    generation: Arc<AtomicU64>,
    refreshes: Arc<AtomicU64>,
}

#[async_trait]
impl OAuthMethod for SharedMethod {
    fn integration_id(&self) -> String {
        "acme-ai".into()
    }
    fn credential_integration_id(&self) -> String {
        "identity:acme".into()
    }
    fn shared_identity_name(&self) -> Option<String> {
        Some("Acme SSO".into())
    }
    fn info(&self) -> OAuthMethodInfo {
        OAuthMethodInfo::new("oidc", "Sign in with Acme SSO")
    }
    async fn authorize(&self, _answer: FormAnswer, _scope: CancellationToken) -> FlowResult<AuthorizeResult> {
        let n = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let mut metadata = Metadata::new();
        metadata.insert("issuer".into(), json!("https://acme.example.com"));
        metadata.insert("client_id".into(), json!("client-1"));
        Ok(AuthorizeResult::auto(
            "https://acme.example.com/authorize",
            "Sign in",
            async move {
                Ok(OAuthValue {
                    method_id: "oidc".into(),
                    access: format!("access-{n}"),
                    refresh: format!("refresh-{n}"),
                    expires: now_ms() + 3_600_000,
                    metadata: Some(metadata),
                })
            },
        ))
    }
    fn can_refresh(&self) -> bool {
        true
    }
    async fn refresh(&self, value: OAuthValue) -> FlowResult<OAuthValue> {
        self.refreshes.fetch_add(1, Ordering::SeqCst);
        Ok(OAuthValue { access: "refreshed".into(), expires: now_ms() + 3_600_000, ..value })
    }
    fn label(&self, _value: &OAuthValue) -> Option<String> {
        Some("alice@acme.test · Acme SSO".into())
    }
}

async fn wait_complete(integrations: &Integrations, attempt: &str) {
    for _ in 0..200 {
        if !matches!(integrations.oauth_status("acme-ai", attempt).unwrap(), AttemptStatus::Pending { .. }) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("attempt never settled");
}

async fn sign_in(integrations: &Arc<Integrations>) -> String {
    let attempt = integrations
        .connect_oauth(OAuthConnect { integration_id: "acme-ai".into(), method_id: "oidc".into(), answer: None, label: None })
        .await
        .unwrap();
    wait_complete(integrations, &attempt.attempt_id).await;
    attempt.attempt_id
}

/// The shared credential persists under `identity:acme` (never under the listing provider), is listed
/// first with `experimental.identity`, resolves its refresh through the listing provider's method,
/// is replaced (one account) on re-sign-in, and surfaces `needs_auth` once rejected.
#[tokio::test]
async fn shared_sign_in_persists_once_and_replaces() {
    let store = MemoryCredentialStore::shared();
    let integrations = Integrations::with(store.clone(), map_env([] as [(&str, &str); 0]), oc_ai::credentials::system_clock());
    integrations.register_method("acme-ai", Method::Key { label: None, form: None });
    let method = Arc::new(SharedMethod { generation: Arc::new(AtomicU64::new(0)), refreshes: Arc::new(AtomicU64::new(0)) });
    integrations.register_oauth_first(method.clone());

    sign_in(&integrations).await;
    let stored = store.list("identity:acme").await.unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].label, "alice@acme.test · Acme SSO");
    assert_eq!(store.list("acme-ai").await.unwrap().len(), 0, "nothing persists under the listing provider");

    let info = integrations.get("acme-ai").await.unwrap().unwrap();
    assert_eq!(info.methods[0].to_json(), json!({"id": "oidc", "type": "oauth", "label": "Sign in with Acme SSO"}));
    match &info.connections[0] {
        ConnectionInfo::Credential { id, status, experimental, .. } => {
            assert_eq!(*id, stored[0].id);
            assert_eq!(status, &None);
            assert_eq!(experimental.as_ref().and_then(|e| e.identity.as_deref()), Some("Acme SSO"));
        }
        other => panic!("shared credential must be the first connection, got {other:?}"),
    }
    let active = integrations.active("acme-ai").await.unwrap().unwrap();
    assert_eq!(active.key(), format!("credential:{}", stored[0].id));

    // Re-sign-in replaces: still one credential, the new access token.
    sign_in(&integrations).await;
    let stored = store.list("identity:acme").await.unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].value.as_oauth().unwrap().access, "access-2");

    // Refresh through `resolve` finds the method via the storage integration.
    let mut value = stored[0].value.as_oauth().unwrap();
    value.expires = 1;
    store
        .update(&stored[0].id, CredentialUpdate { label: None, value: Some(value.into_value()) })
        .await
        .unwrap();
    let connection = integrations.active("acme-ai").await.unwrap().unwrap();
    let resolved = integrations.resolve(&connection).await.unwrap().unwrap();
    assert_eq!(resolved.as_oauth().unwrap().access, "refreshed");
    assert_eq!(method.refreshes.load(Ordering::SeqCst), 1);

    // A refused sign-in (`metadata.rejected`) surfaces as needs_auth pointing at /connect.
    let mut value = store.get(&stored[0].id).await.unwrap().unwrap().value.as_oauth().unwrap();
    value = invalidated(value);
    store
        .update(&stored[0].id, CredentialUpdate { label: None, value: Some(value.into_value()) })
        .await
        .unwrap();
    let info = integrations.get("acme-ai").await.unwrap().unwrap();
    match &info.connections[0] {
        ConnectionInfo::Credential { status, experimental, .. } => {
            let status = status.as_ref().expect("rejected shared sign-in carries a status");
            assert_eq!(status.status, "needs_auth");
            assert_eq!(status.message, "Sign in to Acme SSO in /connect");
            assert_eq!(experimental.as_ref().and_then(|e| e.identity.as_deref()), Some("Acme SSO"));
        }
        other => panic!("expected the shared credential first, got {other:?}"),
    }
}
