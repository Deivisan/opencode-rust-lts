//! What opencode 2.4.5 changed in the Code Mode language by moving to the `psychoscript` 0.11.0 package (first half):
//! failures read like a JavaScript stack (`Type: message` and `    at name (<program>:L:C)` lines, with `at async`
//! frames for the awaiting callers), tool and host failures as `Error: message` at the call that made them, thrown
//! non-Errors as `Uncaught <value>`, and parse and scan errors located the same way; the value depth of 256; the
//! default `sort()` ordering numbers by value and refusing plain objects; `copyWithin` by the specification;
//! `JSON.parse` of a parsed value; the BigInt size limit of 2^20 - 64 bits; the iterator tags; `Set.prototype.keys`
//! as `values`; and `Function.prototype.toString` giving a function's source text.
//!
//! psychoscript 0.11.0 ships no tests, so `tests/fixtures/psychoscript-0.11.0.json` holds programs written for it,
//! with the results 2.4.5's Code Mode gives (`tests/recorder/cases-2.4.5.ts` regenerates them, run against 2.4.5's
//! `packages/codemode`), in the runtime of `language::runtime_2_4_5`. Every result must be identical, except the
//! cases with a `gap` note, which must still differ.

mod common;
#[path = "common/language.rs"]
mod language;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn results_match_psychoscript_0_11_0() {
    language::check_in("psychoscript-0.11.0.json", language::runtime_2_4_5()).await;
}

/// A BigInt literal past 2^20 - 64 bits fails the program before it runs, as a `ParseError` located at the literal
/// (even one in a function never called), as 2.4.5 gives it. The programs are too long to keep in the recording, so
/// they are built here; the results are 2.4.5's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bigint_literals_past_the_size_limit_fail_the_program() {
    let runtime = language::runtime_2_4_5();
    let exceeded = |column: u32| {
        serde_json::json!({
            "ok": false,
            "error": {
                "kind": "ParseError",
                "message": format!("RangeError: Maximum BigInt size exceeded\n    at <program>:2:{column}"),
                "location": { "line": 2, "column": column },
            },
            "toolCalls": [],
        })
    };
    let value = |v: &str| serde_json::json!({ "ok": true, "value": v, "toolCalls": [] });
    let cases = [
        (format!("const a = 1;\nreturn String(0x{}n > 0n)", "f".repeat(262128)), value("true")),
        (format!("const a = 1;\nreturn String(0x1{}n > 0n)", "0".repeat(262128)), exceeded(15)),
        (format!("const a = 1;\nreturn String(0x{}n > 0n)", "f".repeat(262144)), exceeded(15)),
        (format!("const a = 1;\nreturn String({}n > 0n)", "9".repeat(315634)), exceeded(15)),
        (format!("const a = 1;\nreturn String({}n > 0n)", "9".repeat(315633)), value("true")),
        (format!("const a = 1;\nreturn [1, 2].map(() => 0b1{}n)", "0".repeat(1048512)), exceeded(25)),
        (format!("const a = 1;\nreturn typeof (() => 0o1{}n)", "0".repeat(349526)), exceeded(22)),
    ];
    for (code, expected) in cases {
        let result = runtime.execute(&code).await.to_json();
        assert_eq!(result, expected, "{}...", &code[..40]);
    }
}
