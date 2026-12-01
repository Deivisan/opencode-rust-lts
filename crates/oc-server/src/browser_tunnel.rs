//! `GET /api/experimental/browser/tunnel` (`experimental.browser.tunnel`, 2.4.3 `handlers/experimental/browser-tunnel.ts`):
//! the binary WebSocket that carries a remote desktop browser's TCP streams. An upgrade has to carry a single-use
//! ticket in `x-opencode-browser-ticket`, and those are minted only through the browser RPC's `tunnel.ticket` with
//! `browser_stream_tunnel` on. A release build leaves that flag off, so no ticket ever exists and the route answers
//! every request with an empty 403 (or 400 when it is no upgrade), as 2.4.3 does.

use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};

use crate::app::App;
use crate::cors::is_allowed_request_origin;
use crate::router::Call;

pub(crate) const PATH: &str = "/api/experimental/browser/tunnel";
pub(crate) const TICKET_HEADER: &str = "x-opencode-browser-ticket";

/// `isWebSocketUpgrade` (`protocol/groups/machine.ts`): a GET with `upgrade: websocket` and an `upgrade` token in
/// `connection`.
pub(crate) fn is_websocket_upgrade(method: &Method, headers: &HeaderMap) -> bool {
    let header = |name: &str| headers.get(name).map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned());
    method == Method::GET
        && header("upgrade").is_some_and(|v| v.to_lowercase() == "websocket")
        && header("connection").unwrap_or_default().split(',').any(|t| t.trim().eq_ignore_ascii_case("upgrade"))
}

fn ticket(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(TICKET_HEADER).map(|v| String::from_utf8_lossy(v.as_bytes()).trim().to_string())?;
    (!value.is_empty()).then_some(value)
}

/// `hasBrowserTunnelUpgrade`: an upgrade to this path with a non-empty ticket header skips the server's credential
/// check (once the server is ready); the handler validates the ticket instead.
pub(crate) fn has_upgrade(path: &str, method: &Method, headers: &HeaderMap) -> bool {
    path == PATH && is_websocket_upgrade(method, headers) && ticket(headers).is_some()
}

/// The handler with no tickets issued: origin, upgrade, ticket placement, then the ticket lookup that always fails.
pub(crate) fn connect(app: &App, call: &Call) -> Response {
    if !is_allowed_request_origin(&call.headers, &app.cors) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if !is_websocket_upgrade(&call.method, &call.headers) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    // A ticket in the query, a missing ticket header, bad session, connection or protocol headers, and an unknown
    // ticket are all an empty 403; without `browser_stream_tunnel` no ticket is ever issued.
    StatusCode::FORBIDDEN.into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn upgrades_need_get_both_headers_and_a_ticket() {
        let mut headers = HeaderMap::new();
        headers.insert("upgrade", HeaderValue::from_static("WebSocket"));
        headers.insert("connection", HeaderValue::from_static("keep-alive, Upgrade"));
        assert!(is_websocket_upgrade(&Method::GET, &headers));
        assert!(!is_websocket_upgrade(&Method::POST, &headers));
        assert!(!has_upgrade(PATH, &Method::GET, &headers));
        headers.insert(TICKET_HEADER, HeaderValue::from_static("  "));
        assert!(!has_upgrade(PATH, &Method::GET, &headers));
        headers.insert(TICKET_HEADER, HeaderValue::from_static("t"));
        assert!(has_upgrade(PATH, &Method::GET, &headers));
        assert!(!has_upgrade("/api/experimental/browser/tunnel/", &Method::GET, &headers));
        headers.insert("connection", HeaderValue::from_static("keep-alive"));
        assert!(!has_upgrade(PATH, &Method::GET, &headers));
    }
}
