use oc_schema::event::{Delivery, ForkBoundary, ForkBoundaryType, InboxItem, SessionEvent};
use oc_schema::message::{AssistantContent, ToolState};
use oc_schema::types::*;
use oc_schema::{id, Message};
use oc_storage::projector::Committing;
use oc_storage::Database;
use serde_json::json;

fn commit(db: &Database, e: SessionEvent, created: u64) -> (String, i64) {
    let eid = id::event();
    let seq = db.commit_session_event(Committing { id: &eid, created, metadata: None, event: &e, media: false, part_rows: false }).unwrap();
    (eid, seq)
}

fn setup() -> (Database, String) {
    let db = Database::memory().unwrap();
    db.with(|c| {
        c.execute(
            "INSERT INTO project (id, worktree, time_created, time_updated, sandboxes) VALUES ('global', '/', 0, 0, '[]')",
            [],
        )
    })
    .unwrap();
    let sid = id::session();
    commit(
        &db,
        SessionEvent::Created {
            session_id: sid.clone(),
            project_id: "global".into(),
            location: LocationRef { directory: "/tmp/x".into(), workspace_id: None },
            subpath: None,
            parent_id: None,
            slug: "calm-otter".into(),
            title: None,
            agent: Some("build".into()),
            model: Some(ModelRef { id: "m".into(), provider_id: "p".into(), variant: None }),
            metadata: None,
            permissions: None,
            version: "2.0.26".into(),
        },
        1000,
    );
    (db, sid)
}

#[test]
fn fresh_database_has_all_migrations() {
    let db = Database::memory().unwrap();
    let n: i64 = db.with(|c| c.query_row("SELECT count(*) FROM migration", [], |r| r.get(0))).unwrap();
    assert_eq!(n, 74);
}

#[test]
fn full_turn_projects_messages() {
    let (db, sid) = setup();
    let info = db.session_get(&sid).unwrap().unwrap();
    assert_eq!(info.agent.as_deref(), Some("build"));
    assert_eq!(info.model.as_ref().unwrap().variant.as_deref(), Some("default"));

    let inbox = id::message();
    let (_, seq) = commit(
        &db,
        SessionEvent::InboxEnqueued {
            session_id: sid.clone(),
            inbox_id: inbox.clone(),
            item: InboxItem { kind: "user".into(), payload: json!({"text": "hi"}), delivery: Delivery::Queue },
        },
        1100,
    );
    assert_eq!(seq, 1);
    commit(&db, SessionEvent::InboxDelivered { session_id: sid.clone(), inbox_id: inbox.clone() }, 1200);
    let aid = id::message();
    let a = aid.clone();
    let s = sid.clone();
    let step = |e| commit(&db, e, 1300);
    step(SessionEvent::StepStarted {
        session_id: s.clone(),
        assistant_message_id: a.clone(),
        agent: "build".into(),
        model: ModelRef { id: "m".into(), provider_id: "p".into(), variant: None },
        snapshot: None,
        started: 1300,
    });
    step(SessionEvent::TextStarted { session_id: s.clone(), assistant_message_id: a.clone(), ordinal: 0 });
    step(SessionEvent::TextEnded {
        session_id: s.clone(),
        assistant_message_id: a.clone(),
        ordinal: 0,
        text: "Done.".into(),
        native: None,
    });
    step(SessionEvent::ToolInputStarted {
        session_id: s.clone(),
        assistant_message_id: a.clone(),
        id: "call_1".into(),
        name: "read".into(),
    });
    step(SessionEvent::ToolCalled {
        session_id: s.clone(),
        assistant_message_id: a.clone(),
        id: "call_1".into(),
        input: json!({"path": "a.ts"}).as_object().unwrap().clone(),
        executed: true,
        native: None,
    });
    step(SessionEvent::ToolSuccess {
        session_id: s.clone(),
        assistant_message_id: a.clone(),
        id: "call_1".into(),
        content: vec![ToolContent::Text { text: "ok".into() }],
        metadata: None,
        executed: false,
        native: None,
    });
    step(SessionEvent::StepEnded {
        session_id: s.clone(),
        assistant_message_id: a.clone(),
        finish: FinishReason::Stop,
        raw_finish: None,
        native: None,
        cost: 0.5,
        tokens: TokenUsage { input: 10, output: 2, reasoning: 0, cache: CacheUsage::default() },
        snapshot: None,
        files: None,
    });
    step(SessionEvent::ExecutionSucceeded { session_id: s.clone() });

    let msgs = db.session_messages(&sid).unwrap();
    let kinds: Vec<_> = msgs.iter().map(|(_, m)| m.kind()).collect();
    assert_eq!(kinds, vec!["user", "assistant", "idle"]);
    assert_eq!(msgs[0].1.id(), inbox);
    let Message::Assistant(asst) = &msgs[1].1 else { panic!() };
    assert_eq!(asst.finish, Some(FinishReason::Stop));
    assert!(matches!(&asst.content[0], AssistantContent::Text { text, .. } if text == "Done."));
    assert!(matches!(
        &asst.content[1],
        AssistantContent::Tool { executed: Some(true), state: ToolState::Completed { .. }, .. }
    ));
    let info = db.session_get(&sid).unwrap().unwrap();
    assert_eq!(info.cost, 0.5);
    assert_eq!(info.tokens.input, 10);
    assert_eq!(info.outcome, Some(Outcome::Succeeded));
    // stored data excludes id/type
    let data: String = db
        .with(|c| c.query_row("SELECT data FROM session_message WHERE type = 'user'", [], |r| r.get(0)))
        .unwrap();
    assert_eq!(data, r#"{"time":{"created":1200},"text":"hi"}"#);
}

// 2.5.1 (#69000, superseding a5bf17164): a committed revert rewinds the instruction fold to the surviving
// updates, keeping the baseline (and so the prompt cache). The state is cleared only when the revert removed
// the epoch start.
#[test]
fn committed_revert_keeps_instruction_baseline() {
    let through = |db: &Database, sid: &str| -> Option<i64> {
        db.with(|c| {
            use rusqlite::OptionalExtension;
            c.query_row("SELECT through_seq FROM instruction_state WHERE session_id = ?", [sid], |r| r.get(0)).optional()
        })
        .unwrap()
    };
    // (epoch_start, folded through, expected through after the revert at msg_b/seq 10)
    for (epoch_start, fold_through, expected) in [(0, 5, Some(5)), (0, 10, Some(0)), (0, 12, Some(0)), (11, 12, None)] {
        let (db, sid) = setup();
        db.with(|c| {
            for (id, seq) in [("msg_a", 3), ("msg_b", 10), ("msg_c", 14)] {
                c.execute(
                    "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data) VALUES (?, ?, 'user', ?, 0, 0, '{\"time\":{\"created\":0},\"text\":\"x\"}')",
                    rusqlite::params![id, sid, seq],
                )?;
            }
            c.execute(
                "INSERT INTO instruction_state (session_id, epoch_start, through_seq, initial_values, current_values) VALUES (?, ?, ?, '{}', '{}')",
                rusqlite::params![sid, epoch_start, fold_through],
            )
        })
        .unwrap();
        commit(&db, SessionEvent::RevertCommitted { session_id: sid.clone(), to: "msg_b".into() }, 2000);
        assert_eq!(through(&db, &sid), expected, "epoch {epoch_start} folded through {fold_through}");
        let left: i64 = db.with(|c| c.query_row("SELECT count(*) FROM session_message", [], |r| r.get(0))).unwrap();
        assert_eq!(left, 1);
    }
}

/// 2.5.1 (#69000): instruction notices carry the delta they applied (`instructionDelta` in the message
/// metadata), so the state at any message can be rebuilt: a committed revert refolds only the surviving
/// updates (keeping the baseline), and a fork seeds from the parent's state at its boundary — falling back
/// to the newest values, superseding the copied notices, when no history was copied.
#[test]
fn instruction_notices_carry_their_delta_for_rewind_and_fork() {
    let (db, sid) = setup();
    let state = |session: &str| -> (i64, i64, String, String) {
        db.with(|c| {
            c.query_row(
                "SELECT epoch_start, through_seq, initial_values, current_values FROM instruction_state WHERE session_id = ?",
                [session],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
        })
        .unwrap()
    };
    let updated = |delta: serde_json::Value, text: Option<&str>, created: u64| {
        commit(
            &db,
            SessionEvent::InstructionsUpdated {
                session_id: sid.clone(),
                delta: delta.as_object().unwrap().clone(),
                text: text.map(str::to_string),
            },
            created,
        )
    };
    // The initial values become the epoch baseline (no notice); each later update notices with its delta.
    let (_, first) = updated(json!({"test/context": "hash_one"}), None, 1100);
    let (eid_two, second) = updated(json!({"test/context": "hash_two"}), Some("two"), 1200);
    let (eid_three, third) = updated(json!({"test/context": "hash_three"}), Some("three"), 1300);
    let notice_two = id::message_from_event(&eid_two);
    let notice_three = id::message_from_event(&eid_three);
    assert_eq!(state(&sid), (first, third, r#"{"test/context":"hash_one"}"#.into(), r#"{"test/context":"hash_three"}"#.into()));

    let notice: String = db.with(|c| c.query_row("SELECT data FROM session_message WHERE seq = ?", [third], |r| r.get(0))).unwrap();
    let notice: serde_json::Value = serde_json::from_str(&notice).unwrap();
    assert_eq!(notice["metadata"]["instructionDelta"], json!({"test/context": "hash_three"}));

    // A fork before the third update starts from the parent's state at the boundary, not the newest values.
    let forked = id::session();
    commit(
        &db,
        SessionEvent::Forked {
            session_id: forked.clone(),
            parent_id: sid.clone(),
            boundary: ForkBoundary { kind: ForkBoundaryType::Before, message_id: notice_three.clone() },
            instructions: Some(json!({"test/context": "hash_three"}).as_object().unwrap().clone()),
            instruction_entries: None,
        },
        1400,
    );
    assert_eq!(state(&forked), (first, second, r#"{"test/context":"hash_one"}"#.into(), r#"{"test/context":"hash_two"}"#.into()));

    // A fork that copies no history falls back to the newest values as their own baseline.
    let empty_fork = id::session();
    commit(
        &db,
        SessionEvent::Forked {
            session_id: empty_fork.clone(),
            parent_id: sid.clone(),
            boundary: ForkBoundary { kind: ForkBoundaryType::Before, message_id: notice_two.clone() },
            instructions: Some(json!({"test/context": "hash_three"}).as_object().unwrap().clone()),
            instruction_entries: None,
        },
        1500,
    );
    assert_eq!(state(&empty_fork).2, r#"{"test/context":"hash_three"}"#);
    assert_eq!(state(&empty_fork).3, r#"{"test/context":"hash_three"}"#);

    // Reverting the third update away refolds to the second, keeping the baseline.
    commit(&db, SessionEvent::RevertCommitted { session_id: sid.clone(), to: notice_three }, 1600);
    assert_eq!(state(&sid), (first, second, r#"{"test/context":"hash_one"}"#.into(), r#"{"test/context":"hash_two"}"#.into()));
}

/// 2.4.3 (#65633, `SessionCwdStore`): `machines` keeps a session's cwd in its metadata under
/// `$opencode_experimental_cwd`. `Session.Info.metadata` never shows the key, whatever the flag says; a metadata update
/// keeps it; and a created event can't plant it.
#[test]
fn session_metadata_hides_the_experimental_cwd() {
    let (db, sid) = setup();
    let key = oc_storage::session::CWD_METADATA_KEY;
    let place = json!({ "absolute": "/work", "environment": { "id": "gpu" }, "extra": 1 });
    let stored = json!({ "a": 1, key: place }).to_string();
    db.with(|c| c.execute("UPDATE session_v2 SET metadata = ? WHERE id = ?", [&stored, &sid])).unwrap();
    let info = db.session_get(&sid).unwrap().unwrap();
    assert_eq!(serde_json::to_value(&info.metadata).unwrap(), json!({ "a": 1 }));

    let metadata = json!({ "b": 2 }).as_object().cloned().unwrap();
    commit(&db, SessionEvent::MetadataUpdated { session_id: sid.clone(), metadata }, 2000);
    let raw: String = db.with(|c| c.query_row("SELECT metadata FROM session_v2 WHERE id = ?", [&sid], |r| r.get(0))).unwrap();
    // The place is kept as `Environment.Place` decodes it.
    assert_eq!(serde_json::from_str::<serde_json::Value>(&raw).unwrap(), json!({ "b": 2, key: { "absolute": "/work", "environment": { "id": "gpu" } } }));
    assert_eq!(serde_json::to_value(&db.session_get(&sid).unwrap().unwrap().metadata).unwrap(), json!({ "b": 2 }));

    // Only the key left: no metadata at all.
    let only = json!({ key: { "absolute": "/w", "environment": { "id": "local" } } }).to_string();
    db.with(|c| c.execute("UPDATE session_v2 SET metadata = ? WHERE id = ?", [&only, &sid])).unwrap();
    assert_eq!(db.session_get(&sid).unwrap().unwrap().metadata, None);
    // An update without a cwd stored leaves the metadata as given.
    db.with(|c| c.execute("UPDATE session_v2 SET metadata = NULL WHERE id = ?", [&sid])).unwrap();
    let metadata = json!({ key: "planted" }).as_object().cloned().unwrap();
    commit(&db, SessionEvent::MetadataUpdated { session_id: sid.clone(), metadata }, 3000);
    let raw: Option<String> = db.with(|c| c.query_row("SELECT metadata FROM session_v2 WHERE id = ?", [&sid], |r| r.get(0))).unwrap();
    assert_eq!(raw, None);

    // A created event's metadata loses the key.
    let other = id::session();
    commit(
        &db,
        SessionEvent::Created {
            session_id: other.clone(),
            project_id: "global".into(),
            location: LocationRef { directory: "/tmp/y".into(), workspace_id: None },
            subpath: None,
            parent_id: None,
            slug: "quiet-heron".into(),
            title: None,
            agent: None,
            model: None,
            metadata: Some(json!({ "c": 3, key: { "absolute": "/x", "environment": { "id": "local" } } }).as_object().cloned().unwrap()),
            permissions: None,
            version: "2.4.3".into(),
        },
        4000,
    );
    let raw: String = db.with(|c| c.query_row("SELECT metadata FROM session_v2 WHERE id = ?", [&other], |r| r.get(0))).unwrap();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&raw).unwrap(), json!({ "c": 3 }));
}

fn step_started(db: &Database, sid: &str, aid: &str, created: u64) -> i64 {
    commit(
        db,
        SessionEvent::StepStarted {
            session_id: sid.into(),
            assistant_message_id: aid.into(),
            agent: "build".into(),
            model: ModelRef { id: "m".into(), provider_id: "p".into(), variant: None },
            snapshot: None,
            started: created,
        },
        created,
    )
    .1
}

fn step_failed(sid: &str, aid: &str, error: SessionError) -> SessionEvent {
    SessionEvent::StepFailed {
        session_id: sid.into(),
        assistant_message_id: aid.into(),
        error,
        finish: None,
        raw_finish: None,
        native: None,
        cost: None,
        tokens: None,
        snapshot: None,
        files: None,
    }
}

fn assistant(db: &Database, sid: &str, aid: &str) -> oc_schema::message::Assistant {
    let msgs = db.session_messages(sid).unwrap();
    msgs.into_iter()
        .find_map(|(_, m)| match m {
            Message::Assistant(a) if a.id == aid => Some(*a),
            _ => None,
        })
        .expect("the assistant message")
}

fn summary(db: &Database, sid: &str) -> (Option<String>, Option<i64>, Option<i64>) {
    db.with(|c| {
        c.query_row("SELECT idle_outcome, time_idle, time_busy FROM session_v2 WHERE id = ?", [sid], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
    })
    .unwrap()
}

// 2.4.5 (#68113): an assistant whose step never published a terminal settles with the execution, so a reload does
// not show it running forever.
#[test]
fn an_orphan_assistant_settles_when_the_execution_ends() {
    for (terminal, error) in [
        (SessionEvent::ExecutionInterrupted { session_id: String::new(), reason: oc_schema::event::InterruptReason::User }, None),
        (
            SessionEvent::ExecutionFailed { session_id: String::new(), error: SessionError::new("unknown", "boom") },
            Some(SessionError::new("unknown", "boom")),
        ),
    ] {
        let (db, sid) = setup();
        let aid = id::message();
        commit(&db, SessionEvent::ExecutionStarted { session_id: sid.clone() }, 1100);
        step_started(&db, &sid, &aid, 1200);
        let terminal = match terminal {
            SessionEvent::ExecutionInterrupted { reason, .. } => SessionEvent::ExecutionInterrupted { session_id: sid.clone(), reason },
            SessionEvent::ExecutionFailed { error, .. } => SessionEvent::ExecutionFailed { session_id: sid.clone(), error },
            _ => unreachable!(),
        };
        commit(&db, terminal, 2000);
        let a = assistant(&db, &sid, &aid);
        assert_eq!(a.time.completed, Some(2000));
        assert_eq!(a.finish, Some(FinishReason::Error));
        assert_eq!(a.error, Some(error.unwrap_or_else(|| SessionError::new("aborted", "Step interrupted"))));
        assert!(a.retry.is_none());
    }
}

// 2.4.5 (#68113): a late failure doesn't overwrite a step that already published its terminal.
#[test]
fn a_late_step_failure_keeps_the_completed_step() {
    let (db, sid) = setup();
    let aid = id::message();
    step_started(&db, &sid, &aid, 1200);
    commit(
        &db,
        SessionEvent::StepEnded {
            session_id: sid.clone(),
            assistant_message_id: aid.clone(),
            finish: FinishReason::Stop,
            raw_finish: None,
            native: None,
            cost: 0.0,
            tokens: TokenUsage::default(),
            snapshot: None,
            files: None,
        },
        1300,
    );
    commit(&db, step_failed(&sid, &aid, SessionError::new("aborted", "Step interrupted")), 1400);
    let a = assistant(&db, &sid, &aid);
    assert_eq!(a.time.completed, Some(1300));
    assert_eq!(a.finish, Some(FinishReason::Stop));
    assert!(a.error.is_none());

    // One for a message that is gone is dropped as well.
    commit(&db, step_failed(&sid, "msg_missing", SessionError::new("aborted", "Step interrupted")), 1500);
}

// session-projector.test.ts "drops the summary a committed revert removed every terminal message for" (#68100).
#[test]
fn a_committed_revert_drops_the_summary_it_removed_every_terminal_message_for() {
    let (db, sid) = setup();
    let boundary = id::message();
    commit(&db, SessionEvent::ExecutionStarted { session_id: sid.clone() }, 1500);
    step_started(&db, &sid, &boundary, 1600);
    commit(
        &db,
        SessionEvent::ExecutionInterrupted { session_id: sid.clone(), reason: oc_schema::event::InterruptReason::User },
        2000,
    );
    assert_eq!(summary(&db, &sid), (Some("interrupted".into()), Some(2000), Some(1500)));

    commit(&db, SessionEvent::RevertCommitted { session_id: sid.clone(), to: boundary }, 3000);
    assert!(db.session_messages(&sid).unwrap().is_empty());
    // A busy time with no terminal message left would keep reporting the session as running.
    assert_eq!(summary(&db, &sid), (None, None, None));
    assert_eq!(db.session_get(&sid).unwrap().unwrap().outcome, None);
}

// session-projector.test.ts "restores the summary of the newest terminal message a committed revert keeps" (#68100).
#[test]
fn a_committed_revert_restores_the_summary_of_the_newest_terminal_it_keeps() {
    let (db, sid) = setup();
    let first = id::message();
    commit(&db, SessionEvent::ExecutionStarted { session_id: sid.clone() }, 1000);
    step_started(&db, &sid, &first, 1001);
    commit(
        &db,
        SessionEvent::StepEnded {
            session_id: sid.clone(),
            assistant_message_id: first,
            finish: FinishReason::Stop,
            raw_finish: None,
            native: None,
            cost: 0.0,
            tokens: TokenUsage::default(),
            snapshot: None,
            files: None,
        },
        1005,
    );
    commit(&db, SessionEvent::ExecutionSucceeded { session_id: sid.clone() }, 1010);
    let boundary = id::message();
    commit(&db, SessionEvent::ExecutionStarted { session_id: sid.clone() }, 1500);
    step_started(&db, &sid, &boundary, 1600);
    commit(
        &db,
        SessionEvent::ExecutionInterrupted { session_id: sid.clone(), reason: oc_schema::event::InterruptReason::User },
        2000,
    );
    assert_eq!(summary(&db, &sid), (Some("interrupted".into()), Some(2000), Some(1500)));

    commit(&db, SessionEvent::RevertCommitted { session_id: sid.clone(), to: boundary }, 3000);
    // The busy time belonged to the reverted turn and cannot outlive the terminal it followed.
    assert_eq!(summary(&db, &sid), (Some("succeeded".into()), Some(1010), Some(1010)));
}

// 2.4.5: `session.tool.durable` records a running tool's durable data on its part; a tool that is no longer running
// keeps its state.
#[test]
fn a_durable_tool_event_sets_the_data_of_a_running_tool_only() {
    let (db, sid) = setup();
    let aid = id::message();
    step_started(&db, &sid, &aid, 1100);
    let called = |call: &str| SessionEvent::ToolCalled {
        session_id: sid.clone(),
        assistant_message_id: aid.clone(),
        id: call.into(),
        input: json!({"code": "1"}).as_object().unwrap().clone(),
        executed: true,
        native: None,
    };
    let durable = |call: &str, data: serde_json::Value| SessionEvent::ToolDurable {
        session_id: sid.clone(),
        assistant_message_id: aid.clone(),
        id: call.into(),
        data,
    };
    for call in ["call_1", "call_2"] {
        commit(&db, SessionEvent::ToolInputStarted {
            session_id: sid.clone(),
            assistant_message_id: aid.clone(),
            id: call.into(),
            name: "execute".into(),
        }, 1200);
        commit(&db, called(call), 1300);
    }
    commit(&db, durable("call_1", json!({"phase": "started", "job": "j1"})), 1400);
    commit(&db, SessionEvent::ToolSuccess {
        session_id: sid.clone(),
        assistant_message_id: aid.clone(),
        id: "call_2".into(),
        content: vec![ToolContent::Text { text: "ok".into() }],
        metadata: None,
        executed: true,
        native: None,
    }, 1500);
    commit(&db, durable("call_2", json!({"phase": "late"})), 1600);

    let asst = assistant(&db, &sid, &aid);
    let states: Vec<_> = asst
        .content
        .iter()
        .filter_map(|c| match c {
            AssistantContent::Tool { state, .. } => Some(state.clone()),
            _ => None,
        })
        .collect();
    assert!(
        matches!(&states[0], ToolState::Running { data: Some(d), .. } if d == &json!({"phase": "started", "job": "j1"}))
    );
    assert!(matches!(&states[1], ToolState::Completed { .. }));
    let encoded = serde_json::to_value(&states[1]).unwrap();
    assert!(encoded.get("data").is_none());
}
