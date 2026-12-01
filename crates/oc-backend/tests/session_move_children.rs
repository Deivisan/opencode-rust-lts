//! `Session.move` (2.4.3, #66215): a session's subagents in its directory and workspace move with it.

mod common;

use common::*;
use oc_schema::event::SessionEvent;
use oc_schema::types::LocationRef;
use serde_json::json;

async fn create(h: &Harness, directory: &str, parent: Option<&str>) -> String {
    let body = match parent {
        Some(parent) => json!({ "parentID": parent }),
        None => json!({ "location": { "directory": directory } }),
    };
    let r = h.post("/api/session", body).await;
    assert_eq!(r.status, 200, "{:?}", String::from_utf8_lossy(&r.body));
    r.json()["data"]["id"].as_str().unwrap().to_string()
}

// session-move.test.ts "moves children from the same source with their parent" and "… removed source …".
#[tokio::test]
async fn moves_children_with_their_parent() {
    for removed in [false, true] {
        let h = harness();
        let root = h.cwd.parent().unwrap().to_path_buf();
        let (source, other) = (root.join("source"), root.join("other"));
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let destination = root.display().to_string();
        let source_s = source.display().to_string();
        let parent = create(&h, &source_s, None).await;
        let child = create(&h, &source_s, Some(&parent)).await;
        let grandchild = create(&h, &source_s, Some(&child)).await;
        let elsewhere = create(&h, &source_s, Some(&parent)).await;
        let project = h.get(&format!("/api/session/{elsewhere}")).await.json()["data"]["projectID"].as_str().unwrap().to_string();
        h.app
            .bus
            .commit_one(SessionEvent::Moved {
                session_id: elsewhere.clone(),
                location: LocationRef { directory: other.display().to_string(), workspace_id: None },
                project_id: project,
                subpath: None,
            })
            .unwrap();
        if removed {
            std::fs::remove_dir_all(&source).unwrap();
        }

        let r = h.post(&format!("/api/session/{parent}/move"), json!({ "directory": destination })).await;
        assert_eq!(r.status, 204, "{:?}", String::from_utf8_lossy(&r.body));

        for id in [&parent, &child, &grandchild] {
            if removed {
                let session = h.get(&format!("/api/session/{id}")).await.json();
                assert_eq!(session["data"]["location"]["directory"], json!(destination), "{id}");
            } else {
                let inbox = h.get(&format!("/api/session/{id}/inbox")).await.json();
                assert_eq!(inbox["data"][0]["type"], "move", "{id}: {inbox}");
                assert_eq!(inbox["data"][0]["payload"]["location"]["directory"], json!(destination));
            }
        }
        let session = h.get(&format!("/api/session/{elsewhere}")).await.json();
        assert_eq!(session["data"]["location"]["directory"], json!(other.display().to_string()));
        assert_eq!(h.get(&format!("/api/session/{elsewhere}/inbox")).await.json()["data"], json!([]));
    }
}
