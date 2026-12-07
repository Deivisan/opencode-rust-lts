//! The tools on a paired machine (`machines` on, 2.4.5): a mock model calls the file tools and the shell on `gpu:`
//! paths, which a stand-in worker on loopback serves from this host, and `/api/shell` runs a command in a machine's
//! cwd. Ported from upstream's `file-access.test.ts`, `tool-*-environment.test.ts` and `shell-remote.test.ts`, where
//! they can run here; nothing leaves 127.0.0.1.

mod common;

use std::sync::Arc;
use std::time::Duration;

use axum::{Router, body::Body, response::Response, routing::post};
use common::*;
use oc_machine::identity::Key;
use oc_machine::join::{self, InviteReach};
use oc_machine::link::Fixed;
use oc_machine::worker::{self, UpdateAnswer, WsCarrier};
use parking_lot::Mutex;
use serde_json::{Value, json};

enum Turn {
    Tool(&'static str, Value),
    Text(&'static str),
}

fn sse(chunks: &[Value]) -> Response {
    let mut body = String::new();
    for c in chunks {
        body.push_str(&format!("data: {c}\n\n"));
    }
    body.push_str("data: [DONE]\n\n");
    Response::builder().header("content-type", "text/event-stream").body(Body::from(body)).unwrap()
}

type Script = Arc<Mutex<Vec<Turn>>>;

/// An OpenAI-compatible mock answering with the turns of its script, recording the request bodies.
async fn provider() -> (u16, Arc<Mutex<Vec<Value>>>, Script) {
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let script: Script = Arc::new(Mutex::new(Vec::new()));
    let scripted = script.clone();
    let recorded = bodies.clone();
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |body: axum::Json<Value>| {
            let is_title = body.0.to_string().contains("You name conversations");
            let turn = if is_title {
                None
            } else {
                recorded.lock().push(body.0.clone());
                let mut script = scripted.lock();
                Some(if script.is_empty() { Turn::Text("done") } else { script.remove(0) })
            };
            async move {
                let usage = json!({"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15});
                match turn {
                    None => sse(&[
                        json!({"id":"t","choices":[{"index":0,"delta":{"role":"assistant","content":"Title"}}]}),
                        json!({"id":"t","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":usage}),
                    ]),
                    Some(Turn::Tool(name, args)) => sse(&[
                        json!({"id":"c","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":name,"arguments":args.to_string()}}]}}]}),
                        json!({"id":"c","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],"usage":usage}),
                    ]),
                    Some(Turn::Text(text)) => sse(&[
                        json!({"id":"c","choices":[{"index":0,"delta":{"role":"assistant","content":text}}]}),
                        json!({"id":"c","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":usage}),
                    ]),
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (port, bodies, script)
}

struct Setup {
    h: Harness,
    /// The server's base URL (`http://127.0.0.1:<port>`).
    base: String,
    bodies: Arc<Mutex<Vec<Value>>>,
    script: Script,
    /// The machine's directory: a plain folder on this host, served by the stand-in worker.
    remote: std::path::PathBuf,
    worker: tokio::task::JoinHandle<()>,
}

/// A backend with the session runner, `machines` on, a mock provider, every permission allowed, and a stand-in worker
/// linked as `gpu` over the server's WebSocket.
async fn setup() -> Setup {
    setup_with(json!({ "*": "allow" }), true).await
}

async fn setup_with(permission: Value, machines: bool) -> Setup {
    let (port, bodies, script) = provider().await;
    // SAFETY: tests only ever set this to the same value.
    unsafe { std::env::set_var("OPENCODE_DISABLE_MODELS_FETCH", "1") };
    let root = tempfile::tempdir().unwrap();
    let root_path = oc_util::fs::canonicalize(root.path()).unwrap();
    let cwd = root_path.join("work");
    let remote = root_path.join("remote");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&remote).unwrap();
    let global = global(&root_path);
    if machines {
        std::fs::write(global.config.join("opencode.json"), r#"{"experimental":{"machines":true}}"#).unwrap();
    }
    let config = json!({
        "model": "mock/m1",
        "permission": permission,
        "providers": {"mock": {
            "name": "Mock",
            "package": "@opencode/ai/providers/openai-compatible",
            "settings": {"baseURL": format!("http://127.0.0.1:{port}/v1"), "apiKey": "test"},
            "models": {"m1": {"name": "Mock One", "limit": {"context": 100000, "output": 4096}}}
        }}
    });
    std::fs::write(cwd.join("opencode.json"), config.to_string()).unwrap();
    let db = oc_storage::Database::memory().unwrap();
    let app = oc_core::app::App::new(global, db, "1.2.3");
    let services = oc_core::services::default_services(&app);
    let runner = oc_core::runner::Engine::new(app.clone(), &services);
    let opts = oc_server::ServerOptions { cwd: Some(cwd.display().to_string()), version: "1.2.3".into(), ready: true, ..Default::default() };
    let (router, _) = oc_backend::router(app.clone(), Some(runner), &opts).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let served = router.clone();
    tokio::spawn(async move { axum::serve(listener, served).await.unwrap() });
    let engine = oc_backend::Engine::new(app.clone());
    let h = Harness { app, engine, router, root, cwd };
    let worker = if machines { link(&h, &base, "gpu", 9, &remote).await } else { tokio::spawn(async {}) };
    Setup { h, base, bodies, script, remote, worker }
}

/// Pairs and links a stand-in worker as `name`, whose home is `home`.
async fn link(h: &Harness, base: &str, name: &str, seed: u8, home: &std::path::Path) -> tokio::task::JoinHandle<()> {
    let machines = h.app.machines();
    let _ = machines.add(name).await;
    let invite = join::decode(&machines.invite(name, &[InviteReach::Url(base.into())], true).await.unwrap()).unwrap();
    let url = format!("{}/api/experimental/machine/link", base.replacen("http://", "ws://", 1));
    let carrier = WsCarrier::connect(&url).await.unwrap();
    let key = Key::from_seed(&[seed; 32]);
    let link = worker::connect(carrier, &invite.home, &key, Some(&invite.secret), &Fixed::default()).await.expect("linked");
    let task = tokio::spawn(worker::serve(link, worker::hello(&home.display().to_string(), &format!("{name}-1")), UpdateAnswer::default()));
    for _ in 0..400 {
        if h.app.machines().list().iter().any(|m| m["id"] == name && m["status"]["type"] == "online") {
            return task;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("{name} never came online");
}

impl Setup {
    /// What the model answers, turn by turn.
    fn script(&self, turns: Vec<Turn>) {
        *self.script.lock() = turns;
    }

    /// A path on the machine, as the model writes it.
    fn on(&self, relative: &str) -> String {
        let path = if relative.is_empty() { self.remote.clone() } else { self.remote.join(relative) };
        oc_machine::path::format("gpu", &path.display().to_string())
    }

    async fn session(&self) -> String {
        let r = self.h.post("/api/session", json!({})).await;
        assert_eq!(r.status, 200, "{:?}", String::from_utf8_lossy(&r.body));
        r.json()["data"]["id"].as_str().unwrap().to_string()
    }

    /// Prompts the session and waits until it is idle.
    async fn run(&self, session: &str, text: &str) {
        let r = self.h.post(&format!("/api/session/{session}/prompt"), json!({ "text": text })).await;
        assert_eq!(r.status, 200, "{:?}", String::from_utf8_lossy(&r.body));
        tokio::time::sleep(Duration::from_millis(50)).await;
        tokio::time::timeout(Duration::from_secs(90), self.h.app.coordinator().await_idle(session)).await.unwrap();
    }

    /// The tool results the model was sent, in order.
    fn results(&self) -> Vec<String> {
        let bodies = self.bodies.lock();
        let last = bodies.last().cloned().unwrap_or(Value::Null);
        last["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|m| m["role"] == "tool")
            .map(|m| match &m["content"] {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            })
            .collect()
    }

    /// The synthetic messages of a session.
    fn synthetics(&self, session: &str) -> Vec<Value> {
        self.h
            .app
            .db
            .session_messages(session)
            .unwrap()
            .into_iter()
            .filter_map(|(_, m)| match m {
                oc_schema::Message::Synthetic { text, metadata, .. } => Some(json!({ "text": text, "metadata": metadata })),
                _ => None,
            })
            .collect()
    }
}

#[tokio::test]
async fn the_file_tools_work_on_a_machine_path() {
    let s = setup().await;
    std::fs::create_dir_all(s.remote.join("sub")).unwrap();
    std::fs::write(s.remote.join("sub").join("AGENTS.md"), "Remote rules.\n").unwrap();
    std::fs::write(s.remote.join("sub").join("notes.txt"), "one\ntwo\n").unwrap();
    s.script(vec![
        Turn::Tool("write", json!({ "path": s.on("made/a.txt"), "content": "hello\nworld\n" })),
        Turn::Tool("edit", json!({ "path": s.on("made/a.txt"), "oldString": "hello", "newString": "goodbye" })),
        Turn::Tool("read", json!({ "path": s.on("made/a.txt") })),
        Turn::Tool("read", json!({ "path": s.on("sub/notes.txt") })),
        Turn::Tool("read", json!({ "path": s.on("sub") })),
        Turn::Tool("glob", json!({ "pattern": "*.txt", "path": s.on("") })),
        Turn::Tool("grep", json!({ "pattern": "one", "path": s.on("") })),
        Turn::Tool("read", json!({ "path": "nowhere:/x" })),
        Turn::Text("done"),
    ]);
    let session = s.session().await;
    s.run(&session, "work on gpu").await;

    // The worker wrote the file on the machine (this host), its parent folder included, and the edit changed it.
    assert_eq!(std::fs::read_to_string(s.remote.join("made").join("a.txt")).unwrap(), "goodbye\nworld\n");
    let results = s.results();
    assert_eq!(results.len(), 8, "{results:#?}");
    assert!(results[2].contains("1: goodbye") && results[2].contains("2: world"), "{}", results[2]);
    assert!(results[3].contains("1: one"), "{}", results[3]);
    // A directory on the machine is listed.
    assert!(results[4].contains("notes.txt") && results[4].contains("AGENTS.md"), "{}", results[4]);
    // The machine has no rg: search says so.
    assert!(results[5].contains("Search is not available on gpu yet."), "{}", results[5]);
    assert!(results[6].contains("Search is not available on gpu yet."), "{}", results[6]);
    // With the flag on, a prefix that names no machine says so.
    assert!(results[7].contains("No machine named") && results[7].contains("nowhere"), "{}", results[7]);

    // Reading inside a machine folder with an AGENTS.md loads it, named by its machine path.
    let agents = s.on("sub/AGENTS.md");
    let synthetics = s.synthetics(&session);
    let loaded = synthetics.iter().find(|m| m["metadata"]["instruction"]["paths"] == json!([agents])).expect("the machine's AGENTS.md was loaded");
    assert_eq!(loaded["text"], format!("Instructions from: {agents}\nRemote rules.\n"));
    // Only once, however often the folder is read.
    assert_eq!(synthetics.iter().filter(|m| m["metadata"]["instruction"]["paths"] == json!([agents])).count(), 1);
}

#[tokio::test]
async fn a_relative_or_offline_machine_path_says_why() {
    let s = setup().await;
    s.script(vec![
        Turn::Tool("read", json!({ "path": "gpu:relative.txt" })),
        Turn::Tool("write", json!({ "path": s.on("x.txt"), "content": "x" })),
        Turn::Text("done"),
    ]);
    // The worker goes away: the machine is still paired, and offline.
    s.worker.abort();
    for _ in 0..400 {
        if s.h.app.machines().list().iter().any(|m| m["id"] == "gpu" && m["status"]["type"] == "offline") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let session = s.session().await;
    s.run(&session, "go").await;
    let results = s.results();
    assert_eq!(results.len(), 2, "{results:#?}");
    // A prefixed path must be absolute on its machine (or start with ~/).
    let not_absolute = "Machine paths are absolute or start with ~/: write gpu:/… or gpu:~/… (for a local folder with that name, start with ./)";
    assert!(results[0].contains(not_absolute), "{}", results[0]);
    assert!(results[1].contains("gpu is offline, command not sent"), "{}", results[1]);
    assert!(!s.remote.join("x.txt").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn the_shell_runs_on_the_machine_its_workdir_names() {
    let s = setup().await;
    s.script(vec![
        Turn::Tool("shell", json!({ "command": "pwd; echo from-the-machine; echo $OPENCODE", "workdir": s.on("") })),
        Turn::Tool("shell", json!({ "command": "true", "workdir": s.on("missing") })),
        Turn::Text("done"),
    ]);
    let session = s.session().await;
    s.run(&session, "run there").await;
    let results = s.results();
    assert_eq!(results.len(), 2, "{results:#?}");
    assert!(results[0].contains(&s.remote.display().to_string()), "{}", results[0]);
    assert!(results[0].contains("from-the-machine"), "{}", results[0]);
    // The command sees the variables the tool sets, not this server's environment.
    assert!(results[0].contains("\n1"), "{}", results[0]);
    let missing = s.remote.join("missing").display().to_string();
    assert!(results[1].contains(&format!("Working directory does not exist on gpu: {missing}")), "{}", results[1]);
    // The worker wrote the output under the machine's home cache.
    let cache = s.remote.join(".cache").join("opencode").join("shell");
    assert!(std::fs::read_dir(&cache).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().ends_with(".out")));
}

#[cfg(unix)]
#[tokio::test]
async fn api_shell_runs_a_command_in_a_machine_cwd() {
    let s = setup().await;
    let r = s.h.post("/api/shell", json!({ "command": "pwd; printf 'a\\nb\\n'", "cwd": s.on("") })).await;
    assert_eq!(r.status, 200, "{:?}", String::from_utf8_lossy(&r.body));
    let info = r.json()["data"].clone();
    let id = info["id"].as_str().unwrap().to_string();
    let home_cache = s.remote.join(".cache").join("opencode").join("shell").join(format!("{id}.out"));
    assert_eq!(info["file"], oc_machine::path::format("gpu", &home_cache.display().to_string()));
    assert_eq!(info["cwd"], s.remote.display().to_string());
    let mut status = Value::Null;
    for _ in 0..400 {
        status = s.h.get(&format!("/api/shell/{id}")).await.json()["data"].clone();
        if status["status"] != "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!((status["status"].clone(), status["exit"].clone()), (json!("exited"), json!(0)), "{status}");
    let output = s.h.get(&format!("/api/shell/{id}/output")).await.json()["data"].clone();
    assert_eq!(output["output"], format!("{}\na\nb\n", s.remote.display()));
    // Removing the command deletes its file on the machine.
    let r = s.h.req_in(None, "DELETE", &format!("/api/shell/{id}"), None).await;
    assert!(r.status.is_success(), "{}", r.status);
    for _ in 0..200 {
        if !home_cache.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(!home_cache.exists());

    // An unknown or offline machine answers 503 `{service: "shell"}`.
    let r = s.h.post("/api/shell", json!({ "command": "true", "cwd": "gpu:relative" })).await;
    assert_eq!(r.status, 503, "{:?}", String::from_utf8_lossy(&r.body));
    assert!(r.json().to_string().contains("shell"));
    assert!(s.h.app.machines().remove("gpu").await);
    let _ = s.base.clone();
}

#[tokio::test]
async fn without_the_flag_a_machine_path_is_a_plain_path() {
    let s = setup_with(json!({ "*": "allow" }), false).await;
    s.script(vec![Turn::Tool("write", json!({ "path": "gpu:/x.txt", "content": "plain" })), Turn::Text("done")]);
    let session = s.session().await;
    s.run(&session, "go").await;
    let first = s.bodies.lock()[0].to_string();
    assert!(!first.contains("Change this session's working directory") && !first.contains("machine_list"), "{first}");
    assert!(!first.contains("Other machines are available"));
    // `gpu:/x.txt` is a relative path in the project here, as it always was.
    let written = s.h.cwd.join("gpu:").join("x.txt");
    if cfg!(unix) {
        assert_eq!(std::fs::read_to_string(written).unwrap(), "plain");
    }
}
