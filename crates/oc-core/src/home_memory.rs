//! The `opencode.home-memory` built-in plugin (`core/src/plugin/home-memory.ts`, 2.4.5, fixes in 2.4.6;
//! `home_memory` flag): a personal workspace shared by every project
//! (`<data>/files/{memory,memory/projects,docs,scripts}` and `<config>/skills`), offered as the `files` local
//! reference, and a daily maintenance session (archived and tagged, in the home directory) that reads the recent
//! top-level sessions across projects and tidies the workspace. The watermark commits only after a prompt is
//! accepted (`pending` remembers the prepared session across failures), each cycle prompts a fresh session, and
//! plugin setup never takes the maintenance lock (a tick prompting the home location activates it).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use oc_config::fold::ReferenceSource;
use oc_schema::message::AssistantContent;
use oc_schema::types::LocationRef;
use oc_schema::Message;
use serde_json::{json, Value};

use crate::app::App;
use crate::location::Location;

pub const PLUGIN_ID: &str = "opencode.home-memory";
/// The reference the workspace is offered as.
pub const REFERENCE: &str = "files";

const STATE: &str = "state/global";
const DAY: i64 = 24 * 60 * 60 * 1000;
const HOUR: Duration = Duration::from_secs(60 * 60);
const MESSAGE_LIMIT: usize = 4_000;
const MESSAGE_HEAD_LIMIT: usize = 1_500;
const MESSAGE_TAIL_LIMIT: usize = 2_500;
const SESSION_LIMIT: usize = 40_000;
const TOTAL_LIMIT: usize = 200_000;

/// The metadata key marking a session as home-memory maintenance (`MAINTENANCE_METADATA_KEY`): tagged sessions are
/// excluded from future transcripts by metadata alone, not only by the stored session id.
pub const MAINTENANCE_METADATA_KEY: &str = "homeMemoryMaintenance";

/// Whether the plugin runs at `location`: `home_memory` on, the plugin not removed by config.
pub fn active(app: &App, location: &Location) -> bool {
    app.plugins.builtin_enabled(&location.key, PLUGIN_ID) && oc_config::flag::enabled(&location.entries, "home_memory")
}

/// `<data>/files`
pub fn directory(global: &oc_util::Global) -> PathBuf {
    global.data.join("files")
}

/// `<config>/skills`
pub fn skills(global: &oc_util::Global) -> PathBuf {
    global.config.join("skills")
}

fn join(base: &Path, parts: &[&str]) -> String {
    let mut path = base.to_path_buf();
    for part in parts {
        path.push(part);
    }
    path.display().to_string()
}

/// The `files` reference's description.
pub fn description(directory: &Path, skills: &Path) -> String {
    [
        "Your personal workspace for helping this user across all projects and sessions. It persists between conversations and nothing in it is loaded automatically, so look here before asking the user something they may have told you before, and before redoing work.".to_string(),
        format!(
            "- {}: what you know about the user and want to remember: preferences, people, accounts, decisions, corrections they gave you. Notes that only apply to one project go in a folder per project, {}, named after the project. Rules every contributor should follow belong in the project's own AGENTS.md instead.",
            join(directory, &["memory"]),
            join(directory, &["memory", "projects", "<name>"])
        ),
        format!("- {}: documents you write or manage for the user.", join(directory, &["docs"])),
        format!("- {}: reusable scripts you build for recurring tasks.", join(directory, &["scripts"])),
        format!(
            "- {}: skills you write for the user's recurring workflows, one per {} in the standard SKILL.md format. They load automatically as available skills across sessions.",
            skills.display(),
            join(skills, &["<name>", "SKILL.md"])
        ),
        "Read, write, reorganize and delete anything in it whenever it helps. Keep files small and well named so grep finds them. Don't use it for throwaway scratch work.".to_string(),
    ]
    .join("\n")
}

/// The prompt of the daily maintenance session.
pub fn maintenance(directory: &Path, skills: &Path, transcripts: &str) -> String {
    let directory = directory.display();
    let skills = skills.display();
    format!(
        "Daily maintenance of your personal workspace. Nobody is watching; don't ask questions.

Your personal workspace is {directory}, with memory/ (including memory/projects/<name>/ for notes that only apply to one project), docs/ and scripts/ folders, plus the skills you wrote for the user in {skills}, one per <name>/SKILL.md, which load automatically. Below are the conversations the user had since the last run (user and assistant text only, long messages cut).

1. Pick up anything worth remembering that isn't saved yet: preferences, facts about the user and the people and things in their life, decisions, corrections, recurring tasks. Put details that only apply to one project in memory/projects/<name>/, a folder named after the project; each conversation's directory tells you which project it came from. Skip one-off details and anything already saved.
2. Update what changed and delete what's stale or wrong.
3. Reorganize: merge duplicates, split files that grew too big, rename unclear files, keep the layout easy to grep.
4. Keep skills accurate and working: fix steps, paths and commands that changed, and turn recurring workflows into skills.

Work only inside {directory} and {skills}. Finish with a short summary of what you added, changed and removed.

<conversations>
{transcripts}
</conversations>"
    )
}

/// The `files` reference (a local source with its description).
pub fn reference(global: &oc_util::Global) -> crate::reference::Info {
    let directory = directory(global);
    let description = description(&directory, &skills(global));
    crate::reference::Info {
        name: REFERENCE.into(),
        source: ReferenceSource::Local { path: directory.clone(), description: Some(description.clone()), hidden: None },
        description: Some(description),
        hidden: None,
        path: directory.display().to_string(),
    }
}

/// Creates the workspace folders and the skills folder.
pub fn prepare(global: &oc_util::Global) {
    let directory = directory(global);
    for target in [directory.join("memory"), directory.join("memory").join("projects"), directory.join("docs"), directory.join("scripts"), skills(global)] {
        if let Err(cause) = std::fs::create_dir_all(&target) {
            tracing::warn!(%cause, "failed to prepare files workspace folders");
            return;
        }
    }
}

fn len16(text: &str) -> usize {
    text.encode_utf16().count()
}

fn slice16(text: &str, start: usize, end: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    let end = end.min(units.len());
    String::from_utf16_lossy(&units[start.min(end)..end])
}

/// `cut`: a message over [`MESSAGE_LIMIT`] keeps its opening and its conclusion, the middle replaced by `[cut]`.
pub fn cut(text: &str) -> String {
    let length = len16(text);
    if length <= MESSAGE_LIMIT {
        return text.to_string();
    }
    format!("{}\n[cut]\n{}", slice16(text, 0, MESSAGE_HEAD_LIMIT), slice16(text, length - MESSAGE_TAIL_LIMIT, length))
}

/// One conversation for the maintenance prompt: user and assistant text, long messages cut, the newest
/// [`SESSION_LIMIT`] characters kept. Empty when the user said nothing.
pub fn transcript(title: &str, directory: &str, messages: &[Message]) -> String {
    let lines: Vec<String> = messages
        .iter()
        .filter_map(|message| match message {
            Message::User { text, .. } => Some(format!("user: {}", cut(text))),
            Message::Assistant(a) => {
                let text: String = a
                    .content
                    .iter()
                    .filter_map(|part| match part {
                        AssistantContent::Text { text, .. } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect();
                (!text.is_empty()).then(|| format!("assistant: {}", cut(&text)))
            }
            _ => None,
        })
        .collect();
    if !lines.iter().any(|line| line.starts_with("user: ")) {
        return String::new();
    }
    let body = lines.join("\n");
    let length = len16(&body);
    let body = if length > SESSION_LIMIT { slice16(&body, length - SESSION_LIMIT, length) } else { body };
    format!("<conversation title=\"{}\" directory=\"{}\">\n{body}\n</conversation>", title.replace('"', "'"), directory.replace('"', "'"))
}

/// `plugin:<hex>:state/global` in the KV store (`PluginHost.storage`).
fn state_key() -> String {
    format!("{}{STATE}", oc_plugin::storage::namespace(PLUGIN_ID))
}

/// The persisted tick state (`State`): the last completed maintenance session, the session prepared but not yet
/// prompted (`pending`, remembered so prompt failures don't orphan sessions), and the watermark.
#[derive(Debug, Clone, PartialEq)]
struct State {
    session: Option<String>,
    pending: Option<String>,
    last: i64,
}

/// `{ session?, pending?, last }`, or `None` when it does not decode.
fn decode_state(value: Option<Value>) -> Option<State> {
    let o = value?.as_object()?.clone();
    let last = o.get("last")?.as_f64().filter(|n| n.is_finite())? as i64;
    let id = |key: &str| match o.get(key) {
        None => Some(None),
        Some(Value::String(s)) if s.starts_with("ses") => Some(Some(s.clone())),
        Some(_) => None,
    };
    Some(State { session: id("session")?, pending: id("pending")?, last })
}

/// The state as stored: `session`/`pending` present only when set, then `last` (schema field order).
fn state_value(session: Option<&str>, pending: Option<&str>, last: i64) -> Value {
    let mut state = serde_json::Map::new();
    if let Some(session) = session {
        state.insert("session".into(), json!(session));
    }
    if let Some(pending) = pending {
        state.insert("pending".into(), json!(pending));
    }
    state.insert("last".into(), json!(last));
    Value::Object(state)
}

/// Whether the metadata tags the session as home-memory maintenance (`isMaintenanceSession`).
pub fn is_maintenance_session(metadata: Option<&serde_json::Map<String, Value>>) -> bool {
    metadata.is_some_and(|m| m.get(MAINTENANCE_METADATA_KEY) == Some(&Value::Bool(true)))
}

/// Whether a tick failure is an interrupt (`Cause.hasInterrupts` upstream): the codebase's interrupt marker
/// anywhere in the error chain. Interrupts are not logged as maintenance failures.
fn is_interrupt(cause: &anyhow::Error) -> bool {
    cause.chain().any(|e| e.downcast_ref::<crate::compaction::Interrupted>().is_some())
}

/// The recent top-level sessions' transcripts since `since`, the stored maintenance session and every session
/// tagged as one excluded.
pub fn collect(app: &App, since: i64, exclude: Option<&str>) -> String {
    let sessions: Vec<(String, Option<String>, String, i64, Option<String>)> = app
        .db
        .with(|c| {
            let mut s = c.prepare(
                "SELECT id, title, directory, time_updated, metadata FROM session_v2 WHERE parent_id IS NULL ORDER BY time_updated DESC, id DESC LIMIT 100",
            )?;
            s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?.collect()
        })
        .unwrap_or_default();
    let mut all = String::new();
    let mut length = 0;
    for (id, title, directory, updated, metadata) in sessions {
        let tagged = metadata.as_deref().and_then(|m| serde_json::from_str::<Value>(m).ok()).and_then(|v| v.as_object().cloned());
        if Some(id.as_str()) == exclude || is_maintenance_session(tagged.as_ref()) || updated <= since {
            continue;
        }
        let Ok(messages) = crate::history::load(&app.db, &id, crate::history::Boundary::Latest) else { continue };
        let section = transcript(title.as_deref().unwrap_or(&id), &directory, &messages);
        if section.is_empty() {
            continue;
        }
        let size = len16(&section);
        if length + size > TOTAL_LIMIT {
            continue;
        }
        all.push_str(&section);
        all.push_str("\n\n");
        length += size + 2;
    }
    all.trim().to_string()
}

/// The maintenance session for this run (`prepareMaintenanceSession`): the pending one from a failed prompt
/// (archived again if needed), or a new archived, tagged one in the home directory. Each completed cycle's
/// session is left behind, tagged so `collect` excludes it by metadata.
async fn prepare_maintenance_session(app: &App, pending: Option<&str>) -> anyhow::Result<String> {
    if let Some(id) = pending
        && let Ok(found) = app.sessions.get(id)
    {
        if found.time.archived.is_none() {
            app.sessions.archive(id)?;
        }
        return Ok(found.id);
    }
    let mut metadata = serde_json::Map::new();
    metadata.insert(MAINTENANCE_METADATA_KEY.into(), Value::Bool(true));
    let created = app
        .sessions
        .create(crate::session::CreateInput {
            title: Some("Memory maintenance".into()),
            location: Some(LocationRef { directory: app.global.home.display().to_string(), workspace_id: None }),
            metadata: Some(metadata),
            ..Default::default()
        })
        .await?;
    app.sessions.archive(&created.id)?;
    Ok(created.id)
}

/// One tick: the first run only marks where to start; after a day, the conversations since the last run go to the
/// maintenance session as a queued prompt.
pub async fn tick(app: &App, now: i64) -> anyhow::Result<()> {
    let key = state_key();
    let Some(state) = decode_state(app.db.kv_get(&key)?) else {
        return app.db.kv_set(&key, &json!({ "last": now }));
    };
    if now - state.last < DAY {
        return Ok(());
    }
    let transcripts = collect(app, state.last, state.session.as_deref());
    if transcripts.is_empty() {
        return app.db.kv_set(&key, &state_value(state.session.as_deref(), state.pending.as_deref(), now));
    }
    let session = prepare_maintenance_session(app, state.pending.as_deref()).await?;
    // Remember an unprompted session without advancing `last`, so repeated prompt failures don't orphan sessions:
    // the retry reuses `pending` instead of creating (and abandoning) a new one each time.
    if state.pending.as_deref() != Some(session.as_str()) {
        app.db.kv_set(&key, &state_value(state.session.as_deref(), Some(&session), state.last))?;
    }
    let text = maintenance(&directory(&app.global), &skills(&app.global), &transcripts);
    app.sessions
        .prompt(&session, crate::session::PromptInput { text, delivery: Some(oc_schema::event::Delivery::Queue), ..Default::default() })
        .await?;
    // Commit the watermark and clear `pending` only after the prompt is accepted.
    app.db.kv_set(&key, &state_value(Some(&session), None, now))?;
    if let Some(coordinator) = app.coordinator.get() {
        coordinator.wake(&session, crate::inbox::Scope::Input);
    }
    Ok(())
}

/// The hourly tick, run while some loaded location has the plugin active.
#[derive(Default)]
pub struct HomeMemory {
    running: AtomicBool,
    /// Serializes maintenance (`lockFor(directory)`).
    lock: tokio::sync::Mutex<()>,
}

impl HomeMemory {
    /// Prepares the workspace for a location where the plugin is active, and starts the hourly tick unless it runs.
    /// `active` says whether any loaded location still has it; the tick stops when none does.
    pub fn activate(app: &Arc<App>, active: impl Fn() -> bool + Send + Sync + 'static) {
        // Plugin setup must not take the maintenance lock: a tick holding it prompts the home location, whose
        // activation would wait on it (the upstream deadlock). `prepare` takes no lock; only the tick is serialized.
        prepare(&app.global);
        if app.home_memory.running.swap(true, Ordering::SeqCst) {
            return;
        }
        let weak: Weak<App> = Arc::downgrade(app);
        tokio::spawn(async move {
            loop {
                let Some(app) = weak.upgrade() else { return };
                if !active() {
                    app.home_memory.running.store(false, Ordering::SeqCst);
                    return;
                }
                {
                    let _guard = app.home_memory.lock.lock().await;
                    if let Err(cause) = tick(&app, oc_storage::db::now_ms()).await
                        && !is_interrupt(&cause)
                    {
                        tracing::warn!(cause = %cause, "memory maintenance failed");
                    }
                }
                drop(app);
                tokio::time::sleep(HOUR).await;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_decodes_like_upstream() {
        let bare = State { session: None, pending: None, last: 5 };
        assert_eq!(decode_state(Some(json!({"last": 5}))), Some(bare));
        assert_eq!(
            decode_state(Some(json!({"session": "ses_a", "last": 5}))),
            Some(State { session: Some("ses_a".into()), pending: None, last: 5 })
        );
        assert_eq!(
            decode_state(Some(json!({"pending": "ses_b", "last": 5}))),
            Some(State { session: None, pending: Some("ses_b".into()), last: 5 })
        );
        assert_eq!(
            decode_state(Some(json!({"session": "ses_a", "pending": "ses_b", "last": 5}))),
            Some(State { session: Some("ses_a".into()), pending: Some("ses_b".into()), last: 5 })
        );
        // An invalid id in either slot fails the whole decode, as the schema does.
        assert_eq!(decode_state(Some(json!({"session": "x", "last": 5}))), None);
        assert_eq!(decode_state(Some(json!({"pending": "x", "last": 5}))), None);
        assert_eq!(decode_state(Some(json!({"pending": 5, "last": 5}))), None);
        assert_eq!(decode_state(Some(json!({}))), None);
        assert_eq!(decode_state(None), None);
    }

    #[test]
    fn state_values_carry_pending_until_the_commit_clears_it() {
        // Preparing a session records `pending` without advancing `last`…
        assert_eq!(
            state_value(Some("ses_a"), Some("ses_b"), 5),
            json!({"session": "ses_a", "pending": "ses_b", "last": 5})
        );
        // …and the commit after an accepted prompt stores the session, clears `pending`, advances `last`.
        assert_eq!(state_value(Some("ses_b"), None, 9), json!({"session": "ses_b", "last": 9}));
        assert_eq!(state_value(None, None, 9), json!({"last": 9}));
        // Round-trips through the decoder.
        assert_eq!(
            decode_state(Some(state_value(Some("ses_a"), Some("ses_b"), 5))),
            Some(State { session: Some("ses_a".into()), pending: Some("ses_b".into()), last: 5 })
        );
    }

    #[test]
    fn identifies_tagged_maintenance_sessions() {
        let tagged: serde_json::Map<String, Value> = serde_json::from_value(json!({ MAINTENANCE_METADATA_KEY: true })).unwrap();
        let untagged: serde_json::Map<String, Value> = serde_json::from_value(json!({ MAINTENANCE_METADATA_KEY: false })).unwrap();
        let other: serde_json::Map<String, Value> = serde_json::from_value(json!({ "cwd": "elsewhere" })).unwrap();
        assert!(is_maintenance_session(Some(&tagged)));
        assert!(!is_maintenance_session(Some(&untagged)));
        assert!(!is_maintenance_session(Some(&other)));
        assert!(!is_maintenance_session(None));
    }

    #[test]
    fn cuts_long_messages_keeping_head_and_tail() {
        assert_eq!(cut("abc"), "abc");
        let at_limit = "x".repeat(MESSAGE_LIMIT);
        assert_eq!(cut(&at_limit), at_limit);
        // "preserves both the opening and conclusion when cutting long messages"
        let long = format!("OPENING_SENTENCE_{}_FINAL_CONCLUSION", "x".repeat(5_000));
        let result = cut(&long);
        assert!(result.contains("OPENING_SENTENCE_"), "{result}");
        assert!(result.contains("\n[cut]\n"), "{result}");
        assert!(result.contains("_FINAL_CONCLUSION"), "{result}");
        assert!(result.len() < long.len());
        // Exactly the head and tail limits survive.
        let shaped = format!("{}{}{}", "h".repeat(MESSAGE_HEAD_LIMIT), "m".repeat(3_000), "t".repeat(MESSAGE_TAIL_LIMIT));
        assert_eq!(cut(&shaped), format!("{}\n[cut]\n{}", "h".repeat(MESSAGE_HEAD_LIMIT), "t".repeat(MESSAGE_TAIL_LIMIT)));
    }

    #[test]
    fn interrupts_are_not_tick_failures() {
        let interrupted: anyhow::Error = crate::compaction::Interrupted.into();
        assert!(is_interrupt(&interrupted));
        assert!(!is_interrupt(&anyhow::anyhow!("prompt failed")));
    }
}
