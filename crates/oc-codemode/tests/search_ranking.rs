//! `search(...)` ranking (name-weighted BM25) and the "Did you mean" suggestions of unknown tools and namespace calls,
//! over a generated catalog of 400 tools, against opencode 2.4.5 (first recorded from 2.3.0; 2.4.5 changed only the
//! unknown-tool diagnostics). `tests/fixtures/search-2.4.5.json` holds the catalog and upstream's result for every
//! program (`tests/recorder/search-cases.ts` regenerates it).

mod common;

use std::sync::Arc;

use common::json_eq_strict;
use oc_codemode::codemode::{CodeMode, ExecutionLimits};
use oc_codemode::host::NoTools;
use oc_codemode::tool_runtime::{ToolDef, ToolEntry};
use serde_json::{json, Value as Json};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn search_ranking_matches_upstream() {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/search-2.4.5.json");
    let fixture: Json = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let mut entries = Vec::new();
    for ns in fixture["namespaces"].as_array().unwrap() {
        entries.push(ToolEntry::Namespace {
            path: ns["path"].as_str().unwrap().to_string(),
            description: ns["description"].as_str().map(String::from),
        });
    }
    for tool in fixture["catalog"].as_array().unwrap() {
        let params: Vec<&str> = tool["params"].as_array().unwrap().iter().map(|p| p.as_str().unwrap()).collect();
        let properties: serde_json::Map<String, Json> =
            params.iter().map(|p| (p.to_string(), json!({ "type": "string" }))).collect();
        let input = json!({ "type": "object", "properties": properties, "required": params });
        entries.push(ToolEntry::Tool(
            ToolDef::new(tool["path"].as_str().unwrap(), tool["description"].as_str().unwrap(), input)
                .with_output(json!({ "type": "string" })),
        ));
    }
    let runtime = CodeMode::new(
        entries,
        Arc::new(NoTools),
        Vec::new(),
        ExecutionLimits { timeout_ms: Some(5000.0), ..Default::default() },
    )
    .unwrap();
    let cases = fixture["cases"].as_array().unwrap();
    let mut failures = Vec::new();
    for case in cases {
        let code = case["code"].as_str().unwrap();
        let ours = runtime.execute(code).await.to_json();
        if !json_eq_strict(&ours, &case["result"]) {
            failures.push(format!("{code}\n  expected {}\n  got      {ours}", case["result"]));
        }
    }
    assert!(cases.len() > 250);
    assert!(failures.is_empty(), "{} of {} differ:\n\n{}", failures.len(), cases.len(), failures.join("\n\n"));
}

// codemode.test.ts "an exact match is the first tool in scope that the query names by path or by call expression"
// (2.4.3, #66251, which made exact matches a map lookup without changing them).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_exact_match_is_the_first_tool_in_scope_the_query_names() {
    let simple = |path: &str, description: &str| {
        let input = json!({ "type": "object", "properties": { "id": { "type": "string" } }, "required": ["id"] });
        ToolEntry::Tool(ToolDef::new(path, description, input).with_output(json!({ "type": "string" })))
    };
    let runtime = CodeMode::new(
        vec![
            simple("a-b", "Dashed"),
            simple("tools[\"a-b\"]", "Bracketed"),
            simple("github.list_issues", "List issues"),
            simple("linear.list_issues", "List Linear issues"),
        ],
        Arc::new(NoTools),
        Vec::new(),
        ExecutionLimits::default(),
    )
    .unwrap();
    let search = |input: Json| {
        let runtime = &runtime;
        async move {
            let result = runtime.execute(&format!("return search({input})")).await.to_json();
            assert_eq!(result["ok"], json!(true), "{result}");
            result["value"]["items"].as_array().unwrap().clone()
        }
    };
    let items = search(json!("tools[\"a-b\"]")).await;
    assert_eq!((&items[0]["path"], &items[0]["description"]), (&json!("tools[\"a-b\"]"), &json!("Dashed")));
    assert_eq!(items.len(), 1);
    let items = search(json!({ "query": "linear.list_issues", "namespace": "linear" })).await;
    assert_eq!(items.iter().map(|i| i["path"].clone()).collect::<Vec<_>>(), vec![json!("tools.linear.list_issues")]);
    let items = search(json!({ "query": "linear.list_issues", "namespace": "github" })).await;
    assert_eq!(items.iter().map(|i| i["path"].clone()).collect::<Vec<_>>(), vec![json!("tools.github.list_issues")]);
}

// codemode.test.ts "search matches non-ASCII words" (2.5.1, #69020): spaceless Han text and accented words produce
// searchable words, and a decomposed accent (NFD) matches the composed form.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn search_matches_non_ascii_words() {
    let simple = |path: &str, description: &str| {
        ToolEntry::Tool(
            ToolDef::new(path, description, json!({ "type": "object", "properties": {} })).with_output(json!({ "type": "string" })),
        )
    };
    let runtime = CodeMode::new(
        vec![
            simple("notes.find", "搜索记录"),
            simple("notes.menu", "Lister le menu du café"),
            simple("notes.archive", "Archive notes"),
        ],
        Arc::new(NoTools),
        Vec::new(),
        ExecutionLimits::default(),
    )
    .unwrap();
    let paths = |query: &str| {
        let runtime = &runtime;
        let query = query.to_string();
        async move {
            let result = runtime.execute(&format!("return search({})", json!({ "query": query }))).await.to_json();
            assert_eq!(result["ok"], json!(true), "{result}");
            result["value"]["items"].as_array().unwrap().iter().map(|item| item["path"].clone()).collect::<Vec<_>>()
        }
    };
    assert_eq!(paths("记录").await, vec![json!("tools.notes.find")]);
    // A decomposed accent (NFD) matches the composed form.
    assert_eq!(paths("cafe\u{301}").await, vec![json!("tools.notes.menu")]);
}

// codemode.test.ts "ignores offset for exact tool paths" (2.4.5, #67470): an exact match is the only result, with
// nothing remaining, whatever the offset.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ignores_offset_for_exact_tool_paths() {
    let input = json!({ "type": "object", "properties": { "id": { "type": "string" } }, "required": ["id"] });
    let runtime = CodeMode::new(
        vec![ToolEntry::Tool(ToolDef::new("many.tool13", "Numbered tool 13", input).with_output(json!({ "type": "string" })))],
        Arc::new(NoTools),
        Vec::new(),
        ExecutionLimits::default(),
    )
    .unwrap();
    for input in [json!({ "query": "many.tool13", "offset": 1 }), json!({ "query": "tools.many.tool13", "offset": 1 })] {
        let result = runtime.execute(&format!("return search({input})")).await.to_json();
        assert_eq!(result["ok"], json!(true), "{result}");
        assert_eq!(
            result["value"],
            json!({
                "items": [{
                    "path": "tools.many.tool13",
                    "description": "Numbered tool 13",
                    "signature": "tools.many.tool13({\n  id: string,\n}): Promise<string>",
                }],
                "remaining": 0,
                "next": null,
            })
        );
    }
}
