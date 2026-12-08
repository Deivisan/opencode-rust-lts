//! opencode 2.4.6 (#68919): the `experimental.server.pair` managed policy turning remote access off, read
//! once at boot from the base configuration (`RemoteAccess.make`, `remote-access.test.ts` case 3).

mod common;

use common::*;
use serde_json::json;

#[tokio::test]
async fn remote_access_denial_comes_from_the_base_configuration() {
    let denied = harness();
    std::fs::write(
        denied.app.global.config.join("opencode.json"),
        json!({ "policies": [{ "action": "experimental.server.pair", "resource": "*", "effect": "deny" }] }).to_string(),
    )
    .unwrap();
    assert_eq!(
        denied.engine.remote_access_denied().await.unwrap().as_deref(),
        Some("Blocked by configuration policy: remote access is turned off")
    );

    let allowed = harness();
    assert_eq!(allowed.engine.remote_access_denied().await.unwrap(), None);
}
