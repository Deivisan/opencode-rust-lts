//! `experimental.secret.*` (M4, upstream `server/src/handlers/env-secret.ts`): every
//! operation is forbidden while the location's `experimental.env_secrets` flag is off,
//! with the upstream message. Flag-on list/set/remove behavior is covered by the unit
//! tests in `oc-backend`'s `env_secret` module (the flag registry entry lands with M4a).

mod common;

use axum::http::StatusCode;
use serde_json::json;

#[tokio::test]
async fn secret_operations_are_forbidden_while_the_flag_is_off() {
    let h = common::harness();

    let listed = h.get("/api/experimental/secret").await;
    assert_eq!(listed.status, StatusCode::FORBIDDEN, "{}", listed.json());
    assert_eq!(listed.json()["message"], json!("Environment secrets are disabled; enable experimental.env_secrets."));

    let set = h
        .req("PUT", "/api/experimental/secret", Some(json!({ "name": "MY_KEY", "value": "s3cr3t", "scope": "global" })))
        .await;
    assert_eq!(set.status, StatusCode::FORBIDDEN, "{}", set.json());

    let removed = h.req("DELETE", "/api/experimental/secret?name=MY_KEY&scope=global", None).await;
    assert_eq!(removed.status, StatusCode::FORBIDDEN, "{}", removed.json());
}
