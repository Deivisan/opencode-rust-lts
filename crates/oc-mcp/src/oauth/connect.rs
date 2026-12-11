//! The bearer tokens a connection sends (`connectProvider`, `core/src/mcp/oauth.ts`): the SDK's `AuthProvider`
//! with `token()` and `onUnauthorized`.
//!
//! It reads and refreshes only the credential row the caller selected, and one made without a credential stays
//! anonymous. A connection never starts a login, so a token the server refuses and that cannot be refreshed ends in
//! needs_auth. A server that names an `identity` instead asks the injected [`IdentityTokens`] source for a
//! token on every request (M3.4) and never reads a credential row of its own.

use std::sync::Arc;

use futures::FutureExt;
use futures::future::BoxFuture;
use parking_lot::Mutex;
use reqwest::header::HeaderMap;
use serde_json::Value;
use url::Url;

use super::discovery::parse_www_authenticate;
use super::fetch::Fetcher;
use super::refresh::{self, REFRESH_AHEAD_MS, RefreshError};
use super::{McpCredentialStore, StoredCredential, discovery_from_credential, now_ms};
use crate::config::RemoteConfig;
use crate::error::McpError;

/// Where a connection that names an `identity` gets its token (`McpOAuth.identityProvider` upstream,
/// injected by core because `oc-mcp` cannot depend on `oc-core`'s identity service).
///
/// `token` is asked on **every** request, so a renewed token enters without a reconnect. Its `Err`
/// is the source's message: core's adapter surfaces `Identity.SignInRequired` as
/// `Sign in to <name> in /connect.`, and that canonical suffix is how [`ConnectAuth`] tells
/// needs-auth apart from a plain failure (upstream: `SignInRequired` ends in `needs_auth`, any other
/// identity error — an undefined identity, a token failure — fails the attempt instead). `name`
/// is the identity's display name for those messages, `None` when the source does not know the id
/// (the id itself is then named).
pub trait IdentityTokens: Send + Sync + 'static {
    fn token<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<String, String>>;
    fn name(&self, id: &str) -> Option<String>;
}

/// A connection's `AuthProvider`.
pub struct ConnectAuth {
    kind: ConnectKind,
}

enum ConnectKind {
    /// No token, and a 401 ends in `UnauthorizedError`.
    Anonymous,
    /// The server's own OAuth credential (`connectProvider`).
    Credentialed(Credentialed),
    /// A named identity's token instead of the server's own OAuth (`identityProvider`, M3.4).
    Identity(IdentityAuth),
}

struct IdentityAuth {
    server: String,
    id: String,
    source: Arc<dyn IdentityTokens>,
}

impl IdentityAuth {
    fn display_name(&self) -> String {
        self.source.name(&self.id).filter(|name| !name.is_empty()).unwrap_or_else(|| self.id.clone())
    }

    /// `Sign in to <name> in /connect.` for this identity.
    fn sign_in_message(&self) -> String {
        format!("Sign in to {} in /connect.", self.display_name())
    }
}

/// Whether a source error message is an `Identity.SignInRequired` (`Sign in to ... in /connect.`,
/// optionally reason-prefixed — the adapter's `IdentityError` display). The trait boundary carries
/// only the message, so this suffix is the tag upstream's `_tag` carried.
fn is_sign_in_required(message: &str) -> bool {
    message.contains(" in /connect.")
}

struct Credentialed {
    config: RemoteConfig,
    credentials: Arc<dyn McpCredentialStore>,
    id: String,
    fetch: Fetcher,
    // The token last sent. A 401 refreshes only while the row still holds it: another connection or process may
    // have refreshed it already.
    presented: Mutex<Option<String>>,
    // A refresh token rejected ahead of expiry is not sent again until a 401 decides.
    spent: Mutex<Option<String>>,
}

fn is_oauth(value: &Value) -> bool {
    value.get("type").and_then(Value::as_str) == Some("oauth")
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

/// `connectProvider`: the provider for the credential the caller selected, or an anonymous one. `fetch` is the
/// server's logged fetch for the OAuth requests a refresh makes.
pub fn connect_provider(
    config: &RemoteConfig,
    credential: Option<StoredCredential>,
    credentials: Option<&Arc<dyn McpCredentialStore>>,
    fetch: Fetcher,
) -> ConnectAuth {
    let selected = credential.filter(|c| is_oauth(&c.value)).zip(credentials.cloned());
    ConnectAuth {
        kind: selected.map_or(ConnectKind::Anonymous, |(found, credentials)| {
            ConnectKind::Credentialed(Credentialed {
                config: config.clone(),
                credentials,
                id: found.id,
                fetch: fetch.failing_server_errors(),
                presented: Mutex::new(None),
                spent: Mutex::new(None),
            })
        }),
    }
}

/// `identityProvider`: the provider for a server that names `identity_id` instead of signing in to
/// the server itself. Every request asks `source` for the identity's current token; without one the
/// transport fails before sending anything, so the server ends in `needs_auth` (sign-in required)
/// or `failed` (any other source error) with the identity's message. `server` is the server's name,
/// for the refused-token message.
pub fn identity_provider(server: &str, identity_id: &str, source: Arc<dyn IdentityTokens>) -> ConnectAuth {
    ConnectAuth {
        kind: ConnectKind::Identity(IdentityAuth { server: server.to_string(), id: identity_id.to_string(), source }),
    }
}

impl ConnectAuth {
    /// A provider without a credential: no token, and a 401 ends in `UnauthorizedError`.
    pub fn anonymous() -> Self {
        Self { kind: ConnectKind::Anonymous }
    }

    /// Whether the provider has `onUnauthorized` (one made with an OAuth credential, or with an
    /// identity, does).
    pub fn handles_unauthorized(&self) -> bool {
        matches!(self.kind, ConnectKind::Credentialed(_) | ConnectKind::Identity(_))
    }

    /// `token()`: the stored access token. Refreshing ahead needs the discovery the login saved: a token that expires
    /// within 30 seconds is refreshed first, and if that fails the current token goes out and a 401 decides. Only a
    /// refresh after a 401 signs out: one ahead of expiry that is rejected keeps the credential, and its refresh
    /// token is not tried ahead again.
    pub async fn token(&self) -> Result<Option<String>, McpError> {
        match &self.kind {
            ConnectKind::Anonymous => return Ok(None),
            // `identityProvider.token`: ask the source for the current token on every request. A
            // sign-in-required error refuses before anything is sent (the transport builds headers,
            // hence calls this, before fetching), ending in needs_auth; any other error fails the
            // attempt. An empty token is fail-closed as sign-in required: never send a bearerless
            // request to a server that names an identity.
            ConnectKind::Identity(identity) => {
                return match identity.source.token(&identity.id).await {
                    Ok(token) if !token.is_empty() => Ok(Some(token)),
                    Ok(_) => Err(McpError::Unauthorized(identity.sign_in_message())),
                    Err(message) if is_sign_in_required(&message) => Err(McpError::Unauthorized(message)),
                    Err(message) if message.is_empty() => Err(McpError::Unauthorized(identity.sign_in_message())),
                    Err(message) => Err(McpError::other(message)),
                };
            }
            ConnectKind::Credentialed(_) => {}
        }
        let ConnectKind::Credentialed(credential) = &self.kind else { unreachable!() };
        let current = credential.read().await?;
        let spent = credential.spent.lock().clone();
        let ahead = current.as_ref().is_some_and(|current| {
            let token = text(current, "refresh");
            !token.is_empty()
                && spent.as_deref() != Some(token)
                && discovery_from_credential(current).is_some()
                && refresh::expiring(current, now_ms(), REFRESH_AHEAD_MS)
        });
        let value = if ahead {
            let stale = |current: &Value| refresh::expiring(current, now_ms(), REFRESH_AHEAD_MS);
            match credential.refresh(stale, None, false).await {
                Ok(value) => value,
                Err(error) => {
                    if matches!(error, RefreshError::Rejected(_)) {
                        *credential.spent.lock() = current.as_ref().map(|c| text(c, "refresh").to_string());
                    }
                    current
                }
            }
        } else {
            current
        };
        let token = value.map(|v| text(&v, "access").to_string());
        *credential.presented.lock() = token.clone();
        Ok(token.filter(|t| !t.is_empty()))
    }

    /// `onUnauthorized`: refreshes while the row still holds the rejected token. A rejected refresh (the credential is
    /// removed then), an issuer mismatch, a missing refresh token or a signed-out credential refuse with
    /// `UnauthorizedError` (needs_auth); anything else fails this attempt with `temporarily_unavailable` and keeps the
    /// credential for the next one.
    pub async fn on_unauthorized(&self, headers: &HeaderMap) -> Result<(), McpError> {
        // `identityProvider.onUnauthorized`: there is nothing to refresh here — the identity service
        // owns renewal — so a refused token ends in needs_auth naming the identity.
        if let ConnectKind::Identity(identity) = &self.kind {
            let name = identity.display_name();
            return Err(McpError::Unauthorized(format!(
                "MCP server \"{}\" refused the {name} token. Sign in to {name} again in /connect.",
                identity.server
            )));
        }
        let ConnectKind::Credentialed(credential) = &self.kind else {
            return Err(McpError::Unauthorized("Unauthorized".into()));
        };
        let refused =
            || McpError::Unauthorized(format!("MCP server \"{}\" requires user authorization", credential.config.url));
        let rejected = credential.presented.lock().clone();
        let current = credential.read().await?;
        if current.as_ref().is_none_or(|c| text(c, "refresh").is_empty()) {
            return Err(refused());
        }
        let resource_metadata_url = parse_www_authenticate(headers).resource_metadata_url;
        let stale = move |current: &Value| Some(text(current, "access")) == rejected.as_deref();
        match credential.refresh(stale, resource_metadata_url, true).await {
            Ok(Some(_)) => Ok(()),
            Ok(None) | Err(RefreshError::Rejected(_)) | Err(RefreshError::IssuerChanged(_)) => Err(refused()),
            Err(RefreshError::Defect(message)) => Err(McpError::other(message)),
            // Not a lost login: keep the credential and fail this attempt so the next one tries again.
            Err(error) => Err(McpError::OAuth {
                code: "temporarily_unavailable".into(),
                message: format!("Could not refresh the OAuth token: {}", error.reason()),
            }),
        }
    }
}

impl Credentialed {
    async fn read(&self) -> Result<Option<Value>, McpError> {
        let row = self.credentials.get(&self.id).await.map_err(|e| McpError::other(e.to_string()))?;
        Ok(row.map(|r| r.value).filter(is_oauth))
    }

    /// `credentials.refresh(id, {stale, refresh: exchange})`; with `sign_out`, a rejected refresh removes the credential
    /// under the lock.
    async fn refresh<S>(&self, stale: S, resource_metadata_url: Option<Url>, sign_out: bool) -> Result<Option<Value>, RefreshError>
    where
        S: FnOnce(&Value) -> bool + Send + 'static,
    {
        let (config, fetch, credentials, id) =
            (self.config.clone(), self.fetch.clone(), self.credentials.clone(), self.id.clone());
        refresh::refresh_credential(self.credentials.clone(), &self.id, stale, move |current| {
            async move {
                let result = refresh::exchange(&config, &fetch, &current, resource_metadata_url.as_ref()).await;
                if sign_out && let Err(RefreshError::Rejected(reason)) = &result {
                    tracing::warn!(credentialID = %id, reason = %reason, "mcp oauth credential invalidated");
                    credentials.remove(&id).await.map_err(|e| RefreshError::Defect(e.to_string()))?;
                }
                result
            }
            .boxed()
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scripted identity token source (M3.4): one fixed answer, one display name.
    struct FakeSource {
        result: Result<String, String>,
        display: Option<String>,
    }

    impl IdentityTokens for FakeSource {
        fn token<'a>(&'a self, _id: &'a str) -> BoxFuture<'a, Result<String, String>> {
            Box::pin(async move { self.result.clone() })
        }

        fn name(&self, _id: &str) -> Option<String> {
            self.display.clone()
        }
    }

    fn provider(result: Result<String, String>) -> ConnectAuth {
        identity_provider(
            "jira",
            "acme",
            Arc::new(FakeSource { result, display: Some("Acme SSO".into()) }),
        )
    }

    #[tokio::test]
    async fn identity_token_is_asked_on_every_request() {
        let auth = provider(Ok("t1".into()));
        assert!(auth.handles_unauthorized());
        assert_eq!(auth.token().await.unwrap().as_deref(), Some("t1"));
        assert_eq!(auth.token().await.unwrap().as_deref(), Some("t1"));
    }

    /// No sign-in: the canonical message refuses with `Unauthorized` (needs_auth upstream of the
    /// transport), before any request is built.
    #[tokio::test]
    async fn identity_sign_in_required_refuses_as_needs_auth() {
        let auth = provider(Err("Sign in to Acme SSO in /connect.".into()));
        match auth.token().await {
            Err(McpError::Unauthorized(message)) => assert_eq!(message, "Sign in to Acme SSO in /connect."),
            other => panic!("{other:?}"),
        }
        // A reason-prefixed sign-in message (a rejected/mismatched credential) is the same tag.
        let auth = provider(Err("The sign-in expired. Sign in to Acme SSO in /connect.".into()));
        assert!(matches!(auth.token().await, Err(McpError::Unauthorized(_))));
    }

    /// Any other source error (an undefined identity upstream) fails the attempt instead of
    /// ending in needs_auth; an empty message still names the sign-in, fail-closed.
    #[tokio::test]
    async fn identity_other_errors_fail_and_empty_is_sign_in_required() {
        let auth = provider(Err("Identity \"nope\" isn't defined.".into()));
        assert!(matches!(auth.token().await, Err(McpError::Other(_))));
        let auth = provider(Err(String::new()));
        match auth.token().await {
            Err(McpError::Unauthorized(message)) => assert_eq!(message, "Sign in to Acme SSO in /connect."),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn identity_on_unauthorized_names_the_refused_token() {
        let auth = provider(Ok("t1".into()));
        match auth.on_unauthorized(&HeaderMap::new()).await {
            Err(McpError::Unauthorized(message)) => {
                assert_eq!(message, "MCP server \"jira\" refused the Acme SSO token. Sign in to Acme SSO again in /connect.")
            }
            other => panic!("{other:?}"),
        }
    }
}
