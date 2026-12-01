//! The push routes (2.4.3 `server/test/push-routes.test.ts`), and the server's watcher end to end. The relay is a
//! local mock: nothing reaches a real relay.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use oc_core::push::crypto::{self, PhoneKey};
use oc_core::push::sender::Relay;
use parking_lot::Mutex;
use serde_json::{Value, json};

const ID: &str = "12345678-1234-1234-1234-123456789abc";
const RELAY: &str = "https://opencode-notify-relay.anomalyco.workers.dev";

#[derive(Default)]
struct Mock {
    posts: Mutex<Vec<(String, Value)>>,
}

#[async_trait::async_trait]
impl Relay for Mock {
    async fn post(&self, url: &str, body: &Value) -> Option<u16> {
        self.posts.lock().push((url.to_string(), body.clone()));
        Some(202)
    }
}

fn harness_with_mock() -> (Harness, Arc<Mock>) {
    let h = harness();
    let mock = Arc::new(Mock::default());
    h.engine.push.sender.set_relay(mock.clone());
    (h, mock)
}

/// A later app may send keys this server doesn't know, such as the format versions it reads.
fn register(public_key: &str, callback_url: Option<&str>) -> Value {
    json!({
        "callbackURL": callback_url.map(String::from).unwrap_or_else(|| format!("{RELAY}/v2/notify/sealed")),
        "expiresAt": oc_schema::id::now_ms() + 86_400_000,
        "publicKey": public_key,
        "platform": "android",
        "name": "Pixel",
        "formats": [1],
    })
}

fn phone_key() -> String {
    PhoneKey::generate().public
}

fn api(r: &Res) -> (u16, Value) {
    (r.status.as_u16(), if r.body.is_empty() { Value::Null } else { r.json() })
}

#[tokio::test]
async fn registers_lists_and_removes_a_phone() {
    let (h, mock) = harness_with_mock();
    let device = format!("/api/experimental/push/device/{ID}");
    let registered = h.req("PUT", &device, Some(register(&phone_key(), None))).await;
    assert_eq!(registered.status, 200);
    let server_key = registered.json()["data"]["publicKey"].as_str().unwrap().to_string();
    use base64::Engine as _;
    assert_eq!(base64::engine::general_purpose::STANDARD.decode(&server_key).unwrap().len(), 65);

    let listed = h.get("/api/experimental/push").await;
    let body = listed.json();
    assert_eq!(body["data"]["devices"].as_array().unwrap().iter().map(|d| d["id"].clone()).collect::<Vec<_>>(), [json!(ID)]);
    assert!(!body.to_string().contains("/v2/notify"));
    assert!(!body.to_string().contains(&server_key));

    let bad_url = h.req("PUT", &device, Some(register(&phone_key(), Some("https://relay.example.com/v2/notify/sealed")))).await;
    assert_eq!(
        api(&bad_url),
        (400, json!({"_tag": "InvalidRequestError", "message": "callbackURL must be a /v2/notify/ URL on a notification relay"}))
    );
    let bad_key = h.req("PUT", &device, Some(register("BAAA", None))).await;
    assert_eq!(
        api(&bad_key),
        (400, json!({"_tag": "InvalidRequestError", "message": "publicKey must be a base64 uncompressed P-256 public key"}))
    );
    let bad_id = h.req("PUT", "/api/experimental/push/device/NOT-A-UUID", Some(register(&phone_key(), None))).await;
    assert_eq!(bad_id.status, 400);
    assert_eq!(bad_id.json()["_tag"], "InvalidRequestError");

    assert_eq!(h.req("DELETE", &device, None).await.status, 204);
    assert_eq!(h.req("DELETE", &device, None).await.status, 204);
    assert_eq!(h.get("/api/experimental/push").await.json()["data"]["devices"], json!([]));
    assert!(mock.posts.lock().is_empty());
}

#[tokio::test]
async fn updates_phones_and_sets_session_bells() {
    let (h, mock) = harness_with_mock();
    let device = format!("/api/experimental/push/device/{ID}");
    let until = oc_schema::id::now_ms() + 3_600_000;

    let unknown = h.req("PATCH", &device, Some(json!({"paused": true}))).await;
    assert_eq!(
        api(&unknown),
        (404, json!({"_tag": "PushDeviceNotFoundError", "deviceID": ID, "message": format!("No phone registered with ID {ID}.")}))
    );
    assert_eq!(h.req("PUT", &format!("{device}/session/ses_push"), Some(json!({"level": "none"}))).await.status, 404);
    assert_eq!(h.req("DELETE", &format!("{device}/session/ses_push"), None).await.status, 404);

    h.req("PUT", &device, Some(register(&phone_key(), None))).await;
    let paused = h.req("PATCH", &device, Some(json!({"paused": true}))).await.json();
    assert_eq!(paused["data"]["paused"], true);
    assert_eq!(paused["data"]["settings"], json!({"default": "all"}));
    let quieter = h.req("PATCH", &device, Some(json!({"settings": {"default": "attention"}}))).await.json();
    assert_eq!(quieter["data"]["paused"], true);
    assert_eq!(quieter["data"]["settings"], json!({"default": "attention"}));
    let bell = h.req("PUT", &format!("{device}/session/ses_push"), Some(json!({"level": "attention", "until": until}))).await;
    assert_eq!(bell.json()["data"], json!({"level": "attention", "until": until}));
    let shared = h.req("PUT", "/api/experimental/push/session/ses_push", Some(json!({"level": "none"}))).await;
    assert_eq!(shared.json()["data"], json!({"level": "none"}));
    let all = h.req("PUT", "/api/experimental/push/settings", Some(json!({"paused": true, "until": until}))).await;
    assert_eq!(all.json()["data"], json!({"paused": true, "until": until}));

    let listed = h.get("/api/experimental/push").await.json()["data"].clone();
    assert_eq!(listed["settings"], json!({"paused": true, "until": until}));
    assert_eq!(listed["sessions"], json!({"ses_push": {"level": "none"}}));
    assert_eq!(listed["devices"][0]["paused"], true);
    assert_eq!(listed["devices"][0]["settings"], json!({"default": "attention"}));
    assert_eq!(listed["devices"][0]["sessions"], json!({"ses_push": {"level": "attention", "until": until}}));

    let bad_level = h.req("PUT", "/api/experimental/push/session/ses_push", Some(json!({"level": "loud"}))).await;
    assert_eq!(bad_level.status, 400);
    let past = h.req("PUT", "/api/experimental/push/session/ses_push", Some(json!({"level": "none", "until": 1_000}))).await;
    assert_eq!(api(&past), (400, json!({"_tag": "InvalidRequestError", "message": "until must be in the future"})));
    let past_pause = h.req("PUT", "/api/experimental/push/settings", Some(json!({"paused": true, "until": 1_000}))).await;
    assert_eq!(api(&past_pause), (400, json!({"_tag": "InvalidRequestError", "message": "until must be in the future"})));

    let parent = h.post("/api/session", json!({"title": "Parent"})).await.json()["data"]["id"].as_str().unwrap().to_string();
    let child = h.post("/api/session", json!({"parentID": parent, "title": "Child"})).await.json()["data"]["id"].as_str().unwrap().to_string();
    let subagent = Some(json!({"level": "none"}));
    let refused = h.req("PUT", &format!("{device}/session/{child}"), subagent.clone()).await;
    assert_eq!(
        api(&refused),
        (400, json!({"_tag": "InvalidRequestError", "message": "Set the bell on the top-level session, not on a subagent"}))
    );
    assert_eq!(h.req("PUT", &format!("/api/experimental/push/session/{child}"), subagent.clone()).await.status, 400);
    assert_eq!(h.req("PUT", &format!("/api/experimental/push/session/{parent}"), subagent.clone()).await.status, 200);
    assert_eq!(h.req("DELETE", &format!("/api/experimental/push/session/{parent}"), None).await.status, 204);

    assert_eq!(h.req("DELETE", &format!("{device}/session/ses_push"), None).await.status, 204);
    assert_eq!(h.req("DELETE", "/api/experimental/push/session/ses_push", None).await.status, 204);
    let cleared = h.get("/api/experimental/push").await.json()["data"].clone();
    assert_eq!(cleared["sessions"], json!({}));
    assert_eq!(cleared["devices"][0]["sessions"], json!({}));
    assert!(mock.posts.lock().is_empty());
}

#[tokio::test]
async fn announces_every_change_on_the_event_stream() {
    let (h, _mock) = harness_with_mock();
    let mut rx = h.app.bus.subscribe();
    let device = format!("/api/experimental/push/device/{ID}");
    h.req("PUT", &device, Some(register(&phone_key(), None))).await;
    h.req("PUT", "/api/experimental/push/settings", Some(json!({"paused": false}))).await;
    // Removing a phone that is not there changes nothing.
    h.req("DELETE", &device, None).await;
    h.req("DELETE", &device, None).await;
    let mut seen = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if event.kind == "experimental.push.updated" {
            seen.push((event.data.clone(), event.location.clone()));
        }
    }
    assert_eq!(seen, vec![(json!({}), None); 3]);
}

/// The server starts the watcher: a permission asked in a session goes to a registered phone, sealed for it.
#[tokio::test]
async fn sends_a_permission_request_to_a_registered_phone() {
    let (h, mock) = harness_with_mock();
    let session = h.post("/api/session", json!({"title": "Fix the login bug"})).await.json()["data"]["id"].as_str().unwrap().to_string();
    let key = PhoneKey::generate();
    let public = key.public.clone();
    let registered = h.req("PUT", &format!("/api/experimental/push/device/{ID}"), Some(register(&public, None))).await;
    let secret = key.secret(registered.json()["data"]["publicKey"].as_str().unwrap(), ID).unwrap();

    h.app.bus.publish("permission.asked", json!({"id": "per_1", "sessionID": session, "action": "bash", "resources": ["git push"]}), None);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while mock.posts.lock().is_empty() {
        assert!(tokio::time::Instant::now() < deadline, "no post reached the relay");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let (url, body) = mock.posts.lock()[0].clone();
    assert_eq!(url, format!("{RELAY}/v2/notify/sealed"));
    let opened: Value = serde_json::from_str(&crypto::open(&secret, ID, body["box"].as_str().unwrap()).unwrap()).unwrap();
    assert_eq!(opened["type"], "permission");
    assert_eq!(opened["title"], "Fix the login bug");
    assert_eq!(opened["data"]["requestID"], "per_1");
}
