//! `model_speeds` in the terminal UI (2.4.3, with 2.4.5's `local.tsx` fixes): a model's faster and slower speeds are
//! one entry with a speed selector, a model runs at the speed last used with it, and its speeds share its variant.

use super::tests::{app, render, session};
use super::*;
use crate::api::types::{ModelCost, ModelExperimental, ModelSpeed};

fn model(id: &str, name: &str, input: f64, speed: Option<(&str, bool)>) -> ModelInfo {
    ModelInfo {
        id: id.into(),
        provider_id: "openai".into(),
        name: name.into(),
        status: "active".into(),
        enabled: true,
        cost: vec![ModelCost { input, ..Default::default() }],
        variants: vec![ModelVariant { id: "low".into() }, ModelVariant { id: "high".into() }],
        experimental: speed.map(|(id, faster)| ModelExperimental { speed: Some(ModelSpeed { base: "gpt-5.5".into(), id: id.into(), faster }) }),
        ..Default::default()
    }
}

/// GPT-5.5 at its standard, flex, fast and ultrafast speeds, plus GPT-6 without any.
fn speeds_app() -> App {
    let mut a = app();
    let loc = a.store.location_mut("/work/proj");
    loc.models = Some(vec![
        model("gpt-5.5", "GPT-5.5", 2.0, None),
        model("gpt-5.5-flex", "GPT-5.5 Flex", 1.0, Some(("flex", false))),
        model("gpt-5.5-fast", "GPT-5.5 Fast", 4.0, Some(("fast", true))),
        model("gpt-5.5-ultrafast", "GPT-5.5 Ultrafast", 12.5, Some(("ultrafast", true))),
        model("gpt-6", "GPT-6", 3.0, None),
    ]);
    loc.providers = Some(vec![ProviderInfo { id: "openai".into(), name: "OpenAI".into(), ..Default::default() }]);
    a.default_model = Some(ModelRef { provider_id: "openai".into(), id: "gpt-5.5".into(), variant: None });
    a
}

fn r(id: &str) -> ModelRef {
    ModelRef { provider_id: "openai".into(), id: id.into(), variant: None }
}

fn select(a: &App) -> crate::ui::dialog::Select {
    let crate::ui::dialog::Body::Select(sel) = &a.dialogs.last().expect("a dialog").body else { panic!("not a select") };
    (**sel).clone()
}

#[test]
fn the_model_list_shows_each_model_once_and_its_speeds_in_the_speed_list() {
    let mut a = speeds_app();
    a.open_model_dialog(None);
    let titles: Vec<String> = select(&a).options.iter().map(|o| o.title.clone()).collect();
    assert_eq!(titles.iter().filter(|t| t.starts_with("GPT-5.5")).count(), 1, "{titles:?}");
    assert!(titles.contains(&"GPT-6".to_string()), "{titles:?}");

    a.dialogs.clear();
    assert_eq!(a.current_speed(), None);
    let commands: Vec<String> = a.commands().into_iter().map(|c| c.id).collect();
    assert!(commands.contains(&"speed.cycle".to_string()) && commands.contains(&"speed.list".to_string()));
    a.run_command("speed.list", None);
    let sel = select(&a);
    assert_eq!(sel.title, "Select speed");
    let rows: Vec<(String, Option<String>)> = sel.options.iter().map(|o| (o.title.clone(), o.footer.clone())).collect();
    assert_eq!(
        rows,
        vec![
            ("Flex".to_string(), Some("0.5× price".to_string())),
            ("Standard".to_string(), None),
            ("Fast".to_string(), Some("2× price".to_string())),
            ("Ultrafast".to_string(), Some("6.25× price".to_string())),
        ]
    );
    assert_eq!(sel.current.as_deref(), Some("standard"));

    // GPT-6 has no other speeds, so nothing about speeds shows.
    a.dialogs.clear();
    a.choose_model(r("gpt-6"), true);
    assert!(a.speed_list().is_empty());
    assert!(!a.commands().into_iter().any(|c| c.id.starts_with("speed.")));
}

#[test]
fn a_model_runs_at_the_speed_last_used_with_it() {
    let mut a = speeds_app();
    a.run_command("speed.cycle", None);
    assert_eq!(a.current_speed().as_deref(), Some("fast"));
    assert_eq!(a.current_model().map(|m| m.id).as_deref(), Some("gpt-5.5-fast"));
    assert_eq!(a.models.speed("openai/gpt-5.5").as_deref(), Some("fast"));
    a.run_command("speed.cycle", None);
    assert_eq!(a.current_speed().as_deref(), Some("ultrafast"));
    a.run_command("speed.cycle", None);
    assert_eq!(a.current_speed().as_deref(), Some("flex"));
    a.run_command("speed.cycle", None);
    assert_eq!(a.current_speed(), None);
    assert_eq!(a.models.speed("openai/gpt-5.5"), None);

    // Chosen again after another model, the model comes back at its speed; the lists name it once.
    a.dialogs.clear();
    a.run_command("speed.list", None);
    a.dialogs.clear();
    a.set_speed(Some("fast"));
    a.choose_model(r("gpt-6"), true);
    assert_eq!(a.current_speed(), None);
    a.choose_model(r("gpt-5.5"), true);
    assert_eq!(a.current_model().map(|m| m.id).as_deref(), Some("gpt-5.5-fast"));
    assert_eq!(a.models.recent.iter().map(|k| k.model_id.as_str()).collect::<Vec<_>>(), ["gpt-5.5", "gpt-6"]);

    // In a session the choice applies to the session.
    let _sid = session(&mut a);
    a.choose_model(r("gpt-6"), false);
    a.choose_model(r("gpt-5.5"), false);
    assert_eq!(a.current_model().map(|m| m.id).as_deref(), Some("gpt-5.5-fast"));
    a.set_speed(None);
    assert_eq!(a.current_model().map(|m| m.id).as_deref(), Some("gpt-5.5"));
}

#[test]
fn a_models_speeds_share_its_variant_and_the_row_shows_the_speed() {
    let mut a = speeds_app();
    // Preferences saved before then may name one of its speeds.
    a.models.set_variant("openai/gpt-5.5-ultrafast", Some("high"));
    a.set_speed(Some("flex"));
    assert_eq!(a.current_variant().as_deref(), Some("high"));
    let screen = render(&mut a, 120, 30).join("\n");
    assert!(screen.contains("GPT-5.5 OpenAI · high · flex"), "{screen}");
    assert!(!screen.contains("GPT-5.5 Flex"), "{screen}");

    // Saved for the model itself, so every speed of it has it.
    a.models.variant.clear();
    a.set_speed(Some("fast"));
    a.run_command("variant.cycle", None);
    assert_eq!(a.current_variant().as_deref(), Some("low"));
    assert_eq!(a.models.variant("openai/gpt-5.5").as_deref(), Some("low"));
    assert_eq!(a.models.variant("openai/gpt-5.5-fast"), None);
}

#[test]
fn a_favorite_saved_at_another_speed_is_the_same_favorite() {
    let mut a = speeds_app();
    a.models.favorite = vec![crate::state::ModelKey { provider_id: "openai".into(), model_id: "gpt-5.5-fast".into() }];
    assert!(a.is_favorite_model("openai", "gpt-5.5"));
    assert_eq!(a.unique_models(&a.models.favorite.clone()), vec![crate::state::ModelKey { provider_id: "openai".into(), model_id: "gpt-5.5".into() }]);
    a.toggle_favorite_model("openai", "gpt-5.5");
    assert!(a.models.favorite.is_empty());
    assert!(!a.is_favorite_model("openai", "gpt-5.5"));
}
