//! Session model selection without a session model (`SessionRunnerModel.resolve` → `ModelResolver.resolve()` →
//! `Model.default`): a configured model the catalog does not have falls back to the first available text model.

use std::sync::Arc;

use oc_config::schema::{Entry, Info};
use oc_core::models::Models;
use oc_core::plugin_request::Kind;
use oc_schema::types::ModelRef;
use serde_json::json;

const KEY: &str = "/loc";

fn models(home: &std::path::Path) -> Arc<Models> {
    // SAFETY: every test of this binary sets the same values.
    unsafe {
        std::env::set_var("OPENCODE_DISABLE_MODELS_FETCH", "1");
        std::env::set_var("OPENCODE_TEST_HOME", home);
        for name in ["OPENAI_API_KEY", "OPENCODE_API_KEY", "ANTHROPIC_API_KEY", "GITHUB_TOKEN", "COPILOT_GITHUB_TOKEN"] {
            std::env::remove_var(name);
        }
    }
    let db = oc_storage::Database::memory().unwrap();
    let bus = oc_core::bus::Bus::new(db.clone());
    Arc::new(Models::new(db, bus, "latest", "1.2.3"))
}

fn model_ref(provider: &str, id: &str) -> ModelRef {
    ModelRef { id: id.into(), provider_id: provider.into(), variant: None }
}

#[tokio::test]
async fn a_missing_configured_model_falls_back_to_the_default() {
    let home = tempfile::tempdir().unwrap();
    let models = models(home.path());
    let config = vec![Entry::document(None, Info::from_value(&json!({"model": "github-copilot/gpt-5.4"})).unwrap())];
    let catalog = models.catalog_at(&config, Some(KEY)).await.unwrap();
    assert!(catalog.model("github-copilot", "gpt-5.4").is_none());
    let fallback = catalog.select(None).expect("an available text model");

    let configured = model_ref("github-copilot", "gpt-5.4");
    let resolved = models.resolve_for_session(Some(KEY), &catalog, "ses_1", None, Some(&configured), Kind::Primary, "build").await.unwrap();
    assert_eq!(resolved.model_ref().provider_id, fallback.provider_id);
    assert_eq!(resolved.model_ref().id, fallback.id);

    // An explicitly selected session model is still required to exist.
    let error = models.resolve_for_session(Some(KEY), &catalog, "ses_1", Some(&configured), None, Kind::Primary, "build").await.unwrap_err();
    assert_eq!(error.to_string(), "Model unavailable: github-copilot/gpt-5.4");
}

#[tokio::test]
async fn an_available_configured_model_keeps_its_variant() {
    let home = tempfile::tempdir().unwrap();
    let models = models(home.path());
    let catalog = models.catalog_at(&[], Some(KEY)).await.unwrap();
    let available = catalog.select(None).expect("an available text model");
    let configured =
        ModelRef { id: available.id.clone(), provider_id: available.provider_id.clone(), variant: Some("default".into()) };
    let resolved = models.resolve_for_session(Some(KEY), &catalog, "ses_1", None, Some(&configured), Kind::Primary, "build").await.unwrap();
    assert_eq!(resolved.model_ref().id, available.id);
    assert_eq!(resolved.model_ref().variant.as_deref(), Some("default"));
}

fn three_models() -> Vec<Entry> {
    let models: serde_json::Map<_, _> = [("old", "2099-01"), ("middle", "2099-02"), ("new", "2099-03")]
        .into_iter()
        .map(|(id, released)| (id.to_string(), json!({"name": id, "releaseDate": released})))
        .collect();
    vec![Entry::document(
        None,
        Info::from_value(&json!({"providers": {"test": {
            "name": "Test",
            "package": "@opencode/ai/providers/openai-compatible",
            "settings": {"baseURL": "http://127.0.0.1:9/v1", "apiKey": "test"},
            "models": models,
        }}}))
        .unwrap(),
    )]
}

fn insert_session(db: &oc_storage::Database, id: &str, time: i64, model: &str, parent: Option<&str>) {
    let (provider, model) = model.split_once('/').unwrap();
    db.with(|c| {
        c.execute(
            "INSERT OR IGNORE INTO project (id, worktree, time_created, time_updated, sandboxes) VALUES ('default-model-project', '/default-model', 0, 0, '[]')",
            [],
        )?;
        c.execute(
            "INSERT INTO session_v2 (id, project_id, parent_id, slug, directory, version, model, time_created, time_updated) \
             VALUES (?1, 'default-model-project', ?2, ?1, '/default-model', 'test', ?3, ?4, ?4)",
            rusqlite::params![id, parent, json!({"providerID": provider, "id": model}).to_string(), time],
        )
    })
    .unwrap();
}

/// catalog.test.ts "defaults to the latest top-level session's model unless configured or unavailable" (2.4.5,
/// #68099).
#[tokio::test]
async fn defaults_to_the_latest_top_level_sessions_model_unless_configured_or_unavailable() {
    use oc_core::models::{default_model, recent_model};
    let home = tempfile::tempdir().unwrap();
    let models = models(home.path());
    let catalog = models.catalog_at(&three_models(), Some(KEY)).await.unwrap();
    let db = oc_storage::Database::memory().unwrap();
    let default = |configured: Option<&ModelRef>| default_model(&catalog, configured, recent_model(&db).as_ref()).map(|m| m.id.clone());

    insert_session(&db, "ses_root", 10, "test/middle", None);
    // A subagent session is newer but never picks the default.
    insert_session(&db, "ses_child", 20, "test/old", Some("ses_root"));
    assert_eq!(default(None).as_deref(), Some("middle"));

    insert_session(&db, "ses_unavailable", 30, "removed/model", None);
    assert_eq!(default(None).as_deref(), Some("new"));

    assert_eq!(default(Some(&model_ref("test", "old"))).as_deref(), Some("old"));

    // An archived session doesn't count either.
    db.with(|c| c.execute("UPDATE session_v2 SET time_archived = 40 WHERE id = 'ses_unavailable'", [])).unwrap();
    assert_eq!(default(None).as_deref(), Some("middle"));
}

/// `SessionRunnerModel.select` (2.4.5, #68099): a session without a model stays on the model its last step ran on,
/// while the catalog still offers it, instead of following a newer default mid-conversation.
#[tokio::test]
async fn a_session_without_a_model_stays_on_the_model_its_last_step_used() {
    use oc_core::models::{Fallbacks, selected_model};
    let home = tempfile::tempdir().unwrap();
    let models = models(home.path());
    let catalog = models.catalog_at(&three_models(), Some(KEY)).await.unwrap();
    let pick = |fallbacks: &Fallbacks, session: Option<&ModelRef>| selected_model(&catalog, session, None, fallbacks).map(|m| m.id);

    let ran = Fallbacks { last: Some(model_ref("test", "old")), recent: Some(model_ref("test", "middle")) };
    assert_eq!(pick(&ran, None).as_deref(), Some("old"));
    // The session's own model still wins.
    assert_eq!(pick(&ran, Some(&model_ref("test", "new"))).as_deref(), Some("new"));
    // A model the catalog no longer has falls back to the default.
    let gone = Fallbacks { last: Some(model_ref("removed", "model")), recent: Some(model_ref("test", "middle")) };
    assert_eq!(pick(&gone, None).as_deref(), Some("middle"));
    assert_eq!(pick(&Fallbacks::default(), None).as_deref(), Some("new"));

    // `Fallbacks::of` reads the latest assistant's model.
    let db = oc_storage::Database::memory().unwrap();
    insert_session(&db, "ses_1", 10, "test/new", None);
    db.with(|c| {
        for (id, seq, model) in [("msg_1", 1, "middle"), ("msg_2", 2, "old")] {
            c.execute(
                "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data) VALUES (?, 'ses_1', 'assistant', ?, 0, 0, ?)",
                rusqlite::params![id, seq, json!({"model": {"providerID": "test", "id": model}}).to_string()],
            )?;
        }
        Ok(())
    })
    .unwrap();
    let of = Fallbacks::of(&db, "ses_1");
    assert_eq!(of.last.map(|m| m.id).as_deref(), Some("old"));
    assert_eq!(of.recent.map(|m| m.id).as_deref(), Some("new"));
}
