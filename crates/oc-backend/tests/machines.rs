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

async fn call(server: &oc_server::RunningServer, method: &str, path: &str, body: Option<Value>, auth: bool) -> (u16, Value) {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut request = client.request(method.parse().unwrap(), format!("{}{path}", server.url()));
    if auth {
        request = request.basic_auth("opencode", Some("pw"));
    }
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await.unwrap();
    let status = response.status().as_u16();
    let text = response.text().await.unwrap();
    let body: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    // Successful answers come in the `data` envelope.
    let body = if status < 300 { body.get("data").cloned().unwrap_or(body) } else { body };
    (status, body)
}

#[tokio::test]
async fn adds_invites_lists_protects_paired_machines_and_removes_them() {
    let (h, server) = machines_on(Some("pw")).await;
    let reach = json!([{ "type": "url", "url": "wss://example.com/api/experimental/machine/link" }, { "type": "url", "url": link_url(&server) }]);
    // Every management route requires the server password.
    for (method, path) in [("GET", "/api/experimental/machine"), ("POST", "/api/experimental/machine"), ("DELETE", "/api/experimental/machine/gpu"), ("POST", "/api/experimental/machine/gpu/update")] {
        assert_eq!(call(&server, method, path, Some(json!({ "name": "gpu", "reach": reach })), false).await.0, 401);
    }
    assert_eq!(call(&server, "GET", "/api/experimental/machine", None, true).await, (200, json!([])));
    let (status, invalid) = call(&server, "POST", "/api/experimental/machine", Some(json!({ "name": "local", "reach": reach })), true).await;
    assert_eq!((status, &invalid["kind"], &invalid["field"]), (400, &json!("invalid_name"), &json!("name")));
    let long = json!([{ "type": "url", "url": format!("wss://example.com/{}", "a".repeat(4000)) }]);
    let (status, too_long) = call(&server, "POST", "/api/experimental/machine", Some(json!({ "name": "gpu", "reach": long })), true).await;
    assert_eq!((status, &too_long["kind"], &too_long["field"]), (400, &json!("join_too_long"), &json!("reach")));
    assert_eq!(call(&server, "GET", "/api/experimental/machine", None, true).await.1, json!([]));
    let (status, first) = call(&server, "POST", "/api/experimental/machine", Some(json!({ "name": "gpu", "reach": reach })), true).await;
    assert_eq!(status, 200);
    let decoded = join::decode(first["join"].as_str().unwrap()).unwrap();
    assert_eq!(first["name"], "gpu");
    assert_eq!(first["expires"], decoded.expires);
    // URL reach only: iroh is not ported, so no iroh entry leads the list.
    assert_eq!(first["reach"], reach);
    assert_eq!(call(&server, "GET", "/api/experimental/machine", None, true).await.1, json!([{ "id": "gpu", "status": { "type": "unpaired" } }]));
    let (_, second) = call(&server, "POST", "/api/experimental/machine", Some(json!({ "name": "gpu", "reach": reach })), true).await;
    assert_ne!(second["join"], first["join"]);
    let latest = join::decode(second["join"].as_str().unwrap()).unwrap();
    let carrier = WsCarrier::connect(&link_url(&server)).await.unwrap();
    let link = worker::connect(carrier, &latest.home, &Key::from_seed(&[8; 32]), Some(&latest.secret), &Fixed::default()).await.unwrap();
    let worker = tokio::spawn(worker::serve(link, worker::hello("/home/worker", "x"), UpdateAnswer::default()));
    wait_online(&h, "gpu").await;
    let (status, conflict) = call(&server, "POST", "/api/experimental/machine", Some(json!({ "name": "gpu", "reach": reach })), true).await;
    assert_eq!((status, &conflict["_tag"], &conflict["resource"]), (409, &json!("ConflictError"), &json!("gpu")));
    let (status, replaced) = call(&server, "POST", "/api/experimental/machine", Some(json!({ "name": "gpu", "reach": reach, "replace": true })), true).await;
    assert_eq!(status, 200);
    assert_ne!(replaced["join"], second["join"]);
    assert_eq!(call(&server, "DELETE", "/api/experimental/machine/gpu", None, true).await.0, 204);
    assert_eq!(call(&server, "GET", "/api/experimental/machine", None, true).await.1, json!([]));
    for name in ["gpu", "unknown"] {
        let (status, missing) = call(&server, "DELETE", &format!("/api/experimental/machine/{name}"), None, true).await;
        assert_eq!((status, missing), (404, json!({ "_tag": "MachineNotFoundError", "machine": name, "message": format!("No machine named \"{name}\".") })));
    }
    tokio::time::timeout(Duration::from_secs(10), worker).await.expect("removal closed the link").unwrap();
    server.shutdown().await;
}

#[tokio::test]
async fn updates_a_connected_machine_and_maps_each_failure() {
    let (h, server) = machines_on(None).await;
    let (status, offline) = call(&server, "POST", "/api/experimental/machine/gpu/update", Some(json!({})), false).await;
    assert_eq!((status, &offline["_tag"]), (404, &json!("MachineNotFoundError")));
    h.app.machines().add("gpu").await.unwrap();
    let (status, offline) = call(&server, "POST", "/api/experimental/machine/gpu/update", Some(json!({})), false).await;
    assert_eq!(
        (status, offline),
        (503, json!({ "_tag": "ServiceUnavailableError", "message": "gpu is offline; its worker updates once it reconnects and is asked again.", "service": "gpu" }))
    );
    let _worker = linked(&h, &server, "gpu", 5, UpdateAnswer::default()).await;
    // The stand-in reports 0.2.0, the recommended version: nothing to do.
    let (status, current) = call(&server, "POST", "/api/experimental/machine/gpu/update", Some(json!({})), false).await;
    assert_eq!((status, current), (200, json!({ "machine": "gpu", "version": "0.2.0", "state": "up-to-date" })));
    let (status, started) = call(&server, "POST", "/api/experimental/machine/gpu/update", Some(json!({ "version": "0.3.0", "mode": "force" })), false).await;
    assert_eq!((status, started), (200, json!({ "machine": "gpu", "version": "0.3.0", "state": "downloading", "runningProcesses": 0 })));
    let (status, invalid) = call(&server, "POST", "/api/experimental/machine/gpu/update", Some(json!({ "version": "v1" })), false).await;
    assert_eq!((status, &invalid["kind"], &invalid["field"]), (400, &json!("invalid_version"), &json!("version")));
    let _refusing = linked(&h, &server, "cpu", 6, UpdateAnswer::Refuse("disabled".into())).await;
    let (status, refused) = call(&server, "POST", "/api/experimental/machine/cpu/update", Some(json!({ "version": "0.3.0" })), false).await;
    assert_eq!((status, refused), (409, json!({ "_tag": "ConflictError", "message": "cpu's worker did not update: refused: disabled", "resource": "cpu" })));
    server.shutdown().await;
}

/// The driver against the stand-in worker over the real link: files, and on POSIX hosts a process with its output,
/// stdin and exit code.
#[tokio::test]
async fn the_driver_reads_files_and_runs_processes_on_a_linked_worker() {
    let (h, server) = machines_on(None).await;
    let _worker = linked(&h, &server, "gpu", 9, UpdateAnswer::default()).await;
    let machine = h.app.machines().ready("gpu").unwrap();
    let file = h.root.path().join("note.txt");
    let path = file.display().to_string();
    machine.write(&path, b"hello machine".to_vec()).await.unwrap();
    let (info, bytes) = machine.read(&path, Some((6, 7))).await.unwrap();
    assert_eq!((info.size, bytes.as_slice()), (13, &b"machine"[..]));
    let names: Vec<String> = machine.list(&h.root.path().display().to_string()).await.unwrap().into_iter().map(|e| e.name).collect();
    assert!(names.contains(&"note.txt".to_string()));
    assert!(matches!(machine.stat(&format!("{path}.missing")).await, Err(oc_machine::driver::FileError::NotFound { .. })));
    #[cfg(unix)]
    {
        use oc_machine::driver::Spawn;
        let spawn = Spawn {
            argv: vec!["sh".into(), "-c".into(), "read line; echo \"got $line\"; echo err >&2; exit 3".into()],
            cwd: h.root.path().display().to_string(),
            stdin: true,
            ..Default::default()
        };
        let mut process = machine.spawn(spawn).await.unwrap();
        process.write_stdin(Some(b"ping\n")).await.unwrap();
        process.write_stdin(None).await.unwrap();
        let mut out = Vec::new();
        while let Some(chunk) = process.output().await {
            out.extend(chunk.unwrap().data);
        }
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("got ping") && text.contains("err"), "{text}");
        assert_eq!(process.exit().await.unwrap().code, Some(3));
    }
    server.shutdown().await;
}

async fn raw(server: &oc_server::RunningServer, path: &str, headers: &[(&str, &str)], auth: bool) -> (u16, reqwest::header::HeaderMap, Vec<u8>) {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut request = client.get(format!("{}{path}", server.url()));
    if auth {
        request = request.basic_auth("opencode", Some("pw"));
    }
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = request.send().await.unwrap();
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    (status, headers, response.bytes().await.unwrap().to_vec())
}

fn file_route(action: &str, path: &str) -> String {
    let query: String = form_urlencoded::Serializer::new(String::new()).append_pair("path", path).finish();
    format!("/api/experimental/machine/file/{action}?{query}")
}

/// `machine-workspace-routes.test.ts` and the file parts of `machine-routes.test.ts`, on a linked stand-in worker:
/// reads with ranges, lists with symlinks followed, tickets, and each refusal.
#[cfg(unix)]
#[tokio::test]
async fn reads_and_lists_a_machines_files_through_the_file_routes() {
    let (h, server) = machines_on(Some("pw")).await;
    let worker = linked(&h, &server, "gpu", 11, UpdateAnswer::default()).await;
    let root = h.root.path().display().to_string();
    std::fs::write(h.root.path().join("a.txt"), "hello machine").unwrap();
    std::fs::create_dir_all(h.root.path().join("dir/sub")).unwrap();
    std::fs::write(h.root.path().join("dir/b.txt"), "b").unwrap();
    std::os::unix::fs::symlink("b.txt", h.root.path().join("dir/link")).unwrap();
    std::os::unix::fs::symlink("missing", h.root.path().join("dir/dead")).unwrap();

    let (status, headers, body) = raw(&server, &file_route("read", "gpu:~/a.txt"), &[], true).await;
    assert_eq!((status, body.as_slice()), (200, &b"hello machine"[..]), "{}", String::from_utf8_lossy(&body));
    assert!(headers["content-disposition"].to_str().unwrap().contains("a.txt"));
    assert_eq!(headers["accept-ranges"], "bytes");
    let (status, headers, body) = raw(&server, &file_route("read", &format!("gpu:{root}/a.txt")), &[("range", "bytes=6-12")], true).await;
    assert_eq!((status, body.as_slice()), (206, &b"machine"[..]));
    assert_eq!(headers["content-range"], "bytes 6-12/13");

    let (status, list) = call(&server, "GET", &file_route("list", "gpu:~/dir"), None, true).await;
    assert_eq!(status, 200);
    assert_eq!(
        list,
        json!([
            { "path": format!("gpu:{root}/dir/sub"), "type": "directory" },
            { "path": format!("gpu:{root}/dir/b.txt"), "type": "file" },
            { "path": format!("gpu:{root}/dir/link"), "type": "file" },
        ])
    );

    let (status, missing) = call(&server, "GET", &file_route("read", "gpu:~/missing.txt"), None, true).await;
    assert_eq!(status, 404);
    assert_eq!(missing["_tag"], "FileNotFoundError");
    assert_eq!(missing["message"], "File not found: gpu:~/missing.txt");
    let (status, missing) = call(&server, "GET", &file_route("list", "gpu:~/a.txt"), None, true).await;
    assert_eq!((status, missing["message"].as_str()), (404, Some("Directory not found: gpu:~/a.txt")));

    for relative in ["gpu:a.txt", "gpu:./a.txt", "wrk_disk:C:\\a.txt", "a.txt"] {
        let (status, body) = call(&server, "GET", &file_route("read", relative), None, true).await;
        assert_eq!((status, body["_tag"].as_str(), body["field"].as_str()), (400, Some("InvalidRequestError"), Some("path")), "{relative}");
    }
    let (status, unknown) = call(&server, "GET", &file_route("read", "nope:/a.txt"), None, true).await;
    assert_eq!(status, 404);
    assert_eq!((unknown["_tag"].as_str(), unknown["machine"].as_str()), (Some("MachineNotFoundError"), Some("nope")));
    assert_eq!(unknown["message"], "No machine named \"nope\".");
    let (status, unknown) = call(&server, "GET", &file_route("read", "wrk_nope:/a.txt"), None, true).await;
    assert_eq!((status, unknown["message"].as_str()), (404, Some("No workspace named \"wrk_nope\".")));
    h.app
        .db
        .with(|c| c.execute("INSERT INTO workspace (id, provider, binding, created_at, last_used_at) VALUES ('wrk_disk', 'disk', NULL, 0, 0)", []))
        .unwrap();
    for action in ["read", "list"] {
        let (status, down) = call(&server, "GET", &file_route(action, "wrk_disk:~/a.txt"), None, true).await;
        assert_eq!((status, down["service"].as_str()), (503, Some("wrk_disk")), "{action}");
    }
    let (status, relative) = call(&server, "GET", &file_route("read", "wrk_disk:~a"), None, true).await;
    assert_eq!((status, relative["field"].as_str()), (400, Some("path")));

    // A ticket reads that one file without credentials; nothing else does.
    let (status, ticket) = call(&server, "POST", &file_route("ticket", "gpu:~/a.txt"), None, true).await;
    assert_eq!(status, 200, "{ticket}");
    let url = ticket["url"].as_str().unwrap();
    assert!(url.starts_with("/api/experimental/machine/file/read?path=gpu%3A%7E%2Fa.txt&ticket="), "{url}");
    assert!(ticket["expires"].as_i64().unwrap() > 0);
    let (status, _, body) = raw(&server, url, &[], false).await;
    assert_eq!((status, body.as_slice()), (200, &b"hello machine"[..]));
    let ticket_only = url.split("&ticket=").nth(1).unwrap();
    let other = format!("{}&ticket={ticket_only}", file_route("read", "gpu:~/dir/b.txt"));
    assert_eq!(raw(&server, &other, &[], false).await.0, 401);
    assert_eq!(raw(&server, &file_route("read", "gpu:~/a.txt"), &[], false).await.0, 401);
    let (status, _) = call(&server, "POST", &file_route("ticket", "gpu:a.txt"), None, true).await;
    assert_eq!(status, 400);

    // A machine whose worker is gone is offline.
    worker.abort();
    let mut answer = (0, Value::Null);
    for _ in 0..200 {
        answer = call(&server, "GET", &file_route("read", "gpu:~/a.txt"), None, true).await;
        if answer.0 == 503 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(answer.0, 503, "{answer:?}");
    assert_eq!((answer.1["message"].as_str(), answer.1["service"].as_str()), (Some("machine gpu is offline"), Some("gpu")));
    server.shutdown().await;
}

/// Without a password a ticket is not needed, so none is issued.
#[tokio::test]
async fn a_server_without_a_password_answers_the_plain_read_url() {
    let (_h, server) = machines_on(None).await;
    let (status, ticket) = call(&server, "POST", &file_route("ticket", "gpu:/work/a b.png"), None, false).await;
    assert_eq!(status, 200, "{ticket}");
    assert_eq!(ticket, json!({ "url": "/api/experimental/machine/file/read?path=gpu%3A%2Fwork%2Fa+b.png" }));
    server.shutdown().await;
}
