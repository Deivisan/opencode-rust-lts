//! The identity service (`packages/core/src/identity.ts`, 2.5.1 M3.3): a location service parallel
//! to `models.rs`/`mcp.rs` that owns the current token of each configured `oidc` identity and the
//! `{identity:<id>}` fill of request headers.
//!
//! The sign-in itself is M3.2 (`oc_ai::credentials::flows::identity::IdentityOidcFlow`, registered on
//! every provider that names the identity; the credential persists once under `identity:<id>`). This
//! service reads that credential through the location's [`Integrations`] registry, so a renewal runs
//! the registered flow's `refresh` under the store's refresh lock (`refresh_locked`/`refresh_stored`
//! in `oc-ai`, shared across processes through the credential flock) — the same path a normal
//! connection resolution takes. It never talks to the network itself.
//!
//! Two deliberate hardenings/contracts on top of upstream (research `m3-identities-oidc.md` §2.3/§3):
//!
//! * **Fill is restricted to the named identity.** Upstream `headers()` replaces every
//!   `{identity:<id>}` it finds, so a provider naming `acme` with a stray `{identity:vault}` header
//!   would send both tokens to `acme`'s gateway. Here [`IdentityService::headers`] (and the pure
//!   [`fill`]) only substitute the identity the provider/MCP server actually names; placeholders for
//!   any other identity stay literal. With no named identity nothing is filled at all (the literal
//!   placeholder reaches the gateway and fails there, exactly like the upstream flag-off path).
//! * **Fail-closed.** A provider that names an identity uses only that identity's token: an
//!   undefined identity is [`IdentityError::NotFound`], a missing/rejected/mismatched sign-in is
//!   [`IdentityError::SignInRequired`], and no other credential (the provider's own key included)
//!   is ever resolved as a fallback. Callers gate the whole branch on the `identities` flag, so
//!   with the flag off (`resolve_named` returns `None`) the pre-M3 behaviour is untouched.
//!
//! `command` identities do not exist in this fork's schema (M3 option B, schema-rejected in M3.1),
//! so there is no spawn path here.

use std::collections::HashSet;
use std::sync::Arc;

use indexmap::IndexMap;
use oc_ai::credentials::flows::identity::{
    IdentityOidcConfig, is_rejected, jwt_expiry_ms, owns, storage_integration_id,
};
use oc_ai::credentials::integration::ConnectionInfo;
use oc_ai::credentials::{Clock, CredentialValue, Integrations, system_clock};
use oc_config::schema::{Entry, Identity};

/// Renew this close to expiry (upstream `REFRESH_AHEAD`): short-lived tokens (Keycloak's 5-minute
/// default) are not renewed on every request, but a token is never sent within 30 s of dying.
pub const REFRESH_AHEAD_MS: u64 = 30_000;

const PLACEHOLDER_PREFIX: &str = "{identity:";

/// Identity service errors — messages byte-identical to upstream `Identity.NotFound` /
/// `.SignInRequired` / `.Token` (`Display` is hand-written: the sign-in message composes an
/// optional reason prefix).
#[derive(Debug, Clone, PartialEq)]
pub enum IdentityError {
    NotFound { identity: String },
    SignInRequired { identity: String, name: String, reason: Option<String> },
    Token { identity: String, name: String, detail: String },
}

impl std::fmt::Display for IdentityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IdentityError::NotFound { identity } => {
                write!(f, "Identity \"{identity}\" isn't defined. Add it to \"identities\" in your config.")
            }
            IdentityError::SignInRequired { name, reason, .. } => {
                if let Some(reason) = reason {
                    write!(f, "{reason}. ")?;
                }
                write!(f, "Sign in to {name} in /connect.")
            }
            IdentityError::Token { name, detail, .. } => write!(f, "Could not get a token for {name}: {detail}"),
        }
    }
}

impl std::error::Error for IdentityError {}

impl IdentityError {
    /// Upstream `_tag`.
    pub fn tag(&self) -> &'static str {
        match self {
            IdentityError::NotFound { .. } => "Identity.NotFound",
            IdentityError::SignInRequired { .. } => "Identity.SignInRequired",
            IdentityError::Token { .. } => "Identity.Token",
        }
    }

    fn sign_in(identity: &str, name: &str, reason: Option<&str>) -> Self {
        IdentityError::SignInRequired { identity: identity.into(), name: name.into(), reason: reason.map(str::to_string) }
    }
}

/// The identities from every config document, a later document replacing an earlier one's identity
/// of the same id (upstream `Identity.configured`; mirrors the identities fold of
/// `integrations::identity_sign_ins`, including integration-contributed documents).
pub fn configured(entries: &[Entry]) -> IndexMap<String, Identity> {
    let mut out: IndexMap<String, Identity> = IndexMap::new();
    for entry in entries {
        let Entry::Document { info, .. } = entry else { continue };
        for (id, identity) in info.identities.iter().flatten() {
            out.insert(id.clone(), identity.clone());
        }
    }
    out
}

/// The providers config names an identity for (upstream `Identity.providers`): later documents win
/// per provider; integration-contributed documents' providers are left out.
pub fn providers_named(entries: &[Entry]) -> IndexMap<String, String> {
    let mut out: IndexMap<String, String> = IndexMap::new();
    for entry in entries {
        let Entry::Document { info, integration: None, .. } = entry else { continue };
        for (id, provider) in info.providers.iter().flatten() {
            if let Some(identity) = &provider.identity {
                out.insert(id.clone(), identity.clone());
            }
        }
    }
    out
}

/// The identity `provider_id` names, when config names one.
pub fn named_for(entries: &[Entry], provider_id: &str) -> Option<String> {
    providers_named(entries).get(provider_id).cloned()
}

/// The identity a resolve must send for `provider_id`: the named one while the `identities` flag
/// is on, `None` otherwise (flag off: the provider keeps its own connection, upstream's
/// flag-off path; an identity named by a provider the flag does not cover yet never resolves).
pub fn resolve_named(entries: &[Entry], provider_id: &str, identities_enabled: bool) -> Option<String> {
    identities_enabled.then(|| named_for(entries, provider_id)).flatten()
}

/// Whether a token expiring at `expires` (epoch ms, `0` = never expires client-side) is due for
/// renewal at `now`: inside [`REFRESH_AHEAD_MS`] of expiry. An opaque token without an expiry
/// (`expires == 0`) is sent until the gateway refuses it (upstream `Credential.expiring`).
pub fn needs_refresh(expires: u64, now: u64) -> bool {
    expires != 0 && expires <= now.saturating_add(REFRESH_AHEAD_MS)
}

/// One placeholder occurrence found in a header value: byte range of the whole `{identity:<id>}`
/// and the id inside it.
fn placeholder_at(value: &str, start: usize) -> Option<(usize, &str)> {
    let rest = value.get(start + PLACEHOLDER_PREFIX.len()..)?;
    let close = rest.find('}')?;
    let id = &rest[..close];
    (!id.is_empty()).then_some((start + PLACEHOLDER_PREFIX.len() + close + 1, id))
}

/// The identities header values reference as `{identity:<id>}` (upstream `Identity.referenced`).
pub fn referenced(headers: &IndexMap<String, String>) -> HashSet<String> {
    let mut out = HashSet::new();
    for value in headers.values() {
        let mut from = 0;
        while let Some(rel) = value[from..].find(PLACEHOLDER_PREFIX) {
            let start = from + rel;
            match placeholder_at(value, start) {
                Some((end, id)) => {
                    out.insert(id.to_string());
                    from = end;
                }
                None => from = start + PLACEHOLDER_PREFIX.len(),
            }
        }
    }
    out
}

/// Sends `token` as the bearer token, replacing any `Authorization` header in `headers`
/// (upstream `Identity.bearer`: case-insensitive removal, `Authorization` appended last, so the
/// result never carries two `Authorization` entries).
pub fn bearer(headers: &IndexMap<String, String>, token: &str) -> IndexMap<String, String> {
    let mut out: IndexMap<String, String> =
        headers.iter().filter(|(k, _)| !k.eq_ignore_ascii_case("authorization")).map(|(k, v)| (k.clone(), v.clone())).collect();
    out.insert("Authorization".into(), format!("Bearer {token}"));
    out
}

/// Replaces every `{identity:<named>}` in the header values with `token` (the raw token, no
/// `Bearer` prefix — a referencing header chooses its own scheme, e.g.
/// `x-portkey-api-key: {identity:acme}`). Placeholders naming any other identity stay literal
/// (the hardening above).
pub fn fill(headers: &IndexMap<String, String>, named: &str, token: &str) -> IndexMap<String, String> {
    headers
        .iter()
        .map(|(key, value)| {
            let mut out = String::with_capacity(value.len());
            let mut from = 0;
            while let Some(rel) = value[from..].find(PLACEHOLDER_PREFIX) {
                let start = from + rel;
                match placeholder_at(value, start) {
                    Some((end, id)) => {
                        out.push_str(&value[from..start]);
                        if id == named {
                            out.push_str(token);
                        } else {
                            out.push_str(&value[start..end]);
                        }
                        from = end;
                    }
                    None => {
                        out.push_str(&value[from..start + PLACEHOLDER_PREFIX.len()]);
                        from = start + PLACEHOLDER_PREFIX.len();
                    }
                }
            }
            out.push_str(&value[from..]);
            (key.clone(), out)
        })
        .collect()
}

/// The `oc-ai` view of one configured identity (the conversion `integrations::identity_sign_ins`
/// does for registration; `oc-ai` does not depend on `oc-config`).
fn flow_config(oidc: &oc_config::schema::IdentityOidc) -> IdentityOidcConfig {
    IdentityOidcConfig {
        name: oidc.name.clone(),
        issuer: oidc.issuer.clone(),
        client_id: oidc.client_id.clone(),
        client_secret: oidc.client_secret.clone(),
        scope: oidc.scope.clone(),
        token: oidc.token.map(|t| t.as_str().to_string()),
        callback_port: oidc.callback_port,
        redirect_uri: oidc.redirect_uri.clone(),
    }
}

/// The identity service of one location: the configured identities plus the location's integration
/// registry (whose store holds the `identity:<id>` credentials and whose registered
/// `IdentityOidcFlow` renews them under lock). Built per resolve from the location's entries —
/// nothing token-shaped is cached, so a long session always sends a fresh token.
pub struct IdentityService {
    configured: IndexMap<String, Identity>,
    integrations: Arc<Integrations>,
    clock: Clock,
}

impl IdentityService {
    pub fn new(configured: IndexMap<String, Identity>, integrations: Arc<Integrations>) -> Self {
        Self { configured, integrations, clock: system_clock() }
    }

    /// [`IdentityService::new`] over the identities of `entries` (see [`configured`]).
    pub fn for_entries(integrations: Arc<Integrations>, entries: &[Entry]) -> Self {
        Self::new(configured(entries), integrations)
    }

    /// Injectable clock (tests).
    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    /// The identity configured under `id`, if any.
    pub fn get(&self, id: &str) -> Option<&Identity> {
        self.configured.get(id)
    }

    /// The `oc-ai` config of `id`, or [`IdentityError::NotFound`] when it isn't defined.
    pub fn oidc_config(&self, id: &str) -> Result<IdentityOidcConfig, IdentityError> {
        self.configured
            .get(id)
            .map(|identity| flow_config(identity.oidc()))
            .ok_or_else(|| IdentityError::NotFound { identity: id.into() })
    }

    /// A current token for `id`, renewed when it is about to expire (upstream `Identity.token`):
    /// the access token, or the ID token when the identity's `token` is `"id"` (reused only while
    /// unexpired). The saved sign-in must be `owns()`-ed by this definition — another
    /// issuer/client's credential is never sent and its refresh token never used; a refused
    /// renewal leaves the credential invalidated in place (M3.2) and surfaces as
    /// [`IdentityError::SignInRequired`], never as a fallback credential.
    ///
    /// The renewal itself goes through [`Integrations::resolve`] on the stored credential, i.e.
    /// the registered flow's `refresh` under the store's refresh lock (which re-reads the row and
    /// discards the result if the row changed meanwhile). That path re-checks expiry with the
    /// store's wider 5-minute window, which contains this service's 30 s decision, so a token
    /// this service considers due is always renewed there. Registration is part of the contract:
    /// catalog builds register the flow while the flag is on (`register_identity_sign_ins`), and
    /// resolution only runs against a built catalog.
    pub async fn token(&self, id: &str) -> Result<String, IdentityError> {
        let oidc = self.configured.get(id).map(|identity| identity.oidc());
        let Some(oidc) = oidc else { return Err(IdentityError::NotFound { identity: id.into() }) };
        let config = flow_config(oidc);
        let name = config.name.clone();
        let sign_in = |reason: Option<&str>| IdentityError::sign_in(id, &name, reason);
        let storage_id = storage_integration_id(id);
        let saved = self
            .integrations
            .store()
            .list(&storage_id)
            .await
            .map_err(|e| IdentityError::Token { identity: id.into(), name: name.clone(), detail: e.to_string() })?
            .into_iter()
            .last();
        let Some(saved) = saved else { return Err(sign_in(None)) };
        let Some(oauth) = saved.value.as_oauth() else { return Err(sign_in(None)) };
        if !owns(&config, &oauth) {
            return Err(sign_in(Some("The saved sign-in is for a different identity provider")));
        }
        let value = if needs_refresh(oauth.expires, (self.clock)()) && !is_rejected(&oauth) {
            let connection = ConnectionInfo::Credential {
                id: saved.id.clone(),
                label: saved.label.clone(),
                method: "oauth".into(),
                status: None,
                experimental: None,
            };
            let renewed = self
                .integrations
                .resolve(&connection)
                .await
                .map_err(|e| IdentityError::Token {
                    identity: id.into(),
                    name: name.clone(),
                    detail: format!("renewing the token failed: {e}"),
                })?
                .and_then(|value| value.as_oauth());
            let Some(renewed) = renewed else { return Err(sign_in(None)) };
            renewed
        } else {
            oauth
        };
        if !owns(&config, &value) {
            return Err(sign_in(None));
        }
        if is_rejected(&value) {
            return Err(sign_in(Some("The sign-in expired")));
        }
        if config.token.as_deref() != Some("id") {
            if value.access.is_empty() {
                return Err(IdentityError::Token {
                    identity: id.into(),
                    name,
                    detail: "the identity provider returned no access token".into(),
                });
            }
            return Ok(value.access);
        }
        let id_token = value.meta_str("idToken").or_else(|| value.meta_str("id_token")).filter(|t| !t.is_empty());
        let Some(id_token) = id_token else {
            return Err(sign_in(Some("The identity provider returned no ID token")));
        };
        if jwt_expiry_ms(id_token).unwrap_or(0) <= (self.clock)() {
            return Err(sign_in(Some("The ID token expired")));
        }
        Ok(id_token.to_string())
    }

    /// The headers with each `{identity:<named>}` replaced by that identity's current token
    /// (upstream `Identity.headers`, hardened to the named identity). Without a named identity
    /// the headers are returned unchanged — placeholders stay literal for the gateway to refuse.
    /// A named identity that isn't defined is [`IdentityError::NotFound`] even when no header
    /// references it (fail-closed: the provider named it, so its requests must not go out).
    pub async fn headers(
        &self,
        headers: &IndexMap<String, String>,
        named: Option<&str>,
    ) -> Result<IndexMap<String, String>, IdentityError> {
        let Some(named) = named else { return Ok(headers.clone()) };
        self.oidc_config(named)?;
        if !referenced(headers).contains(named) {
            return Ok(headers.clone());
        }
        let token = self.token(named).await?;
        Ok(fill(headers, named, &token))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use oc_ai::credentials::flows::identity::METHOD_ID;
    use oc_ai::credentials::integration::{AuthorizeResult, FlowResult, OAuthMethod, OAuthMethodInfo};
    use oc_ai::credentials::pkce;
    use oc_ai::credentials::store::{CreateCredential, CredentialStore, MemoryCredentialStore};
    use oc_ai::credentials::{Metadata, OAuthValue, map_env, now_ms};
    use oc_config::schema::{IdentityOidc, Info, Provider};
    use serde_json::json;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use tokio_util::sync::CancellationToken;

    fn oidc(issuer: &str, token: Option<&str>) -> Identity {
        Identity::Oidc(IdentityOidc {
            name: "Acme SSO".into(),
            issuer: issuer.into(),
            client_id: "client-1".into(),
            client_secret: None,
            scope: None,
            token: token.map(|t| if t == "id" { oc_config::schema::IdentityToken::Id } else { oc_config::schema::IdentityToken::Access }),
            callback_port: None,
            redirect_uri: None,
        })
    }

    fn entries() -> Vec<Entry> {
        let mut identities: IndexMap<String, Identity> = IndexMap::new();
        identities.insert("acme".into(), oidc("https://old.example.com", None));
        let mut providers: IndexMap<String, Provider> = IndexMap::new();
        providers.insert("acme-ai".into(), Provider { identity: Some("acme".into()), ..Provider::default() });
        providers.insert("plain".into(), Provider::default());
        let mut later: IndexMap<String, Identity> = IndexMap::new();
        later.insert("acme".into(), oidc("https://acme.example.com", None));
        vec![
            Entry::document(None, Info { providers: Some(providers), identities: Some(identities), ..Info::default() }),
            Entry::document(None, Info { identities: Some(later), ..Info::default() }),
        ]
    }

    fn jwt(exp_seconds: u64) -> String {
        format!("eyJhbGciOiJub25lIn0.{}.sig", pkce::base64url(json!({"exp": exp_seconds}).to_string().as_bytes()))
    }

    #[test]
    fn configured_last_document_wins_and_named_for_skips_integration_documents() {
        let configured = configured(&entries());
        assert_eq!(configured.get("acme").unwrap().oidc().issuer, "https://acme.example.com");
        assert_eq!(resolve_named(&entries(), "acme-ai", true).as_deref(), Some("acme"));
        assert_eq!(resolve_named(&entries(), "plain", true), None);
        // Flag off: no identity branch at all, whatever config names.
        assert_eq!(resolve_named(&entries(), "acme-ai", false), None);
    }

    #[test]
    fn referenced_bearer_and_fill_route_the_token_once() {
        let mut headers: IndexMap<String, String> = IndexMap::new();
        headers.insert("x-portkey-api-key".into(), "{identity:acme}".into());
        headers.insert("authorization".into(), "Bearer old".into());
        headers.insert("x-other".into(), "Bearer {identity:vault} / {identity:acme}".into());
        headers.insert("x-plain".into(), "unclosed {identity:acme".into());
        assert_eq!(referenced(&headers), HashSet::from(["acme".to_string(), "vault".to_string()]));

        // Fill replaces only the named identity (raw token); the other stays literal.
        let filled = fill(&headers, "acme", "tok-1");
        assert_eq!(filled["x-portkey-api-key"], "tok-1");
        assert_eq!(filled["x-other"], "Bearer {identity:vault} / tok-1");
        assert_eq!(filled["x-plain"], "unclosed {identity:acme");

        // Bearer routing (#69406's other half): any Authorization, any casing, is replaced once.
        let bearer_headers = bearer(&filled, "tok-1");
        let names: Vec<&str> = bearer_headers.keys().map(String::as_str).collect();
        assert_eq!(names.iter().filter(|n| n.eq_ignore_ascii_case("authorization")).count(), 1);
        assert_eq!(bearer_headers["Authorization"], "Bearer tok-1");
        // A referencing header is the carrier: callers fill it and skip `bearer` entirely, so no
        // Authorization is added next to it.
        assert!(!filled.contains_key("Authorization"));
    }

    #[test]
    fn needs_refresh_uses_the_30_second_ahead_window() {
        let now = 1_000_000;
        assert!(!needs_refresh(0, now), "opaque tokens without expiry are never due client-side");
        assert!(needs_refresh(now - 1, now), "already expired is due");
        assert!(needs_refresh(now + REFRESH_AHEAD_MS, now), "inside the ahead window is due");
        assert!(!needs_refresh(now + REFRESH_AHEAD_MS + 1, now));
    }

    /// A fake `oidc` method over the `identity:acme` storage: refresh either mints the next
    /// access token or returns the credential invalidated (M3.2's refused-renewal shape), without
    /// any network. Registered like `register_identity_sign_ins` registers the real flow.
    struct FakeMethod {
        refreshes: Arc<AtomicU64>,
        reject: Arc<AtomicBool>,
    }

    #[async_trait]
    impl OAuthMethod for FakeMethod {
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
            OAuthMethodInfo::new(METHOD_ID, "Sign in with Acme SSO")
        }
        async fn authorize(&self, _answer: oc_ai::credentials::form::FormAnswer, _scope: CancellationToken) -> FlowResult<AuthorizeResult> {
            unreachable!("the service never authorizes")
        }
        fn can_refresh(&self) -> bool {
            true
        }
        async fn refresh(&self, value: OAuthValue) -> FlowResult<OAuthValue> {
            let n = self.refreshes.fetch_add(1, Ordering::SeqCst) + 1;
            if self.reject.load(Ordering::SeqCst) {
                return Ok(oc_ai::credentials::flows::identity::invalidated(value));
            }
            Ok(OAuthValue { access: format!("access-refreshed-{n}"), expires: now_ms() + 3_600_000, ..value })
        }
    }

    struct Fixture {
        service: IdentityService,
        store: Arc<MemoryCredentialStore>,
        refreshes: Arc<AtomicU64>,
        reject: Arc<AtomicBool>,
    }

    /// One saved `identity:acme` credential under the service of `entries()`; `expires` and the
    /// metadata issuer/client/id-token are the test's.
    async fn fixture(expires: u64, issuer: &str, client_id: &str, id_token: Option<String>) -> Fixture {
        fixture_with(&entries(), expires, issuer, client_id, id_token).await
    }

    async fn fixture_with(entries: &[Entry], expires: u64, issuer: &str, client_id: &str, id_token: Option<String>) -> Fixture {
        let store = MemoryCredentialStore::shared();
        let mut metadata = Metadata::new();
        metadata.insert("issuer".into(), json!(issuer));
        metadata.insert("client_id".into(), json!(client_id));
        if let Some(id_token) = &id_token {
            metadata.insert("idToken".into(), json!(id_token));
        }
        let value = CredentialValue::Oauth {
            method_id: METHOD_ID.into(),
            refresh: "refresh-1".into(),
            access: "access-1".into(),
            expires,
            metadata: Some(metadata),
        };
        store.create(CreateCredential::new("identity:acme", value)).await.unwrap();
        let integrations = Integrations::with(store.clone(), map_env([] as [(&str, &str); 0]), oc_ai::credentials::system_clock());
        let refreshes = Arc::new(AtomicU64::new(0));
        let reject = Arc::new(AtomicBool::new(false));
        integrations.register_oauth_first(Arc::new(FakeMethod { refreshes: refreshes.clone(), reject: reject.clone() }));
        Fixture { service: IdentityService::for_entries(integrations, entries), store, refreshes, reject }
    }

    fn id_token_entries() -> Vec<Entry> {
        let mut entries = entries();
        if let Entry::Document { info, .. } = &mut entries[1] {
            let identities = info.identities.as_mut().unwrap();
            *identities.get_mut("acme").unwrap() = oidc("https://acme.example.com", Some("id"));
        }
        entries
    }

    /// Access vs ID token selection, and the ID token's own expiry rule.
    #[tokio::test]
    async fn token_selects_access_by_default_and_id_when_configured() {
        let future = now_ms() + 3_600_000;
        let id_token = jwt(now_ms() / 1000 + 3600);
        let fx = fixture(future, "https://acme.example.com", "client-1", Some(id_token.clone())).await;
        assert_eq!(fx.service.token("acme").await.unwrap(), "access-1");
        assert_eq!(fx.refreshes.load(Ordering::SeqCst), 0, "a fresh token is not renewed");

        let expired_id = jwt(now_ms() / 1000 - 3600);
        let fx = fixture_with(&id_token_entries(), future, "https://acme.example.com", "client-1", Some(expired_id)).await;
        assert_eq!(fx.service.token("acme").await.unwrap_err().to_string(), "The ID token expired. Sign in to Acme SSO in /connect.");

        let fx = fixture_with(&id_token_entries(), future, "https://acme.example.com", "client-1", Some(id_token.clone())).await;
        assert_eq!(fx.service.token("acme").await.unwrap(), id_token);

        let fx = fixture_with(&id_token_entries(), future, "https://acme.example.com", "client-1", None).await;
        assert_eq!(
            fx.service.token("acme").await.unwrap_err().to_string(),
            "The identity provider returned no ID token. Sign in to Acme SSO in /connect."
        );
    }

    /// A credential from another issuer/client definition is never sent and never refreshed
    /// (zero refresh calls = no network), and a missing credential is the named sign-in error.
    #[tokio::test]
    async fn token_rejects_foreign_credentials_and_missing_sign_ins() {
        for (issuer, client) in [("https://other.example.com", "client-1"), ("https://acme.example.com", "client-2")] {
            let fx = fixture(1, issuer, client, None).await;
            let error = fx.service.token("acme").await.unwrap_err();
            assert_eq!(error.tag(), "Identity.SignInRequired");
            assert_eq!(error.to_string(), "The saved sign-in is for a different identity provider. Sign in to Acme SSO in /connect.");
            assert_eq!(fx.refreshes.load(Ordering::SeqCst), 0, "a foreign refresh token is never used");
        }

        let integrations = Integrations::new(Arc::new(MemoryCredentialStore::default()));
        let service = IdentityService::for_entries(integrations, &entries());
        assert_eq!(service.token("acme").await.unwrap_err().to_string(), "Sign in to Acme SSO in /connect.");
        assert_eq!(
            service.token("nope").await.unwrap_err().to_string(),
            "Identity \"nope\" isn't defined. Add it to \"identities\" in your config."
        );
    }

    /// Refresh-ahead: a token inside the window (the long-session case: `exp` in the past) is
    /// renewed under the refresh lock and the store keeps the new token; a refused renewal
    /// invalidates in place, errors by name, and is never retried.
    #[tokio::test]
    async fn token_renews_within_the_ahead_window_and_rejected_stays_rejected() {
        let fx = fixture(now_ms() + 10_000, "https://acme.example.com", "client-1", None).await;
        assert_eq!(fx.service.token("acme").await.unwrap(), "access-refreshed-1");
        assert_eq!(fx.refreshes.load(Ordering::SeqCst), 1);
        let stored = fx.store.list("identity:acme").await.unwrap();
        assert_eq!(stored[0].value.as_oauth().unwrap().access, "access-refreshed-1");
        // The renewed token is fresh now: no second refresh.
        assert_eq!(fx.service.token("acme").await.unwrap(), "access-refreshed-1");
        assert_eq!(fx.refreshes.load(Ordering::SeqCst), 1);

        let fx = fixture(1, "https://acme.example.com", "client-1", None).await;
        fx.reject.store(true, Ordering::SeqCst);
        let error = fx.service.token("acme").await.unwrap_err();
        assert_eq!(error.to_string(), "The sign-in expired. Sign in to Acme SSO in /connect.");
        let stored = fx.store.list("identity:acme").await.unwrap();
        let oauth = stored[0].value.as_oauth().unwrap();
        assert!(is_rejected(&oauth) && oauth.access.is_empty() && oauth.expires == 0, "invalidated in place");
        // Not retried: the IdP is not called again for a rejected sign-in.
        assert_eq!(fx.service.token("acme").await.unwrap_err().to_string(), error.to_string());
        assert_eq!(fx.refreshes.load(Ordering::SeqCst), 1);
    }

    /// `headers()`: fills only the named identity, leaves the rest literal, needs no credential
    /// when nothing is named, and fails by name on an undefined named identity.
    #[tokio::test]
    async fn headers_fill_only_the_named_identity() {
        let fx = fixture(now_ms() + 3_600_000, "https://acme.example.com", "client-1", None).await;
        let mut headers: IndexMap<String, String> = IndexMap::new();
        headers.insert("x-api-key".into(), "{identity:acme}".into());
        headers.insert("x-other".into(), "{identity:vault}".into());
        let filled = fx.service.headers(&headers, Some("acme")).await.unwrap();
        assert_eq!(filled["x-api-key"], "access-1");
        assert_eq!(filled["x-other"], "{identity:vault}", "another identity's placeholder is never filled here");

        let empty = IdentityService::for_entries(Integrations::new(Arc::new(MemoryCredentialStore::default())), &entries());
        assert_eq!(empty.headers(&headers, None).await.unwrap(), headers, "unnamed: literal, no credential read");
        assert_eq!(
            empty.headers(&headers, Some("nope")).await.unwrap_err().to_string(),
            "Identity \"nope\" isn't defined. Add it to \"identities\" in your config."
        );
    }
}
