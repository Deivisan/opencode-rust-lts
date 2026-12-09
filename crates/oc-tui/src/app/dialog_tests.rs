//! Dialog layout (2.1's shared `DialogLayout`) and the 2.1 TUI quick wins, checked against
//! upstream 2.1.4 screen captures at 100x30.

use super::tests::{app, render, session};
use super::*;
use crate::keymap::Stroke;
use serde_json::json;

fn row<'a>(lines: &'a [String], needle: &str) -> &'a str {
    lines.iter().find(|l| l.contains(needle)).map(|s| s.as_str()).unwrap_or_else(|| panic!("no row with {needle:?}:\n{}", lines.join("\n")))
}

fn col(line: &str, needle: &str) -> usize {
    let byte = line.find(needle).unwrap_or_else(|| panic!("{needle:?} not in {line:?}"));
    crate::util::locale::width(&line[..byte])
}

/// The cells of a row under a medium dialog (x = 20..80 at 100 columns).
fn inside(line: &str) -> String {
    line.chars().skip(20).take(60).collect()
}

fn clipboard() -> Option<String> {
    crate::clipboard::TEST_CLIPBOARD.with(|c| c.borrow().clone())
}

#[test]
fn help_and_alert_use_the_dialog_inset() {
    let mut a = app();
    a.run_command("help.show", None);
    let lines = render(&mut a, 100, 30);
    // Medium dialog at x=20: title and body at the inset of 3, `esc/enter` and `ok` end 3 cells in.
    let title = row(&lines, "Ajuda");
    assert_eq!(col(title, "Ajuda"), 23);
    assert_eq!(col(title, "esc/enter") + 9, 77);
    assert_eq!(col(row(&lines, "Pressione ctrl+p"), "Pressione"), 23);
    let ok = row(&lines, " ok");
    assert_eq!(col(ok, "ok") + 2 + 3, 77, "{ok:?}");
    // Header, blank, two text rows, blank, button.
    let y = lines.iter().position(|l| l.contains("esc/enter")).unwrap();
    assert!(lines[y + 1].trim().is_empty());
    assert!(lines[y + 2].contains("Pressione ctrl+p"));
    assert!(lines[y + 3].contains("qualquer contexto."));
    assert!(lines[y + 4].trim().is_empty());
    assert!(lines[y + 5].contains("ok"));
}

#[test]
fn debug_dialog_footer_and_copy() {
    let mut a = app();
    let _ = render(&mut a, 100, 30);
    a.run_command("opencode.debug", None);
    let lines = render(&mut a, 100, 30);
    let joined = lines.join("\n");
    // Large dialog at x=6: rows at the inset of 3, labels padded to 10 plus a gap.
    assert_eq!(col(row(&lines, "Debug"), "Debug"), 9);
    assert!(contains(&lines, "Versão     2.0.26 (test)"), "{joined}");
    assert!(contains(&lines, "ID da sessão n/a"), "{joined}");
    assert!(contains(&lines, "Modelo     anthropic/claude-sonnet"), "{joined}");
    let footer = row(&lines, "Compartilhe isto ao reportar um problema.");
    assert_eq!(col(footer, "Compartilhe"), 9);
    assert_eq!(col(footer, "copiar enter") + "copiar enter".len(), 94 - 3, "{footer:?}");
    crate::clipboard::TEST_CLIPBOARD.with(|c| *c.borrow_mut() = None);
    a.on_key(Stroke::key("return"));
    assert!(clipboard().is_some_and(|t| t.starts_with("Versão: 2.0.26 (test)\nData: ")), "{:?}", clipboard());
    assert_eq!(a.toast.as_ref().map(|t| t.message.as_str()), Some("Informações de debug copiadas para a área de transferência"));
    let lines = render(&mut a, 100, 30);
    assert!(contains(&lines, "✓ copiado enter"), "{}", lines.join("\n"));
    assert_eq!(a.dialogs.len(), 1);
}

fn contains(lines: &[String], needle: &str) -> bool {
    lines.iter().any(|l| l.contains(needle))
}

#[test]
fn select_rows_and_footer_line_up_at_the_list_inset() {
    let mut a = app();
    a.run_command("opencode.settings", None);
    let lines = render(&mut a, 100, 30);
    // Title, rows and footer at x+4; the current marker takes the gutter at x+2.
    assert_eq!(col(row(&lines, "Configurações"), "Configurações"), 24);
    let theme = row(&lines, "Tema");
    assert_eq!(col(theme, "●"), 22, "{theme:?}");
    assert_eq!(col(theme, "Tema"), 24);
    // Footers end at the row padding (x + w - 4).
    assert_eq!(col(theme, "opencode") + "opencode".len(), 76, "{theme:?}");
    assert_eq!(col(row(&lines, "Modo de cor"), "Modo de cor"), 24);
    // Hints read label first, not bold.
    let hint = row(&lines, "alterar ←/→");
    assert_eq!(col(hint, "alterar"), 24);
    // Animations shows the setting's own default (off) and highlights has a row in Alerts.
    assert!(row(&lines, "Animações").ends_with("não"), "{}", lines.join("\n"));
    let keys: Vec<&str> = commands::settings().iter().map(|s| s.2).collect();
    let volume = keys.iter().position(|k| *k == "attention.volume").unwrap();
    assert_eq!(keys[volume + 1], "highlights");
}

#[test]
fn tab_no_longer_focuses_dialog_actions() {
    let mut a = app();
    session(&mut a);
    a.run_command("session.list", None);
    let before = a.dialogs.last().cloned().unwrap();
    a.on_key(Stroke::key("tab"));
    let after = a.dialogs.last().cloned().unwrap();
    match (&before.body, &after.body) {
        (crate::ui::dialog::Body::Select(x), crate::ui::dialog::Body::Select(y)) => assert_eq!(x.selected, y.selected),
        _ => panic!("not a select"),
    }
    let lines = render(&mut a, 100, 30);
    assert!(contains(&lines, "apagar ctrl+d  renomear ctrl+r"), "{}", lines.join("\n"));
}

fn model(provider: &str, id: &str, name: &str, free: bool) -> ModelInfo {
    let mut v = json!({ "id": id, "providerID": provider, "name": name, "status": "active", "enabled": true });
    if free {
        v["cost"] = json!([{ "input": 0, "output": 0 }]);
    } else {
        v["cost"] = json!([{ "input": 3, "output": 15 }]);
    }
    serde_json::from_value(v).unwrap()
}

#[test]
fn models_open_on_the_current_model_in_server_order() {
    let mut a = app();
    let loc = a.store.location_mut("/work/proj");
    loc.models =
        Some(vec![model("mock", "m1", "Mock One", false), model("opencode", "pickle", "Big Pickle", true), model("opencode", "zeta", "Zeta Free", true), model("opencode", "alpha", "Alpha", false)]);
    // 2.4.1 (#65793): a listed provider with models beyond OpenCode's counts as connected, so only OpenCode is listed.
    loc.providers = Some(vec![ProviderInfo { id: "opencode".into(), name: "OpenCode".into(), ..Default::default() }]);
    a.default_model = Some(ModelRef { provider_id: "mock".into(), id: "m1".into(), variant: None });
    a.run_command("model.list", None);
    let lines = render(&mut a, 100, 30);
    let joined = lines.join("\n");
    // Nothing connected: no provider groups; free models first, otherwise the server's order.
    let order: Vec<usize> = ["Big Pickle", "Zeta Free", "Mock One", "Alpha"].iter().map(|n| lines.iter().position(|l| l.contains(n)).unwrap()).collect();
    assert!(order.windows(2).all(|w| w[0] < w[1]), "{joined}");
    assert!(contains(&lines, "● Mock One"), "{joined}");
    // 2.2.7 (#62244): favorites work without a connection too.
    assert!(contains(&lines, "Ver todas as integrações ctrl+a  Favoritar ctrl+f"), "{joined}");
    let sel = a.dialogs.last_mut().unwrap().sel().unwrap().selected_value();
    assert_eq!(sel.as_deref(), Some("mock/m1"));
    // A connection groups by provider (opencode first) and offers favorites.
    a.close_dialog();
    a.store.location_mut("/work/proj").integrations = Some(vec![json!({ "id": "mock", "connections": [{ "id": "c1" }] })]);
    a.store.location_mut("/work/proj").providers = Some(vec![ProviderInfo { id: "mock".into(), name: "Mock".into(), ..Default::default() }]);
    a.run_command("model.list", None);
    let lines = render(&mut a, 100, 40);
    let joined = lines.join("\n");
    assert!(contains(&lines, "Conectar integração ctrl+a  Favoritar ctrl+f"), "{joined}");
    let order: Vec<usize> = ["opencode", "Big Pickle", "Zeta Free", "Alpha", "Mock", "Mock One"]
        .iter()
        .map(|n| lines.iter().position(|l| inside(l).trim_start().trim_start_matches('●').trim_start().starts_with(n)).unwrap_or_else(|| panic!("{n}: {joined}")))
        .collect();
    assert!(order.windows(2).all(|w| w[0] < w[1]), "{joined}");
}

#[test]
fn copy_copies_the_last_assistant_message() {
    let mut a = app();
    let sid = session(&mut a);
    let slash: Vec<String> = a.commands().iter().filter(|c| c.slash == Some("copy")).map(|c| c.id.clone()).collect();
    assert_eq!(slash, vec!["messages.copy".to_string()]);
    crate::clipboard::TEST_CLIPBOARD.with(|c| *c.borrow_mut() = None);
    a.run_command("messages.copy", None);
    assert_eq!(clipboard().as_deref(), Some("I fixed the **bug**.\n\n- updated parser\n- added test"));
    let t = a.toast.clone().unwrap();
    assert_eq!((t.variant.as_str(), t.message.as_str()), ("success", "Mensagem copiada para a área de transferência!"));
    // A later completed compaction with a summary wins.
    let msgs = a.store.messages.get_mut(&sid).unwrap();
    msgs.push(serde_json::from_value(json!({"id":"msg_4","type":"compaction","status":"completed","reason":"manual","summary":"  Summary text \n","time":{"created":80000}})).unwrap());
    a.toast = None;
    a.run_command("messages.copy", None);
    assert_eq!(clipboard().as_deref(), Some("Summary text"));
    // An assistant message without text parts.
    msgs_push(&mut a, &sid, json!({"id":"msg_5","type":"assistant","time":{"created":90000},"content":[{"type":"reasoning","text":"hmm","time":{"created":1}}]}));
    a.toast = None;
    a.toast_queue.clear();
    a.run_command("messages.copy", None);
    let t = a.toast.clone().unwrap();
    assert_eq!((t.variant.as_str(), t.message.as_str()), ("error", "Nenhum texto na última mensagem do assistente"));
    // Multiple text parts join with a newline.
    let m: Message = serde_json::from_value(json!({"id":"msg_6","type":"assistant","time":{"created":1},"content":[{"type":"text","text":"a "},{"type":"text","text":" b"}]})).unwrap();
    assert_eq!(commands::last_assistant_text(&[m], None).as_deref(), Some("a \n b"));
    assert_eq!(commands::last_assistant_text(&[], None), None);
}

fn msgs_push(a: &mut App, sid: &str, v: serde_json::Value) {
    a.store.messages.get_mut(sid).unwrap().push(serde_json::from_value(v).unwrap());
}

#[test]
fn session_sharing_is_gone() {
    let mut a = app();
    session(&mut a);
    assert!(!a.commands().iter().any(|c| c.id == "session.share" || c.slash == Some("share")));
    let desc = crate::keymap::defs::DEFINITIONS.iter().find(|d| d.0 == "session.share").map(|d| d.2);
    assert_eq!(desc, Some("Obsoleto: o compartilhamento de sessões foi removido"));
    a.on_key(Stroke::ctrl("p"));
    let lines = render(&mut a, 100, 60);
    assert!(!contains(&lines, "Share session"), "{}", lines.join("\n"));
}

#[test]
fn slash_menu_opens_only_at_the_start() {
    let mut a = app();
    for c in "hi /mod".chars() {
        a.on_key(Stroke::key(&c.to_string()));
    }
    assert!(a.autocomplete.is_none());
    let mut a = app();
    a.on_key(Stroke::key("/"));
    assert_eq!(a.autocomplete.as_ref().map(|x| x.mode.as_str()), Some("command"));
}

#[test]
fn locale_number_never_shows_1000k() {
    assert_eq!(crate::util::locale::number(999_949.0), "999.9K");
    assert_eq!(crate::util::locale::number(999_950.0), "1.0M");
}

#[test]
fn export_options_legacy_layout() {
    let mut a = app();
    session(&mut a);
    a.run_command("session.export", None);
    let lines = render(&mut a, 100, 30);
    let joined = lines.join("\n");
    let y = lines.iter().position(|l| l.contains("Exportar sessão")).unwrap();
    assert_eq!(col(&lines[y], "Exportar sessão"), 23);
    assert_eq!(col(&lines[y + 2], "Exportar como:  ◉ Markdown   ○ JSON"), 23, "{joined}");
    assert!(lines[y + 4].contains("[x] Incluir pensamento"), "{joined}");
    assert!(inside(&lines[y + 5]).trim().is_empty(), "{joined}");
    assert!(lines[y + 6].contains("[x] Incluir ferramentas"), "{joined}");
    let buttons = &lines[y + 8];
    assert_eq!(col(buttons, "Copiar") - 4, 77 - 12 - 1 - 18, "{buttons:?}");
    assert!(buttons.ends_with("Exportar"), "{buttons:?}");
}

#[test]
fn btw_answer_header_and_footer() {
    let mut a = app();
    let _ = render(&mut a, 100, 30);
    let d = commands::btw_answer(&a, "what  is\nthis?", "It is **fine**.", false);
    a.open_dialog(d);
    let lines = render(&mut a, 100, 30);
    let joined = lines.join("\n");
    let head = row(&lines, "/btw");
    assert_eq!(col(head, "/btw"), 9);
    assert_eq!(col(head, "what is this?"), 15, "{joined}");
    assert_eq!(col(head, "esc") + 3, 91);
    assert!(contains(&lines, "copiar c  rolar j/k ↑/↓"), "{joined}");
    crate::clipboard::TEST_CLIPBOARD.with(|c| *c.borrow_mut() = None);
    a.on_key(Stroke::key("c"));
    assert_eq!(clipboard().as_deref(), Some("It is **fine**."));
    let lines = render(&mut a, 100, 30);
    assert!(contains(&lines, "✓ copiado  rolar j/k ↑/↓"), "{}", lines.join("\n"));
}

#[test]
fn export_result_close_button() {
    let mut a = app();
    let mut td = crate::ui::dialog::TextDialog::new("Session exported", vec![crate::ui::text::SLine::new(vec![crate::ui::text::seg("/tmp/x.md", ratatui::style::Style::default())])]);
    td.button = Some("Close".into());
    a.open_dialog(crate::ui::dialog::Dialog::text("export-result", td));
    let lines = render(&mut a, 100, 30);
    let b = row(&lines, "Close");
    assert_eq!(col(b, "Close") + 5 + 3, 77, "{b:?}");
    a.on_key(Stroke::key("return"));
    assert!(a.dialogs.is_empty());
}

#[test]
fn fork_pending_view_uses_the_list_inset() {
    let mut a = app();
    let _sid = session(&mut a);
    a.open_fork(Some("msg_x".into()));
    let lines = render(&mut a, 100, 30);
    // Large dialog at x=6: "Bifurcar sessão" and the spinner at the list inset of 4, `esc` 4 in from the right.
    let title = row(&lines, "Bifurcar sessão");
    assert_eq!(col(title, "Bifurcar sessão"), 10);
    assert_eq!(col(title, "esc") + 3, 90);
    let y = lines.iter().position(|l| l.contains("Bifurcar sessão")).unwrap();
    assert!(lines[y + 1].chars().skip(6).take(88).all(|c| c == ' '));
    // Animations are off in tests, so the spinner is `⋯`.
    assert_eq!(col(&lines[y + 2], "\u{22ef} Bifurcando sessão\u{2026}"), 10, "{}", lines[y + 2]);
    assert_eq!(a.dialogs.len(), 1);
}

#[test]
fn execute_detail_dialog() {
    let mut a = app();
    let sid = session(&mut a);
    let m: Message = serde_json::from_value(json!({
        "id": "msg_x", "type": "assistant", "agent": "build", "time": {"created": 1000},
        "content": [{"type": "tool", "id": "call_x", "name": "execute",
            "state": {"status": "completed", "input": {"code": "const a = 1\nreturn a"},
                      "content": [{"type": "text", "text": "{\"a\":1}\n\nLogs:\nhello"}]},
            "time": {"created": 1000, "ran": 1100, "completed": 2300}}]
    }))
    .unwrap();
    a.store.messages.entry(sid.clone()).or_default().push(m);
    a.on_click(crate::ui::text::Click::Execute("msg_x".into(), "call_x".into()));
    let lines = render(&mut a, 140, 40);
    let joined = lines.join("\n");
    // XLarge dialog at x=12: header at the inset of 3, status before `esc` (gap 2).
    let header = row(&lines, "execute");
    assert_eq!(col(header, "execute"), 15, "{joined}");
    assert!(header.contains("Concluído · 1.2s  esc"), "{joined}");
    assert_eq!(col(row(&lines, "Código"), "Código"), 15);
    assert!(contains(&lines, "1 const a = 1"), "{joined}");
    assert!(contains(&lines, "2 return a"), "{joined}");
    // The compact JSON result is shown indented (`formatExecuteOutput`).
    assert!(contains(&lines, "1 {"), "{joined}");
    assert!(contains(&lines, "2   \"a\": 1"), "{joined}");
    assert!(contains(&lines, "3 }"), "{joined}");
    assert_eq!(col(row(&lines, "Logs:"), "Logs:"), 17, "{joined}");
    assert!(contains(&lines, "rolar ↑/↓  copiar código c  copiar saída o  voltar esc"), "{joined}");
    a.on_key(Stroke::key("c"));
    assert_eq!(clipboard().as_deref(), Some("const a = 1\nreturn a"));
    let lines = render(&mut a, 140, 40);
    assert!(contains(&lines, "rolar ↑/↓  ✓ copiado  copiar saída o  voltar esc"), "{}", lines.join("\n"));
    a.on_key(Stroke::key("escape"));
    assert!(a.dialogs.is_empty());
}

#[test]
fn plugins_dialog() {
    let mut a = app();
    a.run_command("plugins.list", None);
    let lines = render(&mut a, 100, 30);
    let joined = lines.join("\n");
    assert!(contains(&lines, "Nenhum item disponível"), "{joined}");
    assert!(row(&lines, "mostrar internos").contains("mostrar internos ctrl+a"), "{joined}");
    // ctrl+a shows the built-in (internal) TUI entries.
    a.on_key(Stroke::ctrl("a"));
    let lines = render(&mut a, 100, 30);
    let joined = lines.join("\n");
    assert!(contains(&lines, "TUI") && contains(&lines, "opencode.btw") && contains(&lines, "opencode.latex") && contains(&lines, "opencode.merman"), "{joined}");
    assert!(row(&lines, "ocultar internos ctrl+a").trim_end().ends_with("desativar enter"), "{joined}");
    // Enter disables the focused built-in for this run.
    a.on_key(Stroke::key("return"));
    assert!(!a.builtin_active("opencode.btw"));
    let lines = render(&mut a, 100, 30);
    assert!(row(&lines, "opencode.btw").trim_end().ends_with("inativo"), "{}", lines.join("\n"));
    assert!(row(&lines, "ocultar internos ctrl+a").trim_end().ends_with("ativar enter"));
    assert!(!a.commands().iter().any(|c| c.id == "session.aside"));
    a.on_key(Stroke::key("return"));
    assert!(a.builtin_active("opencode.btw"));
    // Server plugins: a failed one shows its error.
    a.plugins.server = Some(vec![
        json!({"id": "acme", "source": {"type": "package", "target": "acme@1.0.0", "version": "1.0.0", "outdated": true}, "features": {"server": true}, "state": {"status": "active"}}),
        // A package without a server part runs nothing there (2.2): not listed.
        json!({"id": "tui-only", "source": {"type": "package", "target": "tui-only@1.0.0", "version": "1.0.0"}, "features": {"tui": true}, "state": {"status": "active"}}),
        json!({"id": "broken", "source": {"type": "local", "path": "/work/proj/plugin.ts"}, "features": {}, "state": {"status": "failed", "error": "boom", "ref": "ref_1"}}),
    ]);
    a.on_key(Stroke::ctrl("a"));
    let lines = render(&mut a, 100, 30);
    let joined = lines.join("\n");
    assert!(row(&lines, "acme").trim_end().ends_with("1.0.0, atualização disponível"), "{joined}");
    assert!(row(&lines, "broken").trim_end().ends_with("falhou, local"), "{joined}");
    assert!(!joined.contains("tui-only"), "{joined}");
    assert!(row(&lines, "verificar atualizações").contains("verificar atualizações ctrl+r"), "{joined}");
    a.on_key(Stroke::key("down"));
    let lines = render(&mut a, 100, 30);
    assert!(row(&lines, "mostrar internos ctrl+a").trim_end().ends_with("ver erro enter"), "{}", lines.join("\n"));
    a.on_key(Stroke::key("return"));
    let lines = render(&mut a, 100, 30);
    let joined = lines.join("\n");
    let y = lines.iter().position(|l| l.contains("Erro no plugin Servidor")).unwrap_or_else(|| panic!("{joined}"));
    assert!(lines[y].contains("esc"));
    assert!(lines[y + 1].contains("plugin.ts"), "{joined}");
    assert!(lines[y + 3].contains("boom"), "{joined}");
    assert!(contains(&lines, "Referência: ref_1"), "{joined}");
    assert!(contains(&lines, "investigar i  copiar detalhes c"), "{joined}");
    a.on_key(Stroke::key("c"));
    let copied = clipboard().unwrap();
    assert!(copied.starts_with("Erro no plugin Servidor\nPlugin: broken\nStatus: falhou\nRuntime: servidor\nOrigem: "), "{copied}");
    assert!(copied.ends_with("Erro: boom\nReferência: ref_1"), "{copied}");
    a.on_key(Stroke::key("escape"));
    assert_eq!(a.dialogs.last().map(|d| d.purpose.as_str()), Some("plugins"));
}
