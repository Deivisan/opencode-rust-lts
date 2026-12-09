//! The 2.4.3 catch-up of the terminal UI: the smaller fixes of #66795, #66813 and #66841, the interrupted prompt
//! taken back into the composer (#65505), and the transcript re-read that keeps the loaded history (#66035).

use super::tests::{app, app_new_designs, app_with_opts, render, render_buf, session};
use super::*;
use crate::keymap::Stroke;
use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use serde_json::json;
use super::catchup225_tests::{Handler, drive_until, flow};
use std::sync::Arc;

// ---- #65505: an early interrupt takes the prompt back ----------------------------------------------------------

/// A running session whose last prompt got `content` back so far (`session-interrupt-undo.test.tsx`).
fn running(a: &mut App, content: serde_json::Value) -> String {
    let sid = session(a);
    let msgs: Vec<Message> = serde_json::from_value(json!([
        { "id": "msg_ask", "type": "user", "text": "Reword this prompt", "time": { "created": 1 } },
        { "id": "msg_reply", "type": "assistant", "agent": "build", "model": { "providerID": "fixture", "id": "fixture" }, "time": { "created": 2 }, "content": content },
    ]))
    .unwrap();
    a.store.messages.insert(sid.clone(), msgs);
    a.store.active.insert(sid.clone(), true);
    sid
}

fn interrupt_routes() -> Handler {
    Arc::new(|method: &str, path: &str| match (method, path) {
        ("POST", p) if p.ends_with("/interrupt") => (200, json!({ "interrupted": true })),
        ("POST", p) if p.ends_with("/revert/stage") => (200, json!({ "data": { "messageID": "msg_ask" } })),
        _ => (204, serde_json::Value::Null),
    })
}

fn posts(log: &super::catchup225_tests::Log) -> Vec<String> {
    log.calls().into_iter().filter(|c| c.starts_with("POST")).map(|c| c.rsplit('/').next().unwrap().to_string()).collect()
}

async fn press_interrupt(a: &mut App) {
    assert!(a.running());
    a.on_key(Stroke::key("escape"));
    a.on_key(Stroke::key("escape"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interrupting_before_the_model_answers_with_text_or_a_tool_call_takes_the_prompt_back() {
    let (mut a, mut rx, log) = flow(interrupt_routes()).await;
    let sid = running(&mut a, json!([{ "type": "reasoning", "text": "Thinking it over" }]));
    press_interrupt(&mut a).await;
    drive_until(&mut a, &mut rx, 5000, |a| a.editor.text == "Reword this prompt").await;
    assert_eq!(a.editor.text, "Reword this prompt");
    assert_eq!(posts(&log), ["interrupt", "wait", "stage", "commit"]);
    // The revert leaves the files alone: the model called no tool.
    let stage = log.0.lock().unwrap().iter().find(|(_, p, _)| p.ends_with("/revert/stage")).map(|(_, _, b)| b.clone()).unwrap();
    assert_eq!(stage, json!({ "messageID": "msg_ask", "files": false }));
    assert!(log.calls().contains(&format!("POST /api/session/{sid}/revert/commit")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interrupting_after_the_model_answered_only_interrupts() {
    for content in [json!([{ "type": "text", "text": "Here you go" }]), json!([{ "type": "tool", "id": "t1", "name": "read", "state": { "status": "running", "input": {} } }])] {
        let (mut a, mut rx, log) = flow(interrupt_routes()).await;
        running(&mut a, content);
        press_interrupt(&mut a).await;
        drive_until(&mut a, &mut rx, 3000, |_| posts(&log).len() >= 2).await;
        // Let any further step run.
        drive_until(&mut a, &mut rx, 300, |_| false).await;
        assert_eq!(posts(&log), ["interrupt", "wait"]);
        assert_eq!(a.editor.text, "");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interrupting_with_a_draft_in_the_composer_only_interrupts() {
    let (mut a, mut rx, log) = flow(interrupt_routes()).await;
    running(&mut a, json!([]));
    for c in "something else".chars() {
        a.on_key(Stroke::key(&c.to_string()));
    }
    press_interrupt(&mut a).await;
    drive_until(&mut a, &mut rx, 3000, |_| !posts(&log).is_empty()).await;
    drive_until(&mut a, &mut rx, 300, |_| false).await;
    assert_eq!(posts(&log), ["interrupt"]);
    assert_eq!(a.editor.text, "something else");
}

fn joined(lines: &[String]) -> String {
    lines.join("\n")
}

fn click(a: &mut App, x: u16, y: u16) {
    for kind in [MouseEventKind::Down(MouseButton::Left), MouseEventKind::Up(MouseButton::Left)] {
        a.on_mouse(MouseEvent { kind, column: x, row: y, modifiers: KeyModifiers::NONE });
    }
}

fn at(lines: &[String], needle: &str) -> (u16, u16) {
    lines
        .iter()
        .enumerate()
        .find_map(|(y, l)| l.find(needle).map(|b| (crate::util::locale::width(&l[..b]) as u16, y as u16)))
        .unwrap_or_else(|| panic!("{needle:?} not on screen:\n{}", joined(lines)))
}

// ---- #66795: the shown permission stays until it is answered -------------------------------------------------

fn permission(id: &str, session: &str, command: &str) -> PermissionRequest {
    serde_json::from_value(json!({ "id": id, "sessionID": session, "action": "shell", "resources": [command] })).unwrap()
}

/// `session-permission-order.test.tsx`: a newer root request does not replace the shown subagent request.
#[test]
fn a_newer_root_permission_does_not_replace_the_shown_subagent_permission() {
    let mut a = app();
    let root = session(&mut a);
    a.store.remember(SessionInfo { id: "ses_child".into(), parent_id: Some(root.clone()), ..Default::default() });
    a.store.permissions.insert("ses_child".into(), vec![permission("per_child", "ses_child", "echo CHILD_FIRST")]);
    assert_eq!(a.active_permission().map(|p| p.id), Some("per_child".into()));
    assert!(joined(&render(&mut a, 100, 30)).contains("echo CHILD_FIRST"));
    // The root's own request would come first in the list, but the shown one stays.
    a.store.permissions.insert(root.clone(), vec![permission("per_root", &root, "echo ROOT_SECOND")]);
    let screen = joined(&render(&mut a, 100, 30));
    assert!(screen.contains("echo CHILD_FIRST") && !screen.contains("echo ROOT_SECOND"), "{screen}");
    // Answered: the next one shows.
    a.store.permissions.remove("ses_child");
    assert_eq!(a.active_permission().map(|p| p.id), Some("per_root".into()));
    assert!(joined(&render(&mut a, 100, 30)).contains("echo ROOT_SECOND"));
}

// ---- #66795: a session switched to a hidden agent reports it as current ------------------------------------

/// `local-selection.test.tsx` "a session switched to a hidden agent reports it as current without listing it".
#[test]
fn a_session_switched_to_a_hidden_agent_reports_it_as_current_without_listing_it() {
    let mut a = app();
    let sid = session(&mut a);
    a.store.location_mut("/work/proj").agents.as_mut().unwrap().push(AgentInfo { id: "helper".into(), name: "helper".into(), mode: "primary".into(), hidden: true, ..Default::default() });
    a.store.sessions.get_mut(&sid).unwrap().agent = Some("helper".into());
    assert_eq!(a.current_agent().map(|x| x.id), Some("helper".into()));
    assert_eq!(a.agents().iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), ["build", "plan"]);
    a.run_command("agent.cycle", None);
    assert_eq!(a.current_agent().map(|x| x.id), Some("build".into()));
}

// ---- #66795: stash keeps shell mode; the composer goes back to normal -------------------------------------

/// `stash-composer.test.tsx`: popping, or picking from the list, a stashed shell draft restores shell mode.
#[test]
fn a_stashed_shell_draft_comes_back_in_shell_mode() {
    let mut a = app();
    for c in "!echo pen".chars() {
        a.on_key(Stroke::key(&c.to_string()));
    }
    assert!(a.editor.shell);
    assert_eq!(a.editor.text, "echo pen");
    a.run_command("prompt.stash", None);
    assert_eq!((a.editor.text.as_str(), a.editor.shell), ("", false));
    a.run_command("prompt.stash.pop", None);
    assert_eq!((a.editor.text.as_str(), a.editor.shell), ("echo pen", true));
    a.run_command("prompt.stash", None);
    assert!(!a.editor.shell);
    a.run_command("prompt.stash.list", None);
    a.on_key(Stroke::key("return"));
    assert_eq!((a.editor.text.as_str(), a.editor.shell), ("echo pen", true));
}

// ---- #66795: the migration badge retries a server that is still starting ---------------------------------

fn migration_routes(responses: Vec<(u16, serde_json::Value)>, polls: Arc<std::sync::atomic::AtomicUsize>) -> Handler {
    Arc::new(move |_: &str, path: &str| {
        if path != "/api/experimental/migration/v1" {
            return (404, json!({}));
        }
        let n = polls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        responses[n.min(responses.len() - 1)].clone()
    })
}

fn starting() -> (u16, serde_json::Value) {
    (503, json!({ "code": "service_starting" }))
}

/// `migration-overlay.test.tsx`: transient failures are retried while the server boots; an `error` status fails at
/// once; 30 failures in a row end the polling with the error.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_migration_badge_retries_transient_failures_while_the_server_boots() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let interval = std::time::Duration::from_millis(1);
    // Retried, then completed: no toast.
    let polls = Arc::new(AtomicUsize::new(0));
    let (mut a, mut rx, _) = flow(migration_routes(vec![starting(), (500, json!({})), starting(), (200, json!({ "status": "completed" }))], polls.clone())).await;
    a.start_migration_poll_every(interval);
    drive_until(&mut a, &mut rx, 5000, |_| polls.load(Ordering::SeqCst) >= 4).await;
    drive_until(&mut a, &mut rx, 200, |_| false).await;
    assert_eq!(polls.load(Ordering::SeqCst), 4);
    assert!(a.toast.is_none());
    // An error status fails at once.
    let polls = Arc::new(AtomicUsize::new(0));
    let (mut a, mut rx, _) = flow(migration_routes(vec![starting(), (200, json!({ "status": "error", "error": "disk full" }))], polls.clone())).await;
    a.start_migration_poll_every(interval);
    drive_until(&mut a, &mut rx, 5000, |a| a.toast.is_some()).await;
    let toast = a.toast.clone().unwrap();
    assert_eq!((toast.title.as_deref(), toast.message.as_str()), (Some("Falha na migração de dados"), "disk full"));
    assert_eq!(polls.load(Ordering::SeqCst), 2);
    // A server that never finishes starting: 31 polls, then the failure.
    let polls = Arc::new(AtomicUsize::new(0));
    let (mut a, mut rx, _) = flow(migration_routes(vec![starting()], polls.clone())).await;
    a.start_migration_poll_every(interval);
    drive_until(&mut a, &mut rx, 10_000, |a| a.toast.is_some()).await;
    assert_eq!(a.toast.clone().unwrap().title.as_deref(), Some("Falha na migração de dados"));
    assert_eq!(polls.load(Ordering::SeqCst), 31);
    // A declared error (400) is not retried.
    let polls = Arc::new(AtomicUsize::new(0));
    let (mut a, mut rx, _) = flow(migration_routes(vec![(400, json!({ "_tag": "BadRequest", "message": "bad" }))], polls.clone())).await;
    a.start_migration_poll_every(interval);
    drive_until(&mut a, &mut rx, 5000, |a| a.toast.is_some()).await;
    assert_eq!(polls.load(Ordering::SeqCst), 1);
}

// ---- #66363: after connecting, the model picker lists every provider of the integration --------------------

#[test]
fn the_model_picker_after_connecting_lists_every_provider_of_the_integration() {
    for designs in [false, true] {
        let mut a = if designs { app_new_designs() } else { app() };
        let loc = a.store.location_mut("/work/proj");
        loc.integrations = Some(vec![json!({ "id": "opencode", "name": "OpenCode" })]);
        loc.providers = Some(vec![
            ProviderInfo { id: "anthropic".into(), name: "Anthropic".into(), ..Default::default() },
            ProviderInfo { id: "opencode".into(), name: "OpenCode Zen".into(), integration_id: Some("opencode".into()), ..Default::default() },
            ProviderInfo { id: "opencode-go".into(), name: "OpenCode Go".into(), integration_id: Some("opencode".into()), ..Default::default() },
        ]);
        let model = |provider: &str, id: &str, name: &str| ModelInfo { id: id.into(), provider_id: provider.into(), name: name.into(), status: "active".into(), enabled: true, ..Default::default() };
        loc.models = Some(vec![model("anthropic", "claude", "Claude Sonnet"), model("opencode", "zen-1", "Zen One"), model("opencode-go", "go-1", "Go One")]);
        a.open_model_dialog(Some("opencode".into()));
        let sel = a.dialogs.last().unwrap().clone();
        let crate::ui::dialog::Body::Select(sel) = &sel.body else { panic!() };
        assert_eq!(sel.title, "OpenCode", "designs {designs}");
        let titles: Vec<&str> = sel.options.iter().map(|o| o.title.as_str()).collect();
        assert!(titles.contains(&"Zen One") && titles.contains(&"Go One") && !titles.contains(&"Claude Sonnet"), "{titles:?}");
        // Without an integration: every model, titled "Selecionar modelo".
        a.dialogs.clear();
        a.open_model_dialog(None);
        let crate::ui::dialog::Body::Select(sel) = &a.dialogs.last().unwrap().body else { panic!() };
        assert_eq!(sel.title, "Selecionar modelo");
    }
}

// ---- #65906: the goal dialog scrolls ----------------------------------------------------------------------

/// `goal.test.tsx` "scrolls long goal content while keeping header and actions visible".
#[test]
fn a_long_goal_scrolls_while_the_header_and_actions_stay() {
    let objective = (1..=40).map(|i| format!("Step {i}: refactor module {i} and keep tests green.")).chain(["ENDMARKER".to_string()]).collect::<Vec<_>>().join(" ");
    for (w, h) in [(100, 30), (44, 24)] {
        let mut a = app_new_designs();
        let sid = session(&mut a);
        a.goal.session = Some(sid.clone());
        a.goal.goal = Some(super::goal::GoalState { id: "goal_1".into(), objective: objective.clone(), status: "active".into(), reason: Some("Waiting on test run".into()) });
        a.size = (w, h);
        a.goal_click();
        let top = joined(&render(&mut a, w, h));
        for want in ["Meta", "Step 1:", "pausar p", "limpar x"] {
            assert!(top.contains(want), "{want} ({w}x{h}):\n{top}");
        }
        assert!(!top.contains("ENDMARKER") && !top.contains("◎ Ativa"), "{top}");
        a.on_key(Stroke::key("down"));
        assert!(!joined(&render(&mut a, w, h)).contains("Step 1:"));
        a.on_key(Stroke::key("end"));
        let bottom = joined(&render(&mut a, w, h));
        for want in ["Meta", "ENDMARKER", "◎ Ativa", "Waiting on test run", "pausar p", "limpar x"] {
            assert!(bottom.contains(want), "{want} ({w}x{h}):\n{bottom}");
        }
        assert!(!bottom.contains("Step 1:"));
        a.on_key(Stroke::key("home"));
        let back = joined(&render(&mut a, w, h));
        assert!(back.contains("Step 1:") && !back.contains("ENDMARKER"));
        a.on_key(Stroke::key("escape"));
        assert!(a.dialogs.is_empty());
    }
}

// ---- #65903: Message Actions search in the title row -------------------------------------------------------

#[test]
fn message_actions_are_searched_in_the_title_row() {
    let mut a = app_new_designs();
    session(&mut a);
    a.on_click(crate::ui::text::Click::OpenMessage("msg_1".into()));
    let screen = joined(&render(&mut a, 100, 30));
    assert!(screen.contains("Buscar ações"), "{screen}");
    for c in "bifur".chars() {
        a.on_key(Stroke::key(&c.to_string()));
    }
    let screen = joined(&render(&mut a, 100, 30));
    assert!(screen.contains("Bifurcar") && !screen.contains("Reverter"), "{screen}");
}

// ---- #66841: URLs in user messages are links -----------------------------------------------------------

#[test]
fn url_ranges_trim_trailing_punctuation() {
    let ranges = |t: &str| crate::ui::text::url_ranges(t).into_iter().map(|(s, e, h)| (t[s..e].to_string(), h)).collect::<Vec<_>>();
    assert_eq!(ranges("see https://example.com/a)."), [("https://example.com/a".to_string(), "https://example.com/a".to_string())]);
    assert_eq!(ranges("(http://x.io/p?q=1&r=2]!, and ftp://no"), [("http://x.io/p?q=1&r=2".to_string(), "http://x.io/p?q=1&r=2".to_string())]);
    assert!(ranges("https:// nothing").is_empty());
    assert_eq!(ranges("a https://a.b \"https://c.d\""), [("https://a.b".into(), "https://a.b".into()), ("https://c.d".into(), "https://c.d".into())]);
}

/// `session-user-link.test.tsx`: a wrapped URL opens in full from any row without the message dialog; elsewhere a
/// click opens Message Actions.
#[test]
fn a_wrapped_url_in_a_user_message_opens_in_full_without_the_message_dialog() {
    let url = "https://example.com/some/really/long/path/segment/that/keeps/going/and/going/index.html?query=value&other=1";
    let mut a = app();
    let sid = session(&mut a);
    a.store.messages.insert(sid, serde_json::from_value(json!([{ "type": "user", "id": "msg_link_a", "text": format!("Read {url}. Then reply"), "time": { "created": 1 } }])).unwrap());
    let lines = render(&mut a, 64, 30);
    let (hx, hy) = at(&lines, "https://example");
    // (ocd wraps a long word by cells where OpenTUI also breaks after `/`; see R9.)
    let (tx, ty) = at(&lines, "query=value");
    assert!(ty > hy);
    // In `markdown.link`, underlined.
    let buf = render_buf(&mut a, 64, 30);
    let t = a.theme().clone();
    assert_eq!(buf[(hx, hy)].fg, t.markdown.link.tui());
    assert!(buf[(tx, ty)].modifier.contains(ratatui::style::Modifier::UNDERLINED));
    let (px, py) = at(&lines, ". Then reply");
    assert!(!buf[(px, py)].modifier.contains(ratatui::style::Modifier::UNDERLINED), "the period is plain");
    assert!(buf[(px.saturating_sub(1), py)].modifier.contains(ratatui::style::Modifier::UNDERLINED));
    super::commands::TEST_OPENED.with(|o| o.borrow_mut().clear());
    click(&mut a, tx, ty);
    click(&mut a, hx + 2, hy);
    assert_eq!(super::commands::TEST_OPENED.with(|o| o.borrow().clone()), [url, url]);
    assert!(a.dialogs.is_empty());
    let (rx, ry) = at(&lines, "Then reply");
    click(&mut a, rx + 2, ry);
    assert!(joined(&render(&mut a, 64, 30)).contains("Ações da mensagem"));
    assert_eq!(super::commands::TEST_OPENED.with(|o| o.borrow().len()), 2);
}

// ---- #66813: a running current row's spinner takes the current marker's color -------------------------------

#[test]
fn a_running_current_session_rows_spinner_takes_the_current_marker_color() {
    for designs in [false, true] {
        let mut a = if designs { app_new_designs() } else { app() };
        let sid = session(&mut a);
        a.store.location_mut("/work/proj").info = Some(LocationInfo {
            directory: "/work/proj".into(),
            project: ProjectRef { id: "prj_1".into(), directory: "/work/proj".into(), canonical: "/work/proj".into() },
        });
        a.store.sessions.get_mut(&sid).unwrap().project_id = "prj_1".into();
        a.store.remember(SessionInfo { id: "ses_other".into(), title: Some("Other work".into()), project_id: "prj_1".into(), location: LocationRef { directory: "/work/proj".into(), workspace_id: None }, ..Default::default() });
        a.store.active.insert(sid.clone(), true);
        a.store.active.insert("ses_other".into(), true);
        a.open_session_list();
        a.session_search.loading = false;
        a.refresh_session_list();
        // Select the other row, so the current one is neither active nor plain.
        let crate::ui::dialog::Body::Select(sel) = &a.dialogs.last().unwrap().body else { panic!() };
        let other = sel.visible().iter().position(|i| sel.options[*i].value == "ses_other").unwrap();
        if let Some(sel) = a.dialogs.last_mut().and_then(|d| d.sel()) {
            sel.selected = other;
        }
        let lines = render(&mut a, 100, 30);
        let buf = render_buf(&mut a, 100, 30);
        let (x, y) = at(&lines, "Fix parser bug");
        let t = a.theme().dialog().clone();
        let gutter = (0..x).rev().map(|cx| &buf[(cx, y)]).find(|c| c.symbol().trim() != "").expect("spinner");
        assert_eq!(gutter.fg, t.text.formfield.selected.tui(), "designs {designs}");
    }
}

// ---- #66795: `--prompt` fills one composer and is submitted once ---------------------------------------

fn prompt_routes(prompts: Arc<std::sync::Mutex<Vec<(String, String)>>>) -> Handler {
    Arc::new(move |method: &str, path: &str| {
        if method == "POST" && path == "/api/session" {
            return (200, json!({ "data": { "id": "ses_new", "location": { "directory": "/work/proj" }, "time": { "created": 0, "updated": 0 } } }));
        }
        if method == "POST" && path.ends_with("/prompt") {
            prompts.lock().unwrap().push((path.split('/').nth(3).unwrap_or("").to_string(), String::new()));
            return (200, json!({ "data": {} }));
        }
        if path.ends_with("/message") || path.ends_with("/inbox") || path.ends_with("/permission") {
            return (200, json!({ "data": [], "cursor": {} }));
        }
        (200, json!({ "data": null }))
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_startup_prompt_for_a_session_is_submitted_there_once_and_not_refilled_at_home() {
    let prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (base, mut rx, log) = flow(prompt_routes(prompts.clone())).await;
    let mut a = app_with_opts(json!({ "tabs": { "mode": "off" }, "animations": false, "experimental": { "new-designs": false } }), |o| {
        o.session = Some("ses_test".into());
        o.prompt = Some("STARTUP_ONCE".into());
    });
    a.client = base.client.clone();
    a.tx = base.tx.clone();
    drop(base);
    session(&mut a);
    a.tick();
    drive_until(&mut a, &mut rx, 3000, |_| !prompts.lock().unwrap().is_empty()).await;
    assert_eq!(prompts.lock().unwrap().iter().map(|(s, _)| s.as_str()).collect::<Vec<_>>(), ["ses_test"]);
    assert!(log.calls().contains(&"POST /api/session/ses_test/prompt".to_string()));
    a.navigate(Route::Home);
    a.tick();
    assert_eq!(a.editor.text, "");
    drive_until(&mut a, &mut rx, 200, |_| false).await;
    assert_eq!(prompts.lock().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_home_startup_prompt_waits_for_a_model_then_is_submitted_once() {
    let prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (base, mut rx, _) = flow(prompt_routes(prompts.clone())).await;
    let mut a = app_with_opts(json!({ "tabs": { "mode": "off" }, "animations": false, "experimental": { "new-designs": false } }), |o| o.prompt = Some("HOME_ONCE".into()));
    a.client = base.client.clone();
    a.tx = base.tx.clone();
    drop(base);
    assert_eq!(a.editor.text, "HOME_ONCE");
    // No model yet: nothing is sent.
    let models = a.store.location_mut("/work/proj").models.take();
    a.tick();
    drive_until(&mut a, &mut rx, 200, |_| false).await;
    assert!(prompts.lock().unwrap().is_empty());
    a.store.location_mut("/work/proj").models = models;
    a.tick();
    drive_until(&mut a, &mut rx, 3000, |_| !prompts.lock().unwrap().is_empty()).await;
    assert_eq!(prompts.lock().unwrap().len(), 1);
    a.navigate(Route::Home);
    a.tick();
    drive_until(&mut a, &mut rx, 200, |_| false).await;
    assert_eq!(a.editor.text, "");
    assert_eq!(prompts.lock().unwrap().len(), 1);
}

#[test]
fn a_startup_prompt_for_continue_waits_for_that_session() {
    let mut a = app_with_opts(json!({ "tabs": { "mode": "off" }, "animations": false }), |o| {
        o.continue_last = true;
        o.prompt = Some("LATER".into());
    });
    assert_eq!(a.editor.text, "");
    assert_eq!(a.startup_prompt.as_deref(), Some("LATER"));
    a.store.remember(SessionInfo { id: "ses_found".into(), ..Default::default() });
    a.navigate(Route::Session("ses_found".into()));
    a.seed_startup_prompt("ses_found");
    assert_eq!(a.editor.text, "LATER");
    assert_eq!(a.startup_submit, Some((Some("ses_found".into()), "LATER".into())));
    a.navigate(Route::Home);
    assert_eq!(a.editor.text, "");
}
