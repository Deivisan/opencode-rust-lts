//! 2.4.5's core opt-ins as a location loads them: `home_memory` (`home-memory.test.ts`), `project_overlay`
//! (`config/overlay.test.ts`) and the `sqlite_fts` plugin wiring (`opencode.config.session-search` starting the build,
//! `opencode.tool.session-search` adding `opencode.session.search`/`read` for Code Mode). Each stays off unless its
//! flag is on, as in a release build. The home memory tick runs its sessions against a mock OpenAI-compatible
//! provider on 127.0.0.1.

use std::path::Path;
use std::sync::Arc;

use oc_core::{app::App, runner::Engine};
use serde_json::{Value, json};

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

fn write(file: &Path, content: &str) {
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, content).unwrap();
}

fn skill(name: &str, description: &str) -> String {
    format!("---\nname: {name}\ndescription: {description}\n---\n# {name}\n")
}

/// One app per scenario, each with its own folders, so a flag set in one global config can't leak into another.
async fn boot(root: &Path, global_config: Value) -> (Arc<App>, Arc<Engine>) {
    let g = |p: &str| {
        let d = root.join(p);
        std::fs::create_dir_all(&d).unwrap();
        d
    };
    let global = oc_util::Global {
        home: g("home"),
        data: g("data"),
        cache: g("cache"),
        config: g("config"),
        state: g("state"),
        tmp: g("tmp"),
        bin: g("bin"),
        log: g("log"),
        repos: g("repos"),
    };
    write(&global.config.join("opencode.json"), &global_config.to_string());
    let db = oc_storage::Database::memory().unwrap();
    let app = App::new(global, db, "2.4.5");
    let http = reqwest::Client::new();
    let services = oc_tools::tools::Services {
        formatter: Arc::new(oc_tools::formatter::Formatter::new()),
        ripgrep: Arc::new(oc_tools::ripgrep::Ripgrep::new(app.global.bin.clone(), http.clone())),
        shell: oc_tools::shell::service::ShellService::new(app.global.data.clone(), None),
        websearch: Arc::new(oc_tools::websearch::WebSearch::new(Arc::new(NoStore), http.clone())),
        http,
    };
    let engine = Engine::new(app.clone(), &services);
    (app, engine)
}

#[tokio::test]
async fn opt_ins_stay_off_without_their_flags_and_load_with_them() {
    unsafe {
        std::env::set_var("OPENCODE_DISABLE_MODELS_FETCH", "1");
        std::env::set_var("OPENCODE_DISABLE_FILEWATCHER", "1");
        std::env::remove_var("OPENCODE_FLAGS");
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = oc_util::fs::canonicalize(tmp.path()).unwrap();

    // ---- home_memory: "gives sessions across projects the same personal workspace"
    let (app, engine) = boot(&root.join("on"), json!({"experimental": {"home_memory": true, "project_overlay": true, "sqlite_fts": true}})).await;
    let project = root.join("on-project");
    std::fs::create_dir_all(&project).unwrap();
    let home = engine.location(&app.global.home.display().to_string()).await.unwrap();
    let located = engine.location(&project.display().to_string()).await.unwrap();
    let files = |list: Vec<oc_core::reference::Info>| list.into_iter().find(|r| r.name == "files");
    let home_files = files(app.plugins.references(&home, &app.global).await).expect("files at home");
    let project_files = files(app.plugins.references(&located, &app.global).await).expect("files in a project");
    let directory = home_files.path.clone();
    assert!(Path::new(&directory).ends_with(Path::new("data").join("files")), "{directory}");
    assert_eq!(project_files.path, home_files.path);
    let description = home_files.description.clone().unwrap_or_default();
    assert!(description.contains(&Path::new(&directory).join("memory").join("projects").display().to_string()), "{description}");
    assert!(description.contains(&Path::new(&directory).join("scripts").display().to_string()), "{description}");
    assert!(description.contains(&Path::new("config").join("skills").join("<name>").join("SKILL.md").display().to_string()), "{description}");
    let mut folders: Vec<String> =
        std::fs::read_dir(&directory).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    folders.sort();
    assert_eq!(folders, ["docs", "memory", "scripts"]);
    assert!(Path::new(&directory).join("memory").join("projects").is_dir());

    // ---- sqlite_fts: the config plugin lets the build go, the tool plugin adds the two Code Mode tools.
    assert!(app.search_build.is_started());
    let mcp = engine.mcp(&located).await;
    let registry = engine.base_registry(&located, &mcp).await;
    let search: Vec<(String, Option<String>, bool)> = registry
        .list()
        .into_iter()
        .filter(|(_, tool)| oc_core::session_search::tools::is_search_tool(tool.as_ref()))
        .map(|(_, tool)| (tool.name().to_string(), tool.options().namespace.clone(), tool.options().codemode))
        .collect();
    assert_eq!(
        search,
        [("search".to_string(), Some("opencode.session".to_string()), true), ("read".to_string(), Some("opencode.session".to_string()), true)]
    );
    assert_eq!(
        oc_core::plugins::tool_plugin(registry.list().iter().find(|(_, t)| t.name() == "search").unwrap().1.as_ref()),
        Some("opencode.tool.session-search")
    );

    // ---- project_overlay: "loads skills, agents and config for its project only and wins over the repo"
    let repo = root.join("repo");
    let other = root.join("other");
    std::fs::create_dir_all(&other).unwrap();
    write(&repo.join(".opencode/skills/shared/SKILL.md"), &skill("shared", "from repo"));
    write(&repo.join(".opencode/agents/reviewer.md"), "---\ndescription: from repo\n---\nrepo");
    write(&repo.join(".opencode/opencode.json"), &json!({"agents": {"helper": {"description": "from repo"}}}).to_string());
    let id = oc_core::project::resolve(&repo).await.id;
    let overlay = app.global.config.join("project").join(&id);
    write(&overlay.join("skills/shared/SKILL.md"), &skill("shared", "from overlay"));
    write(&overlay.join("skills/personal/SKILL.md"), &skill("personal", "from overlay"));
    write(&overlay.join("agents/reviewer.md"), "---\ndescription: from overlay\n---\noverlay");
    write(
        &overlay.join("opencode.json"),
        &json!({"agents": {"helper": {"description": "from overlay"}, "mine": {"description": "mine"}}}).to_string(),
    );
    let loaded = engine.location(&repo.display().to_string()).await.unwrap();
    let skills = oc_core::skills::list(&loaded, &app.global, "2.4.5").await;
    let skill_of = |name: &str| skills.iter().find(|s| s.name == name).and_then(|s| s.description.clone());
    assert_eq!(skill_of("personal").as_deref(), Some("from overlay"));
    assert_eq!(skill_of("shared").as_deref(), Some("from overlay"));
    let agents = loaded.agents(&app.global.home);
    let agent_of = |id: &str| agents.list().into_iter().find(|a| a.id == id).and_then(|a| a.description.clone());
    assert_eq!(agent_of("reviewer").as_deref(), Some("from overlay"));
    assert_eq!(agent_of("helper").as_deref(), Some("from overlay"));
    assert_eq!(agent_of("mine").as_deref(), Some("mine"));
    // The overlay is a source like the repo's own `.opencode` dirs, so it is watched and its files reload the config.
    assert!(loaded.sources.project.iter().any(|r| r.path == overlay));
    assert!(loaded.inputs.contains(&overlay.join("opencode.json")));
    let elsewhere = engine.location(&other.display().to_string()).await.unwrap();
    let skills = oc_core::skills::list(&elsewhere, &app.global, "2.4.5").await;
    assert!(!skills.iter().any(|s| s.name == "personal"));
    assert!(!elsewhere.agents(&app.global.home).list().into_iter().any(|a| a.id == "mine"));

    // ---- "stays off when the flag is off"
    let (app, engine) = boot(&root.join("off"), json!({})).await;
    let project = root.join("off-project");
    std::fs::create_dir_all(&project).unwrap();
    let home = engine.location(&app.global.home.display().to_string()).await.unwrap();
    let located = engine.location(&project.display().to_string()).await.unwrap();
    assert!(files(app.plugins.references(&home, &app.global).await).is_none());
    assert!(files(app.plugins.references(&located, &app.global).await).is_none());
    assert!(!oc_core::home_memory::directory(&app.global).exists());
    assert!(!app.search_build.is_started());
    let mcp = engine.mcp(&located).await;
    let registry = engine.base_registry(&located, &mcp).await;
    assert!(!registry.list().iter().any(|(_, tool)| oc_core::session_search::tools::is_search_tool(tool.as_ref())));
    // "leaves the overlay alone when project_overlay is off"
    let repo = root.join("off-repo");
    write(&repo.join(".opencode/opencode.json"), &json!({"experimental": {"project_overlay": false}}).to_string());
    let id = oc_core::project::resolve(&repo).await.id;
    let overlay = app.global.config.join("project").join(&id);
    write(&overlay.join("skills/personal/SKILL.md"), &skill("personal", "from overlay"));
    write(&overlay.join("opencode.json"), &json!({"agents": {"mine": {"description": "mine"}}}).to_string());
    let loaded = engine.location(&repo.display().to_string()).await.unwrap();
    assert!(!oc_core::skills::list(&loaded, &app.global, "2.4.5").await.iter().any(|s| s.name == "personal"));
    assert!(!loaded.agents(&app.global.home).list().into_iter().any(|a| a.id == "mine"));
}

fn sse(text: &str) -> axum::response::Response {
    let chunks = [
        json!({"id": "c", "choices": [{"index": 0, "delta": {"role": "assistant", "content": text}}]}),
        json!({"id": "c", "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
               "usage": {"prompt_tokens": 10, "completion_tokens": 7, "total_tokens": 17}}),
    ];
    let mut body = String::new();
    for c in chunks {
        body.push_str(&format!("data: {c}\n\n"));
    }
    body.push_str("data: [DONE]\n\n");
    axum::response::Response::builder().header("content-type", "text/event-stream").body(axum::body::Body::from(body)).unwrap()
}

/// A mock OpenAI-compatible provider on 127.0.0.1 that answers every request with the same text.
async fn mock_provider() -> u16 {
    let router = axum::Router::new().route("/v1/chat/completions", axum::routing::post(|| async { sse("Done.") }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    port
}

/// The daily maintenance: the first tick marks where to start, a tick within the day does nothing, and a tick a day
/// on prompts an archived, tagged "Memory maintenance" session in the home directory with the conversations since,
/// which runs against the mock provider; later days prompt a fresh tagged session (the completed one is left
/// behind), and a day with nothing new only moves the mark.
#[tokio::test]
async fn home_memory_runs_a_daily_maintenance_session_archived_in_home() {
    let tmp = tempfile::tempdir().unwrap();
    let root = oc_util::fs::canonicalize(tmp.path()).unwrap();
    let port = mock_provider().await;
    let (app, engine) = boot(&root, json!({
        "experimental": {"home_memory": true},
        "model": "mock/m1",
        "providers": {"mock": {
            "name": "Mock",
            "package": "@opencode/ai/providers/openai-compatible",
            "settings": {"baseURL": format!("http://127.0.0.1:{port}/v1"), "apiKey": "test"},
            "models": {"m1": {"name": "Mock One", "limit": {"context": 100000, "output": 4096}}}
        }}
    }))
    .await;
    engine.install();
    let idle = |id: String| {
        let app = app.clone();
        async move {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            tokio::time::timeout(std::time::Duration::from_secs(60), app.coordinator().await_idle(&id)).await.unwrap();
        }
    };
    let state_key = format!("{}state/global", oc_plugin::storage::namespace(oc_core::home_memory::PLUGIN_ID));
    let project = root.join("work");
    std::fs::create_dir_all(&project).unwrap();
    let at = oc_schema::types::LocationRef { directory: project.display().to_string(), workspace_id: None };
    let session = app
        .sessions
        .create(oc_core::session::CreateInput { location: Some(at), title: Some("Fix the login page".into()), ..Default::default() })
        .await
        .unwrap();
    app.sessions
        .prompt(&session.id, oc_core::session::PromptInput { text: "The login button is misaligned on mobile".into(), ..Default::default() })
        .await
        .unwrap();
    app.coordinator().wake(&session.id, oc_core::inbox::Scope::Input);
    idle(session.id.clone()).await;

    const DAY: i64 = 24 * 60 * 60 * 1000;
    let now = oc_storage::db::now_ms();
    let start = now - 2 * DAY;
    // Loading the work location started the hourly tick, whose first run marked the real time; start over from a
    // mark two days back. The next background run is an hour away.
    app.db.kv_remove(&state_key).unwrap();
    oc_core::home_memory::tick(&app, start).await.unwrap();
    assert_eq!(app.db.kv_get(&state_key).unwrap(), Some(json!({"last": start})));
    oc_core::home_memory::tick(&app, start + 60 * 60 * 1000).await.unwrap();
    assert_eq!(app.db.kv_get(&state_key).unwrap(), Some(json!({"last": start})));

    oc_core::home_memory::tick(&app, start + DAY).await.unwrap();
    let state = app.db.kv_get(&state_key).unwrap().unwrap();
    let maintenance = state["session"].as_str().expect("a maintenance session").to_string();
    idle(maintenance.clone()).await;
    assert_eq!(state, json!({"session": maintenance, "last": start + DAY}));
    let info = app.sessions.get(&maintenance).unwrap();
    assert_eq!(info.title.as_deref(), Some("Memory maintenance"));
    assert!(info.time.archived.is_some());
    assert_eq!(info.metadata.as_ref().and_then(|m| m.get(oc_core::home_memory::MAINTENANCE_METADATA_KEY)), Some(&json!(true)));
    assert_eq!(Path::new(&info.location.directory), app.global.home.as_path());
    let texts = |id: &str| -> Vec<String> {
        app.db
            .session_messages(id)
            .unwrap()
            .into_iter()
            .filter_map(|(_, m)| match m {
                oc_schema::Message::User { text, .. } => Some(text),
                _ => None,
            })
            .collect()
    };
    let prompts = texts(&maintenance);
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    assert!(prompts[0].contains("<conversation title=\"Fix the login page\""), "{}", prompts[0]);
    assert!(prompts[0].contains("The login button is misaligned on mobile"));
    assert!(prompts[0].contains(&format!("Your personal workspace is {}, with memory/", oc_core::home_memory::directory(&app.global).display())));
    assert!(prompts[0].contains(&oc_core::home_memory::skills(&app.global).display().to_string()));

    // A day on, a fresh session takes the next run; the completed one is left behind and never read back.
    oc_core::home_memory::tick(&app, start + 2 * DAY + 1).await.unwrap();
    let state = app.db.kv_get(&state_key).unwrap().unwrap();
    let next_maintenance = state["session"].as_str().expect("a maintenance session").to_string();
    assert_ne!(next_maintenance, maintenance);
    assert_eq!(state, json!({"session": next_maintenance, "last": start + 2 * DAY + 1}));
    idle(next_maintenance.clone()).await;
    let prompts = texts(&next_maintenance);
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    assert!(prompts[0].contains("The login button is misaligned on mobile"), "{}", prompts[0]);
    assert!(!prompts[0].contains("<conversation title=\"Memory maintenance\""), "{}", prompts[0]);
    assert_eq!(texts(&maintenance).len(), 1);
    // With nothing new since, a day on only moves the mark.
    oc_core::home_memory::tick(&app, now + 3 * DAY).await.unwrap();
    assert_eq!(app.db.kv_get(&state_key).unwrap(), Some(json!({"session": next_maintenance, "last": now + 3 * DAY})));
    assert_eq!(texts(&next_maintenance).len(), 1);
}

/// A prompt the maintenance session refuses (here: a closed Code Mode worker, so `prompt` errors) must not advance
/// the watermark or orphan the prepared session: `pending` is recorded before prompting and reused on retry, and
/// only an accepted prompt commits `{session, last}` and clears `pending`. The next cycle then prompts a fresh
/// session and excludes the completed one by its metadata tag alone (the stored session id is unrelated).
#[tokio::test]
async fn home_memory_retries_a_failed_prompt_without_advancing_or_orphaning() {
    let tmp = tempfile::tempdir().unwrap();
    let root = oc_util::fs::canonicalize(tmp.path()).unwrap();
    let port = mock_provider().await;
    let (app, engine) = boot(&root, json!({
        "experimental": {"home_memory": true},
        "model": "mock/m1",
        "providers": {"mock": {
            "name": "Mock",
            "package": "@opencode/ai/providers/openai-compatible",
            "settings": {"baseURL": format!("http://127.0.0.1:{port}/v1"), "apiKey": "test"},
            "models": {"m1": {"name": "Mock One", "limit": {"context": 100000, "output": 4096}}}
        }}
    }))
    .await;
    engine.install();
    let idle = |id: String| {
        let app = app.clone();
        async move {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            tokio::time::timeout(std::time::Duration::from_secs(60), app.coordinator().await_idle(&id)).await.unwrap();
        }
    };
    let state_key = format!("{}state/global", oc_plugin::storage::namespace(oc_core::home_memory::PLUGIN_ID));
    let texts = |id: &str| -> Vec<String> {
        app.db
            .session_messages(id)
            .unwrap()
            .into_iter()
            .filter_map(|(_, m)| match m {
                oc_schema::Message::User { text, .. } => Some(text),
                _ => None,
            })
            .collect()
    };
    let maintenance_count = || -> i64 {
        app.db.with(|c| c.query_row("SELECT count(*) FROM session_v2 WHERE title = 'Memory maintenance'", [], |r| r.get(0))).unwrap()
    };

    let project = root.join("work");
    std::fs::create_dir_all(&project).unwrap();
    let at = oc_schema::types::LocationRef { directory: project.display().to_string(), workspace_id: None };
    let session = app
        .sessions
        .create(oc_core::session::CreateInput { location: Some(at), title: Some("Fix the login page".into()), ..Default::default() })
        .await
        .unwrap();
    app.sessions
        .prompt(&session.id, oc_core::session::PromptInput { text: "The login button is misaligned on mobile".into(), ..Default::default() })
        .await
        .unwrap();
    app.coordinator().wake(&session.id, oc_core::inbox::Scope::Input);
    idle(session.id.clone()).await;

    const DAY: i64 = 24 * 60 * 60 * 1000;
    let start = oc_storage::db::now_ms() - 2 * DAY;
    // A prepared maintenance session, tagged as `prepare` creates it; the closed-worker marker makes `prompt`
    // refuse it. Seeding `pending` is the state a failed first attempt leaves behind.
    let home = oc_schema::types::LocationRef { directory: app.global.home.display().to_string(), workspace_id: None };
    let mut tag = serde_json::Map::new();
    tag.insert(oc_core::home_memory::MAINTENANCE_METADATA_KEY.into(), json!(true));
    let pending = app
        .sessions
        .create(oc_core::session::CreateInput {
            location: Some(home),
            title: Some("Memory maintenance".into()),
            metadata: Some(tag),
            ..Default::default()
        })
        .await
        .unwrap();
    let mut closed = serde_json::Map::new();
    closed.insert("codemodeAgent".into(), json!({"childID": pending.id, "structured": false, "closed": true}));
    app.sessions.set_metadata(&pending.id, closed).unwrap();
    app.db.kv_set(&state_key, &json!({"last": start, "pending": pending.id})).unwrap();

    // Two failures: `last` stays put, `pending` is reused, and no further session is created.
    for _ in 0..2 {
        oc_core::home_memory::tick(&app, start + DAY).await.unwrap_err();
        assert_eq!(app.db.kv_get(&state_key).unwrap(), Some(json!({"last": start, "pending": pending.id})));
        assert_eq!(maintenance_count(), 1);
        assert!(texts(&pending.id).is_empty());
    }

    // Unclose the session (restoring its maintenance tag): the retry prompts it, commits, and clears `pending`.
    let mut tag = serde_json::Map::new();
    tag.insert(oc_core::home_memory::MAINTENANCE_METADATA_KEY.into(), json!(true));
    app.sessions.set_metadata(&pending.id, tag).unwrap();
    oc_core::home_memory::tick(&app, start + DAY).await.unwrap();
    idle(pending.id.clone()).await;
    assert_eq!(app.db.kv_get(&state_key).unwrap(), Some(json!({"session": pending.id, "last": start + DAY})));
    assert_eq!(maintenance_count(), 1);
    let prompts = texts(&pending.id);
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    assert!(prompts[0].contains("The login button is misaligned on mobile"), "{}", prompts[0]);

    // The next cycle creates a fresh session and excludes the completed one by metadata alone: the stored
    // session id is unrelated, so only the tag keeps its transcript out.
    app.db.kv_set(&state_key, &json!({"session": "ses_unrelated_old", "last": start})).unwrap();
    oc_core::home_memory::tick(&app, start + DAY).await.unwrap();
    let state = app.db.kv_get(&state_key).unwrap().unwrap();
    let fresh = state["session"].as_str().expect("a maintenance session").to_string();
    assert_ne!(fresh, pending.id);
    assert_eq!(maintenance_count(), 2);
    idle(fresh.clone()).await;
    let prompts = texts(&fresh);
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    assert!(prompts[0].contains("The login button is misaligned on mobile"), "{}", prompts[0]);
    assert!(!prompts[0].contains("<conversation title=\"Memory maintenance\""), "{}", prompts[0]);
}
