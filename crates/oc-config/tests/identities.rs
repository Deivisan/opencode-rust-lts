//! M3.1 (2.5.1, option B): `identities` is schema-only — an `oidc` identity round-trips through
//! normalize/decode/encode, a `command` identity is omitted with a named diagnostic (never run), and
//! `callback_port` is validated to 1..=65535. The wire conversion (`ConfigInfoEncoded.identities` via
//! the backend's generic `conv`) rides on this same JSON shape and is covered by the gate.

use oc_config::decode::Decode;
use oc_config::normalize::{DiagnosticKind, NormalizeResult, normalize, MSG_UNSUPPORTED_IDENTITY_COMMAND};
use oc_config::schema::{Entry, Identity, IdentityToken, Info, McpServer};
use serde_json::{Value, json};

fn normalized(input: Value) -> (Value, Vec<oc_config::normalize::Diagnostic>) {
    match normalize(&input) {
        NormalizeResult::Normalized { encoded, diagnostics } => (encoded, diagnostics),
        NormalizeResult::Rejected { .. } => panic!("expected normalized config"),
    }
}

fn oidc(extra: Value) -> Value {
    let mut base = json!({
        "type": "oidc",
        "name": "Acme SSO",
        "issuer": "https://acme.okta.example.com",
        "client_id": "0oa123",
    });
    base.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    base
}

#[test]
fn oidc_identity_provider_and_mcp_round_trip_through_normalize() {
    let (encoded, diagnostics) = normalized(json!({
        "identities": {
            "acme": oidc(json!({
                "client_secret": "s3cr3t",
                "scope": "openid profile offline_access ai.use",
                "token": "id",
                "callback_port": 8080,
                "redirect_uri": "http://127.0.0.1:8080/callback",
            })),
            "minimal": oidc(json!({})),
        },
        "providers": {
            "acme-ai": { "identity": "acme", "settings": { "baseURL": "https://gateway.example.com/v1" } },
        },
        "mcp": {
            "servers": {
                "jira": { "type": "remote", "url": "https://jira.example.com/mcp", "identity": "acme" },
            },
        },
        "experimental": { "identities": true },
    }));
    assert!(diagnostics.is_empty(), "{diagnostics:?}");

    // The encoded (canonical) document carries every field, in the wire shape `config.get` returns.
    let acme = &encoded["identities"]["acme"];
    assert_eq!(acme["type"], "oidc");
    assert_eq!(acme["name"], "Acme SSO");
    assert_eq!(acme["issuer"], "https://acme.okta.example.com");
    assert_eq!(acme["client_id"], "0oa123");
    assert_eq!(acme["client_secret"], "s3cr3t");
    assert_eq!(acme["scope"], "openid profile offline_access ai.use");
    assert_eq!(acme["token"], "id");
    assert_eq!(acme["callback_port"], 8080);
    assert_eq!(acme["redirect_uri"], "http://127.0.0.1:8080/callback");
    assert_eq!(encoded["providers"]["acme-ai"]["identity"], "acme");
    assert_eq!(encoded["mcp"]["servers"]["jira"]["identity"], "acme");
    assert_eq!(encoded["experimental"]["identities"], true);

    // The typed config decodes the same values back, and re-encodes identically.
    let info = Info::decode(&encoded).expect("normalized config decodes as Info");
    let identities = info.identities.as_ref().expect("identities present").clone();
    let acme = identities["acme"].oidc().clone();
    assert_eq!(acme.client_secret.as_deref(), Some("s3cr3t"));
    assert_eq!(acme.scope.as_deref(), Some("openid profile offline_access ai.use"));
    assert_eq!(acme.token, Some(IdentityToken::Id));
    assert_eq!(acme.effective_token(), IdentityToken::Id);
    assert_eq!(acme.callback_port, Some(8080));
    assert_eq!(acme.redirect_uri.as_deref(), Some("http://127.0.0.1:8080/callback"));
    // Unset `token` means the access token (the upstream default).
    assert_eq!(identities["minimal"].oidc().effective_token(), IdentityToken::Access);

    let providers = info.providers.as_ref().expect("providers present");
    assert_eq!(providers["acme-ai"].identity.as_deref(), Some("acme"));
    let mcp = info.mcp.as_ref().expect("mcp present");
    let servers = mcp.servers.as_ref().expect("mcp servers present");
    match &servers["jira"] {
        McpServer::Remote(remote) => assert_eq!(remote.identity.as_deref(), Some("acme")),
        McpServer::Local(_) => panic!("jira is a remote server"),
    }
    assert_eq!(info.experimental.as_ref().expect("experimental").identities, Some(true));

    // Serde round-trip: `Info::to_value` (what `config.get` serializes) keeps the identity fields.
    let wire = info.to_value();
    assert_eq!(wire["identities"]["acme"]["client_id"], "0oa123");
    assert_eq!(wire["identities"]["acme"]["callback_port"], 8080);
    assert_eq!(wire["providers"]["acme-ai"]["identity"], "acme");
    assert_eq!(wire["mcp"]["servers"]["jira"]["identity"], "acme");
    assert!(Info::decode(&wire).expect("wire JSON decodes back").identities.is_some());
}

#[test]
fn command_identity_is_diagnosed_and_omitted_never_executed() {
    let (encoded, diagnostics) = normalized(json!({
        "identities": {
            "vault": { "type": "command", "name": "Vault", "command": ["vault", "token"] },
            "acme": oidc(json!({})),
        },
    }));
    assert!(
        diagnostics.iter().any(|d| d.kind == DiagnosticKind::Unsupported
            && d.path == ["identities", "vault"]
            && d.message == MSG_UNSUPPORTED_IDENTITY_COMMAND),
        "{diagnostics:?}"
    );
    assert!(MSG_UNSUPPORTED_IDENTITY_COMMAND.contains("oidc"), "{MSG_UNSUPPORTED_IDENTITY_COMMAND}");
    let info = Info::decode(&encoded).expect("config still decodes");
    let identities = info.identities.expect("identities present");
    assert!(identities.contains_key("acme"), "{identities:?}");
    assert!(!identities.contains_key("vault"), "{identities:?}");

    // A document whose only identity is a command keeps an (empty) identities record, like upstream.
    let (encoded, diagnostics) = normalized(json!({
        "identities": { "vault": { "type": "command", "name": "Vault", "command": ["vault", "token"] } },
    }));
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(encoded["identities"], json!({}));
}

#[test]
fn callback_port_outside_1_to_65535_fails_the_identity() {
    for port in [0, -1, 65536, 70000] {
        assert_eq!(Identity::decode(&oidc(json!({ "callback_port": port }))), None, "port {port}");
    }
    assert!(Identity::decode(&oidc(json!({ "callback_port": 1 }))).is_some());
    assert!(Identity::decode(&oidc(json!({ "callback_port": 65535 }))).is_some());

    // Through normalize the malformed entry is dropped with an `invalid` diagnostic, not a panic,
    // and a well-formed sibling survives.
    let (encoded, diagnostics) = normalized(json!({
        "identities": {
            "acme": oidc(json!({ "callback_port": 70000 })),
            "minimal": oidc(json!({})),
        },
    }));
    assert!(
        diagnostics.iter().any(|d| d.kind == DiagnosticKind::Invalid && d.path == ["identities", "acme"]),
        "{diagnostics:?}"
    );
    let info = Info::decode(&encoded).expect("config still decodes");
    let identities = info.identities.expect("identities present");
    assert!(!identities.contains_key("acme"), "{identities:?}");
    assert!(identities.contains_key("minimal"), "{identities:?}");
}

#[test]
fn identities_flag_is_off_in_release_by_default_and_opt_in_via_config_or_env() {
    let state = |entries: &[Entry], overrides: Option<&str>| {
        oc_config::flag::resolve(entries, "latest", overrides)["identities"]
    };
    let empty = Entry::document(None, Info::default());
    assert!(!state(&[empty.clone()], None).enabled, "off by default in a release build");
    assert!(state(&[empty.clone()], Some("identities")).enabled, "named in OPENCODE_FLAGS");
    assert!(state(&[empty], Some("all")).enabled, "the `all` wildcard turns it on");

    let configured = Entry::document(
        None,
        Info::decode(&json!({ "experimental": { "identities": true } })).expect("config"),
    );
    let resolved = state(&[configured], None);
    assert!(resolved.enabled, "experimental.identities turns it on");
    assert_eq!(resolved.source, oc_config::flag::Source::Config);
}
