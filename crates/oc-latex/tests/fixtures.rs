//! The fixture corpus recorded from upstream's `@opencode/latex` (2.4.5) under bun: each input's strict display
//! layout (geometry, text and every cell with its style), its non-strict text, and its inline text.

use oc_latex::{LatexErrorKind, MathLayout, ParseOptions, RenderOptions, inline_latex_text, render_latex};
use serde_json::{Value, json};

fn cells(l: &MathLayout) -> Value {
    Value::Array(
        l.cells
            .iter()
            .map(|row| {
                Value::Array(
                    (0..l.width)
                        .map(|x| match row.get(x).and_then(Option::as_ref) {
                            None => Value::Null,
                            Some(c) => {
                                let s = c.style.clone().unwrap_or_default();
                                json!([c.ch, s.bold.unwrap_or(false), s.italic.unwrap_or(false), s.dim.unwrap_or(false), s.color.unwrap_or_default()])
                            }
                        })
                        .collect(),
                )
            })
            .collect(),
    )
}

fn normalize(v: &Value) -> Value {
    // The recorder writes flags as 0/1.
    match v {
        Value::Array(a) => Value::Array(a.iter().map(normalize).collect()),
        Value::Number(n) if n.as_u64() == Some(0) => Value::Bool(false),
        Value::Number(n) if n.as_u64() == Some(1) => Value::Bool(true),
        other => other.clone(),
    }
}

fn run(src: &str, options: &RenderOptions, full: bool) -> Value {
    match render_latex(src, options) {
        Ok(l) if full => json!({"width": l.width, "height": l.height, "baseline": l.baseline, "text": l.to_string(), "cells": cells(&l)}),
        Ok(l) => json!({"text": l.to_string()}),
        Err(e) => json!({"error": if e.kind == LatexErrorKind::Parse { "parse" } else { "range" }}),
    }
}

#[test]
fn matches_upstream_corpus() {
    let corpus: Vec<Value> = serde_json::from_str(include_str!("fixtures/latex.json")).unwrap();
    let strict = RenderOptions { parse: ParseOptions { strict: true, ..Default::default() }, ..Default::default() };
    let mut failures = Vec::new();
    for case in &corpus {
        let src = case["src"].as_str().unwrap();
        let mut want = case["display"].clone();
        if let Some(c) = want.get_mut("cells") {
            *c = normalize(c);
        }
        let got = run(src, &strict, true);
        if got != want {
            failures.push(format!("display {src:?}\n  want {want}\n  got  {got}"));
        }
        let got = run(src, &RenderOptions::default(), false);
        if got != case["loose"] {
            failures.push(format!("loose {src:?}\n  want {}\n  got  {got}", case["loose"]));
        }
        let got = inline_latex_text(src).map(Value::String).unwrap_or(Value::Null);
        if got != case["inline"] {
            failures.push(format!("inline {src:?}\n  want {}\n  got  {got}", case["inline"]));
        }
    }
    assert!(failures.is_empty(), "{} of {} cases differ:\n{}", failures.len(), corpus.len(), failures.join("\n"));
}
