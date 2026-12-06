//! Identity and join strings (2.4.5 `core/test/machine-join.test.ts`).

use oc_machine::identity::{self, Identity};
use oc_machine::join::{self, InviteReach, Join};
use serde_json::{Value, json};

#[test]
fn join_strings_round_trip_and_refuse_what_the_worker_would() {
    let value = Join { home: [1; 32], secret: [2; 32], expires: 123, reach: vec![InviteReach::Url("http://a".into()), InviteReach::Iroh] };
    let text = join::encode(&value);
    assert!(text.starts_with("ocjoin_"));
    assert_eq!(join::decode(&text), Some(value.clone()));
    assert_eq!(join::decode(&text.replacen("ocjoin_", "ocjoim_", 1)), None);
    assert_eq!(join::decode(&format!("{text}{}", "A".repeat(4097))), None);
    assert_eq!(join::encoded_length(&value.reach, 123), text.len());
    use base64::Engine;
    let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let wire = |v: Value| format!("ocjoin_{}", b64.encode(v.to_string()));
    let key = b64.encode([1u8; 32]);
    assert!(join::decode(&wire(json!({ "v": 2, "home": key, "secret": key, "expires": 1, "reach": [] }))).is_none());
    assert!(join::decode(&wire(json!({ "v": 1, "home": b64.encode([1u8; 31]), "secret": key, "expires": 1, "reach": [] }))).is_none());
    assert!(join::decode(&wire(json!({ "v": 1, "home": key, "secret": key, "expires": -1, "reach": [] }))).is_none());
    let kept = join::decode(&wire(json!({ "v": 1, "home": key, "secret": key, "expires": 1, "reach": [{ "type": "carrier-pigeon" }, { "type": "url", "url": "http://b" }] }))).unwrap();
    assert_eq!(kept.reach, vec![InviteReach::Url("http://b".into())]);
}

#[test]
fn the_home_key_is_made_once_kept_and_refused_when_others_can_read_it() {
    let dir = tempfile::tempdir().unwrap();
    let first = Identity::new(dir.path()).public_key().unwrap();
    assert_eq!(Identity::new(dir.path()).public_key().unwrap(), first);
    let file = dir.path().join("machine").join("home-key");
    let signature = Identity::new(dir.path()).sign(b"hi").unwrap();
    assert!(identity::verify(&first, b"hi", &signature));
    assert!(!identity::verify(&first[..31], b"hi", &signature));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        let error = Identity::new(dir.path()).public_key().unwrap_err().to_string();
        assert!(error.contains("its mode 644 lets other users read it"), "{error}");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    std::fs::write(&file, [1u8; 5]).unwrap();
    let error = Identity::new(dir.path()).public_key().unwrap_err().to_string();
    assert!(error.contains("expected a 32-byte key, found 5 bytes") && error.ends_with("so it is never replaced."), "{error}");
}
