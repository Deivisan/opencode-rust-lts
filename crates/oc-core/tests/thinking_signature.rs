//! session-runner.test.ts "requires thinking signatures on a route that rejected an empty one" (opencode 2.4.5,
//! #68182): thinking a gateway streamed with an empty signature goes back the same way; when the route rejects it,
//! the step is resent without that thinking, and every later request on the route requires signatures. Against a
//! scripted Anthropic-compatible mock on 127.0.0.1.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use axum::{Router, body::Body, http::StatusCode, response::Response, routing::post};
use oc_core::{
    app::App,
    inbox::Scope,
    runner::Engine,
    session::{CreateInput, PromptInput},
};
use oc_schema::types::LocationRef;
use parking_lot::Mutex;
use serde_json::{Value, json};

enum Reply {
    Stream(Vec<Value>),
    Error(u16, Value),
}

fn stream(events: &[Value]) -> Response {
    let body: String = events
        .iter()
        .map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()))
        .collect();
    Response::builder().header("content-type", "text/event-stream").body(Body::from(body)).unwrap()
}

fn text(t: &str) -> Vec<Value> {
    vec![
        json!({"type": "message_start", "message": {"id": "msg", "usage": {"input_tokens": 5}}}),
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": t}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 2}}),
        json!({"type": "message_stop"}),
    ]
}

/// Thinking with an empty signature, as some Anthropic-compatible gateways stream it, then text.
fn unsigned_thinking(t: &str) -> Vec<Value> {
    vec![
        json!({"type": "message_start", "message": {"id": "msg", "usage": {"input_tokens": 5}}}),
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": "", "signature": ""}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "Think"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "content_block_start", "index": 1, "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": t}}),
        json!({"type": "content_block_stop", "index": 1}),
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 2}}),
        json!({"type": "message_stop"}),
    ]
}

fn has_thinking(body: &Value) -> bool {
    body["messages"].as_array().unwrap().iter().any(|m| {
        m["content"].as_array().is_some_and(|parts| parts.iter().any(|p| p["type"] == "thinking"))
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requires_thinking_signatures_on_a_route_that_rejected_an_empty_one() {
    let root = std::env::temp_dir().join(format!("oc-thinking-signature-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    for (k, v) in [("XDG_DATA_HOME", "data"), ("XDG_CONFIG_HOME", "config"), ("XDG_STATE_HOME", "state"), ("XDG_CACHE_HOME", "cache")] {
        unsafe { std::env::set_var(k, root.join(v)) };
    }
    unsafe {
        std::env::set_var("OPENCODE_DISABLE_MODELS_FETCH", "1");
        std::env::set_var("OPENCODE_TEST_HOME", root.join("home"));
    }
    let script: Arc<Mutex<VecDeque<Reply>>> = Arc::default();
    let requests: Arc<Mutex<Vec<Value>>> = Arc::default();
    let (s2, r2) = (script.clone(), requests.clone());
    let mock = Router::new().route(
        "/v1/messages",
        post(move |body: axum::Json<Value>| {
            let reply = if body.0.to_string().contains("You name conversations") {
                Reply::Stream(text("Title"))
            } else {
                r2.lock().push(body.0.clone());
                s2.lock().pop_front().unwrap_or_else(|| Reply::Stream(text("unscripted")))
            };
            async move {
                match reply {
                    Reply::Stream(events) => stream(&events),
                    Reply::Error(status, body) => Response::builder()
                        .status(StatusCode::from_u16(status).unwrap())
                        .header("content-type", "application/json")
                        .body(Body::from(body.to_string()))
                        .unwrap(),
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    std::fs::write(
        project.join("opencode.json"),
        json!({
            "model": "gateway/glm-4.6",
            "small_model": "gateway/glm-4.6",
            "providers": {"gateway": {
                "name": "Gateway",
                "package": "@opencode/ai/providers/anthropic",
                "settings": {"baseURL": format!("http://127.0.0.1:{port}/v1"), "apiKey": "test"},
                "models": {"glm-4.6": {"name": "GLM", "limit": {"context": 100000, "output": 4096}}}
            }}
        })
        .to_string(),
    )
    .unwrap();

    let global = oc_util::Global::acquire().unwrap();
    let db = oc_storage::Database::open(&global.database("latest"), &global.data).unwrap();
    let app = App::new(global, db, "2.4.5");
    let services = oc_tools::tools::Services {
        formatter: Arc::new(oc_tools::formatter::Formatter::new()),
        ripgrep: Arc::new(oc_tools::ripgrep::Ripgrep::new(app.global.bin.clone(), reqwest::Client::new())),
        shell: oc_tools::shell::service::ShellService::new(app.global.data.clone(), None),
        websearch: Arc::new(oc_tools::websearch::WebSearch::new(Arc::new(NoStore), reqwest::Client::new())),
        http: reqwest::Client::new(),
    };
    let engine = Engine::new(app.clone(), &services);
    engine.install();
    let session = app
        .sessions
        .create(CreateInput {
            location: Some(LocationRef { directory: project.display().to_string(), workspace_id: None }),
            ..Default::default()
        })
        .await
        .unwrap()
        .id;
    let prompt = |text: &'static str| {
        let (app, session) = (app.clone(), session.clone());
        async move {
            app.sessions.prompt(&session, PromptInput { text: text.into(), ..Default::default() }).await.unwrap();
            app.coordinator().wake(&session, Scope::Input);
            tokio::time::sleep(Duration::from_millis(50)).await;
            tokio::time::timeout(Duration::from_secs(60), app.coordinator().await_idle(&session)).await.unwrap();
        }
    };

    script.lock().push_back(Reply::Stream(unsigned_thinking("First answer")));
    prompt("First").await;
    let rejected = "messages.1.content.0: Invalid `signature` in `thinking` block";
    script.lock().extend([
        Reply::Error(400, json!({"type": "error", "error": {"type": "invalid_request_error", "message": rejected}})),
        Reply::Stream(text("Second answer")),
        Reply::Stream(text("Third answer")),
    ]);
    prompt("Second").await;
    prompt("Third").await;

    let requests = requests.lock().clone();
    assert_eq!(requests.len(), 4, "{requests:#?}");
    // The empty signature went back as streamed.
    let assistant = &requests[1]["messages"][1];
    assert_eq!(assistant["role"], "assistant");
    let thinking = assistant["content"].as_array().unwrap().iter().find(|p| p["type"] == "thinking").expect("thinking");
    assert_eq!((thinking["thinking"].as_str(), thinking["signature"].as_str()), (Some("Think"), Some("")));
    // The retry and every later request drop it.
    for body in &requests[2..] {
        assert!(!has_thinking(body), "{body:#}");
    }
    let retried = &requests[2]["messages"];
    assert_eq!(retried.as_array().unwrap().len(), 3);
    assert_eq!(retried[1]["content"].as_array().unwrap().iter().filter_map(|p| p["text"].as_str()).collect::<String>(), "First answer");

    drop(engine);
    std::fs::remove_dir_all(&root).ok();
}

struct NoStore;
#[async_trait::async_trait]
impl oc_tools::websearch::WebSearchStore for NoStore {
    async fn kv_get(&self, _: &str) -> Option<Value> {
        None
    }
    async fn kv_set(&self, _: &str, _: Value) {}
    async fn kv_remove(&self, _: &str) {}
    async fn api_key(&self, _: &str) -> Option<String> {
        None
    }
}
