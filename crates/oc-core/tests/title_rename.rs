//! `SessionTitle.generate` against a manual rename (2.4.5, #68122): a rename committed while a title is generated
//! wins, even one that keeps the same text; the generated title applies only over the title it was generated from.

use oc_core::{bus::Bus, session::{CreateInput, Sessions}};
use oc_schema::types::LocationRef;

async fn session() -> (Sessions, String, Option<String>, tempfile::TempDir) {
    let db = oc_storage::Database::memory().unwrap();
    let sessions = Sessions::new(Bus::new(db), "test");
    let dir = tempfile::tempdir().unwrap();
    let s = sessions
        .create(CreateInput {
            location: Some(LocationRef { directory: dir.path().display().to_string(), workspace_id: None }),
            ..Default::default()
        })
        .await
        .unwrap();
    (sessions, s.id, s.title, dir)
}

#[tokio::test]
async fn a_generated_title_applies_over_the_title_it_was_generated_from() {
    let (sessions, id, title, _dir) = session().await;
    let watch = sessions.watch_renames(&id);
    assert!(sessions.rename_generated(&id, "Generated", title.as_deref(), &watch).unwrap());
    assert_eq!(sessions.get(&id).unwrap().title.as_deref(), Some("Generated"));
    // The same title again changes nothing.
    let watch = sessions.watch_renames(&id);
    assert!(!sessions.rename_generated(&id, "Generated", Some("Generated"), &watch).unwrap());
}

#[tokio::test]
async fn a_manual_rename_during_generation_wins_even_with_the_same_text() {
    let (sessions, id, title, _dir) = session().await;
    let watch = sessions.watch_renames(&id);
    // The user renames the session to the title it already has while the title model runs.
    let same = title.clone().unwrap_or_default();
    sessions.rename(&id, &same).unwrap();
    assert!(!sessions.rename_generated(&id, "Generated", title.as_deref(), &watch).unwrap());
    assert_eq!(sessions.get(&id).unwrap().title, Some(same));

    // A rename to other text wins too, and a later generation starts from the new title.
    let watch = sessions.watch_renames(&id);
    sessions.rename(&id, "Mine").unwrap();
    assert!(!sessions.rename_generated(&id, "Generated", title.as_deref(), &watch).unwrap());
    assert_eq!(sessions.get(&id).unwrap().title.as_deref(), Some("Mine"));
    let watch = sessions.watch_renames(&id);
    assert!(sessions.rename_generated(&id, "Generated", Some("Mine"), &watch).unwrap());
}

#[tokio::test]
async fn a_rename_before_the_generation_started_does_not_block_it() {
    let (sessions, id, _title, _dir) = session().await;
    sessions.rename(&id, "Earlier").unwrap();
    let watch = sessions.watch_renames(&id);
    assert!(sessions.rename_generated(&id, "Generated", Some("Earlier"), &watch).unwrap());
    // A title that changed underneath without a rename event this watch saw (another process) is kept as well.
    let watch = sessions.watch_renames(&id);
    assert!(!sessions.rename_generated(&id, "Other", Some("Stale"), &watch).unwrap());
    assert_eq!(sessions.get(&id).unwrap().title.as_deref(), Some("Generated"));
}
