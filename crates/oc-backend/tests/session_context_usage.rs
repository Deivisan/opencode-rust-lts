//! Experimental session context usage/raw (2.4.6 #68429): `GET /api/experimental/session/{id}/context/usage`
//! and `.../context/raw` over a prompted session, plus the unknown-session 404.

mod common;

use common::*;
use serde_json::json;

#[tokio::test]
async fn context_usage_and_raw_reflect_the_active_epoch() {
    let h = harness();
    let id = h.session().await;
    let r = h.post(&format!("/api/session/{id}/prompt"), json!({"text": "hello context", "resume": false})).await;
    assert_eq!(r.status, 200, "{:?}", String::from_utf8_lossy(&r.body));
    h.promote(&id).await;

    let r = h.get(&format!("/api/experimental/session/{id}/context/usage")).await;
    assert_eq!(r.status, 200, "{:?}", String::from_utf8_lossy(&r.body));
    let usage = r.json()["data"].clone();
    assert_eq!(usage["sessionID"], id);
    assert!(usage["throughSeq"].as_i64().unwrap_or(0) >= 1, "{usage}");
    assert_eq!(usage["compacted"], false);
    assert_eq!(usage["compactionCount"], 0);
    // No runner in this harness: the plain estimated read, as upstream's unmounted fallback.
    assert_eq!(usage["prompt"]["source"], "estimated");
    assert!(usage["buckets"].as_array().is_some_and(|b| b.iter().any(|b| b["id"] == "chat")), "{usage}");
    assert!(usage["estimatedTotal"].as_i64().unwrap_or(0) > 0, "{usage}");

    let r = h.get(&format!("/api/experimental/session/{id}/context/raw?includePrompt=true")).await;
    assert_eq!(r.status, 200, "{:?}", String::from_utf8_lossy(&r.body));
    let raw = r.json()["data"].clone();
    let parts = raw["parts"].as_array().unwrap();
    assert!(parts.iter().any(|p| p["category"] == "chat" && p["title"] == "hello context"), "{parts:?}");
    // includePrompt embeds only system/tools text; message parts stay lazy.
    assert!(parts.iter().filter(|p| p["slot"] == "system").all(|p| p["text"].is_string()), "{parts:?}");
    assert!(parts.iter().filter(|p| p["slot"] == "messages").all(|p| p.get("text").is_none_or(|t| t.is_null())), "{parts:?}");
    let mut off = 0;
    for p in parts {
        assert_eq!(p["offsetTokens"].as_i64().unwrap(), off);
        off += p["tokens"].as_i64().unwrap();
    }

    let r = h.get(&format!("/api/experimental/session/{id}/context/raw")).await;
    assert_eq!(r.status, 200, "{:?}", String::from_utf8_lossy(&r.body));
    let parts = r.json()["data"]["parts"].as_array().unwrap().clone();
    assert!(parts.iter().all(|p| p.get("text").is_none_or(|t| t.is_null())), "{parts:?}");
}

#[tokio::test]
async fn context_usage_unknown_session_is_404() {
    let h = harness();
    for suffix in ["usage", "raw"] {
        let r = h.get(&format!("/api/experimental/session/ses_missing_archive/context/{suffix}")).await;
        assert_eq!(r.status, 404, "{suffix}: {:?}", String::from_utf8_lossy(&r.body));
    }
}
