//! Catalog summarization and instruction texts against goldens produced by upstream core 2.3.1
//! (`packages/core/src/codemode/{catalog,instructions}.ts`), regenerated with
//! `bun tests/recorder/gen-catalog-golden.ts <opencode-2.3.1> tests/fixtures/catalog-golden.json <out>`.

use oc_codemode::catalog::{lookup, render, summarize, update, CatalogEntry, Summary};
use serde_json::Value as Json;

fn golden() -> Json {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/catalog-golden.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn summaries_and_renders_match_upstream() {
    let g = golden();
    let mut checked = 0;
    for (name, case) in g["summaries"].as_object().unwrap() {
        let inventory: Vec<CatalogEntry> = serde_json::from_value(case["inventory"].clone()).unwrap();
        let budget = case["budget"].as_u64().map(|b| b as usize);
        let summary = summarize(&inventory, budget);
        // The stored summary is hashed: its JSON, key order included, must be upstream's.
        assert_eq!(serde_json::to_value(&summary).unwrap(), case["summary"], "summary {name}");
        assert_eq!(render(&summary), case["render"].as_str().unwrap(), "render {name}");
        checked += 1;
    }
    assert!(checked >= 28);
}

/// `update(previous, current, lookup)` (#62176): deltas when tools or namespaces come, go or change, the whole catalog
/// when that is shorter, and nothing when no listing the model saw changed.
#[test]
fn updates_match_upstream() {
    let g = golden();
    let inventory = |key: &Json| -> Vec<CatalogEntry> { serde_json::from_value(g["inventories"][key.as_str().unwrap()].clone()).unwrap() };
    let mut deltas = 0;
    for case in g["updates"].as_array().unwrap() {
        let budget = case["budget"].as_u64().map(|b| b as usize);
        let (previous, current) = (inventory(&case["previous"]), inventory(&case["current"]));
        let text = update(&summarize(&previous, budget), &summarize(&current, budget), &lookup(&current));
        assert_eq!(text.as_deref(), case["text"].as_str(), "update {} -> {} ({budget:?})", case["previous"], case["current"]);
        deltas += usize::from(text.is_some_and(|t| !t.contains("This catalog supersedes")));
    }
    assert!(deltas > 50, "{deltas}");
}

/// A summary stored by 2.2.5 (`count`/`shown`, no namespace `tools`) does not decode, so the session is sent the whole
/// catalog again; unknown keys alone do not fail it.
#[test]
fn old_summaries_do_not_decode() {
    let old = serde_json::json!({"total": 1, "shown": 1, "namespaces": [{"name": "a", "count": 1, "entries": []}]});
    assert!(serde_json::from_value::<Summary>(old).is_err());
    let extra = serde_json::json!({"total": 1, "shown": 1, "namespaces": [{"name": "a", "tools": ["a.b"], "entries": [], "count": 1}]});
    assert!(serde_json::from_value::<Summary>(extra).is_ok());
}

// catalog.test.ts "counts new tools past the update budget" (2.4.3, #66242): an update lists the new tools that fit its
// budget of 1,000, in catalog order, and counts the rest.
#[test]
fn counts_new_tools_past_the_update_budget() {
    use oc_codemode::catalog::{cost, CatalogTool};
    let entry = |path: String, description: String| {
        CatalogEntry::Tool(CatalogTool {
            signature: format!("tools.{path}({{\n  q: string,\n}}): Promise<string>"),
            name: path,
            description,
            pinned: Some(false),
        })
    };
    let bulk: Vec<CatalogEntry> = (0..300).map(|i| entry(format!("bulk.tool{i}"), format!("Tool {i}"))).collect();
    let text = update(&summarize(&bulk[..1], None), &summarize(&bulk, None), &lookup(&bulk)).unwrap();
    let rest = regex::Regex::new(r" {2}- \d+ more; search for them\n").unwrap();
    assert!(rest.is_match(&text), "{text}");
    let listings: Vec<_> = summarize(&bulk, Some(1 << 40)).namespaces[0]
        .entries
        .iter()
        .filter(|item| item.path != "bulk.tool0")
        .cloned()
        .collect();
    let mut total = 0;
    let fits = listings
        .iter()
        .position(|item| {
            total += cost(&item.line);
            total > 1_000
        })
        .unwrap();
    let mut expected = vec!["New tools are available in addition to those previously listed:".to_string()];
    expected.extend(listings[..fits].iter().map(|item| item.line.clone()));
    expected.push(format!("  - {} more; search for them", listings.len() - fits));
    assert!(text.contains(&expected.join("\n")), "{text}");
}
