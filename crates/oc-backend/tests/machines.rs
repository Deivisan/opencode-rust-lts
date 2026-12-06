//! Machines with the `machines` flag on (2.4.5 `server/test/machine-link.test.ts`, `machine-routes.test.ts`): a
//! stand-in worker dials the server's link over a loopback WebSocket. Nothing leaves 127.0.0.1.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use oc_machine::identity::Key;
use oc_machine::join::{self, InviteReach};
use oc_machine::link::Fixed;
use oc_machine::worker::{self, UpdateAnswer, WsCarrier};
use serde_json::{Value, json};

/// A harness whose base configuration turns `machines` on, and a real server on an ephemeral loopback port.
pub async fn machines_on(password: Option<&str>) -> (Harness, oc_server::RunningServer) {
    let h = harness();
    std::fs::write(h.app.global.config.join("opencode.json"), r#"{"experimental":{"machines":true}}"#).unwrap();
    let opts = oc_server::ServerOptions {
        hostname: "127.0.0.1".into(),
        port: Some(0),
        password: password.map(String::from),
        cwd: Some(h.dir()),
        version: "1.2.3".into(),
        ready: true,
        ..Default::default()
    };
    let server = oc_server::serve(h.engine.clone() as Arc<dyn oc_server::Backend>, opts).await.unwrap();
    (h, server)
}

pub fn link_url(server: &oc_server::RunningServer) -> String {
    format!("ws://127.0.0.1:{}/api/experimental/machine/link", server.local_addr().port())
}

/// Pairs and links a stand-in worker as `name`, serving files and processes from this host.
pub async fn linked(h: &Harness, server: &oc_server::RunningServer, name: &str, seed: u8, update: UpdateAnswer) -> tokio::task::JoinHandle<()> {
    let machines = h.app.machines();
    let _ = machines.add(name).await;
    let invite = join::decode(&machines.invite(name, &[InviteReach::Url(server.url().into())], true).await.unwrap()).unwrap();
    let carrier = WsCarrier::connect(&link_url(server)).await.unwrap();
    let key = Key::from_seed(&[seed; 32]);
    let link = worker::connect(carrier, &invite.home, &key, Some(&invite.secret), &Fixed::default()).await.expect("linked");
    assert_eq!(link.machine, name);
    let home = h.root.path().display().to_string();
    let task = tokio::spawn(worker::serve(link, worker::hello(&home, &format!("{name}-1")), update));
    wait_online(h, name).await;
    task
}

pub async fn wait_online(h: &Harness, name: &str) {
    for _ in 0..200 {
        if h.app.machines().list().iter().any(|m| m["id"] == name && m["status"]["type"] == "online") {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("{name} never came online: {:?}", h.app.machines().list());
}

#[tokio::test]
async fn a_worker_links_over_the_websocket_and_shows_online_with_its_version() {
    let (h, server) = machines_on(Some("pw")).await;
    // The upgrade skips the server password while machines are on: the link's handshake is the only way in.
    let worker = linked(&h, &server, "gpu", 7, UpdateAnswer::default()).await;
    let list = h.app.machines().list();
    assert_eq!(list[0]["status"]["type"], "online");
    assert_eq!(list[0]["status"]["version"], "0.2.0");
    assert_eq!(list[0]["status"]["connection"], json!({ "type": "websocket" }));
    // Removing the machine closes its link.
    assert!(h.app.machines().remove("gpu").await);
    tokio::time::timeout(Duration::from_secs(10), worker).await.expect("the worker's link closed").unwrap();
    server.shutdown().await;
}

#[tokio::test]
async fn a_stranger_is_refused_and_a_short_frame_drops_the_connection() {
    let (h, server) = machines_on(None).await;
    h.app.machines().add("gpu").await.unwrap();
    let home = h.app.machines().identity().public_key().unwrap();
    let carrier = WsCarrier::connect(&link_url(&server)).await.unwrap();
    let refused = tokio::time::timeout(Duration::from_secs(15), worker::connect(carrier, &home, &Key::from_seed(&[1; 32]), None, &Fixed::default())).await.unwrap();
    assert!(refused.is_err());
    // A message too short to be a frame: the connection is dropped and nothing comes back.
    let carrier = WsCarrier::connect(&link_url(&server)).await.unwrap();
    oc_machine::frames::Carrier::send(carrier.as_ref(), vec![1u8; 15]).await;
    let next = tokio::time::timeout(Duration::from_secs(10), oc_machine::frames::Carrier::receive(carrier.as_ref())).await.unwrap();
    assert!(next.is_err());
    server.shutdown().await;
}

#[tokio::test]
async fn without_the_flag_the_link_is_an_unknown_route() {
    let h = harness();
    let link = h.get("/api/experimental/machine/link").await;
    assert_eq!((link.status.as_u16(), link.body.len()), (404, 0));
    let _ = Value::Null;
}
