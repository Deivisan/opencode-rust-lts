//! MCP Skills (`packages/core/test/mcp/skills.test.ts`, the MCP service side) against the fake server on 127.0.0.1:
//! listing and confirming skills, verified reads, and skills flowing through the saved and retained state.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::modern::{self, DISPUTES, Http, Options};
use indexmap::IndexMap;
use oc_mcp::resilience::{MemorySavedStore, SavedStore};
use oc_mcp::skills::{SkillEntry, entry_uri};
use oc_mcp::{ClientInfo, ManagerOptions, McpError, McpEvent, McpManager, ServerConfig, Status};
use parking_lot::Mutex;
use serde_json::json;

struct Place {
    manager: McpManager,
    events: Arc<Mutex<Vec<McpEvent>>>,
}

impl Place {
    async fn open(server: &Http, skills: bool, saved: Option<Arc<dyn SavedStore>>) -> Place {
        let manager = McpManager::new(ManagerOptions {
            directory: std::env::temp_dir(),
            client_info: ClientInfo { name: "opencode".into(), version: "test".into() },
            skills,
            saved,
            ..Default::default()
        });
        let events: Arc<Mutex<Vec<McpEvent>>> = Arc::default();
        let seen = events.clone();
        manager.on_event(Arc::new(move |event: &McpEvent| seen.lock().push(event.clone())));
        let config: ServerConfig = serde_json::from_value(json!({"type": "remote", "url": server.url, "oauth": false})).unwrap();
        manager.set_servers(IndexMap::from([("team".to_string(), config)])).await;
        let _ = tokio::time::timeout(Duration::from_secs(30), manager.wait_ready("team")).await.expect("settled");
        Place { manager, events }
    }

    fn uris(&self) -> Vec<String> {
        self.manager.skills().iter().map(|(_, entry)| entry_uri(entry).to_string()).collect()
    }

    fn count(&self, kind: &str) -> usize {
        self.events.lock().iter().filter(|e| e.event_type() == kind).count()
    }
}

async fn until(what: &str, mut check: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while !check() {
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn skills() -> Options {
    Options { skills: Some(vec![]), ..Default::default() }
}

fn deploy(place: &Place) -> SkillEntry {
    place.manager.skills().into_iter().find(|(_, e)| entry_uri(e) == "skill://deploy/SKILL.md").expect("deploy").1
}

#[tokio::test]
async fn declares_the_extension_lists_skills_and_reads_only_verified_files() {
    let server = modern::serve_http(skills()).await;
    let place = Place::open(&server, true, None).await;
    let declared = server.fake.state.lock().capabilities.clone().unwrap_or_default();
    assert_eq!(declared["extensions"][oc_mcp::skills::SKILLS_EXTENSION], json!({}));
    until("the skills", || !place.manager.skills().is_empty()).await;
    assert_eq!(place.uris(), vec!["skill://deploy/SKILL.md"]);

    let entry = deploy(&place);
    let manifest = place.manager.read_skill("team", &entry, None).await.unwrap();
    assert_eq!(manifest.body.as_deref(), Some("# Deploy\n\nRun scripts/run.sh.\n"));
    let script = place.manager.read_skill("team", &entry, Some("scripts/run.sh")).await.unwrap();
    assert_eq!(script.bytes, b"echo run");

    // Confirmed without being listed.
    let disputes = place.manager.get_skill("team", "skill://billing/disputes/SKILL.md").await.unwrap();
    assert_eq!(entry_uri(&disputes), "skill://billing/disputes/SKILL.md");
    let read = place.manager.read_skill("team", &disputes, None).await.unwrap();
    assert_eq!(read.bytes, DISPUTES.as_bytes());
    assert!(place.manager.get_skill("team", "skill://billing/missing/SKILL.md").await.is_err());
    assert!(place.manager.get_skill("other", "skill://deploy/SKILL.md").await.is_err());

    // On 2026-07-28 a read result without its caching fields is invalid.
    server.fake.state.lock().uncached = true;
    let error = place.manager.read_skill("team", &entry, None).await.unwrap_err();
    assert_eq!(error.to_string(), "Invalid result for resources/read: ttlMs and cacheScope are required");
    server.fake.state.lock().uncached = false;

    // A file that no longer matches what was listed is refused.
    server.fake.state.lock().tampered = true;
    match place.manager.read_skill("team", &entry, Some("scripts/run.sh")).await {
        Err(McpError::SkillMismatch { check, uri, .. }) => {
            assert_eq!(check, "digest");
            assert_eq!(uri, "skill://deploy/scripts/run.sh");
        }
        other => panic!("expected a digest mismatch, got {other:?}"),
    }
    place.manager.shutdown().await;
}

#[tokio::test]
async fn asks_for_nothing_while_the_flag_is_off() {
    let server = modern::serve_http(skills()).await;
    let place = Place::open(&server, false, None).await;
    assert_eq!(place.manager.status("team"), Some(Status::Connected));
    assert!(place.manager.skills().is_empty());
    let declared = server.fake.state.lock().capabilities.clone().unwrap_or_default();
    assert!(declared["extensions"].get(oc_mcp::skills::SKILLS_EXTENSION).is_none(), "{declared}");
    assert!(!server.fake.state.lock().methods.iter().any(|m| m.starts_with("skills/")));
    let error = place.manager.get_skill("team", "skill://deploy/SKILL.md").await.unwrap_err();
    assert_eq!(error.to_string(), "MCP server \"team\" does not offer skills");
    place.manager.shutdown().await;
}

#[tokio::test]
async fn skips_a_server_that_does_not_offer_skills() {
    let server = modern::serve_http(Options::default()).await;
    let place = Place::open(&server, true, None).await;
    assert_eq!(place.manager.status("team"), Some(Status::Connected));
    assert!(place.manager.skills().is_empty());
    assert!(!server.fake.state.lock().methods.iter().any(|m| m.starts_with("skills/")));
    place.manager.shutdown().await;
}

#[tokio::test]
async fn stay_listed_while_their_server_is_down_and_across_a_restart() {
    let server = modern::serve_http(skills()).await;
    let saved: Arc<dyn SavedStore> = Arc::new(MemorySavedStore::new());
    let first = Place::open(&server, true, Some(saved.clone())).await;
    until("the skill", || !first.manager.skills().is_empty()).await;
    let listed = first.manager.skills();

    *server.refuse.lock() = Some(503);
    // A reconnect that fails keeps what the server listed.
    let _ = first.manager.connect("team").await;
    until("the failed reconnect", || matches!(first.manager.status("team"), Some(Status::Failed { .. }))).await;
    assert_eq!(first.manager.skills(), listed);
    first.manager.shutdown().await;

    let second = Place::open(&server, true, Some(saved.clone())).await;
    assert!(matches!(second.manager.status("team"), Some(Status::Failed { .. })), "{:?}", second.manager.status("team"));
    assert_eq!(second.manager.skills(), listed);
    second.manager.shutdown().await;

    // Without the flag, saved skills aren't offered.
    let third = Place::open(&server, false, Some(saved)).await;
    assert!(third.manager.skills().is_empty());
    third.manager.shutdown().await;
}

#[tokio::test]
async fn are_replaced_by_a_changed_list_on_reconnect() {
    let server = modern::serve_http(skills()).await;
    let place = Place::open(&server, true, None).await;
    until("the skill", || !place.manager.skills().is_empty()).await;
    let changes = place.count("mcp.skills.changed");

    place.manager.connect("team").await.unwrap();
    server.fake.state.lock().skills = Some(vec![("release".into(), "skill://".into())]);
    place.manager.connect("team").await.unwrap();
    until("the new skill", || place.uris() == ["skill://release/SKILL.md"]).await;
    assert!(place.count("mcp.skills.changed") > changes);
    let names: Vec<String> = place.manager.skills().iter().map(|(_, e)| oc_mcp::skills::entry_name(e).to_string()).collect();
    assert_eq!(names, vec!["release"]);
    place.manager.shutdown().await;
}

#[tokio::test]
async fn a_shared_connection_lists_skills_for_every_location_that_asks_for_them() {
    let server = modern::serve_http(skills()).await;
    let pool = oc_mcp::McpPool::new();
    let (d0, d1) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let config: ServerConfig =
        serde_json::from_value(json!({"type": "remote", "url": server.url, "oauth": false, "pool": true, "protocol": "2026-07-28"})).unwrap();
    let open = |directory: std::path::PathBuf| {
        let (pool, config) = (pool.clone(), config.clone());
        async move {
            let manager = McpManager::new(ManagerOptions {
                directory,
                client_info: ClientInfo { name: "opencode".into(), version: "test".into() },
                skills: true,
                pool: Some(pool),
                ..Default::default()
            });
            manager.set_servers(IndexMap::from([("team".to_string(), config)])).await;
            let _ = tokio::time::timeout(Duration::from_secs(30), manager.wait_ready("team")).await.expect("settled");
            manager
        }
    };
    let a = open(d0.path().to_path_buf()).await;
    let b = open(d1.path().to_path_buf()).await;
    until("the skills", || !a.skills().is_empty() && !b.skills().is_empty()).await;
    assert_eq!(a.skills(), b.skills());
    let entry = a.skills()[0].1.clone();
    let read = b.read_skill("team", &entry, Some("scripts/run.sh")).await.unwrap();
    assert_eq!(read.bytes, b"echo run");
    a.shutdown().await;
    b.shutdown().await;
}
