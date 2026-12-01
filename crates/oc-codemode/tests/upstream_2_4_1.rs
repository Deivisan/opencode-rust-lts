//! What opencode 2.4.1 changed in the Code Mode language, which it now runs as the `psychoscript` 0.2.1 package
//! (#65011, #65207): the import errors (#64587), Buffer and base64 options (#64930, #64933, #64931), V8-format error
//! stacks (#64939), getters and setters (#64908), classes (#64965) and Intl (#64935, #64938), and what the move
//! changed (the supported-syntax text, `Symbol(psychoscript.iterator)`).
//!
//! `tests/fixtures/cases-2.4.1.json` holds the programs with the results upstream 2.4.1 gives
//! (`tests/recorder/cases-2.4.1.ts` regenerates them), in the runtime of `tests/upstream_2_3_1.rs`: the tools `echo`
//! (returns its input) and `shop.show` (returns nothing), and the extension `host` with `echo` (returns its
//! arguments), `echoAsync` (the same, asynchronously), `bytes` (a host Buffer of "host") and `open` (throws a host
//! Error with a cause). Every result must be
//! identical, except the cases with a `gap` note, which must still differ: when one starts to match, delete its note.
//! Programs from psychoscript's tests are MIT-licensed, Copyright (c) 2026 Anomaly.

mod common;
#[path = "common/language.rs"]
mod language;

use language::check;

/// The 2.4.1 recordings whose result psychoscript 0.3.0 (2.4.3) changed; `psychoscript-0.3.0.json` holds their 2.4.3
/// results.
const SKIPS: Option<&str> = Some("language-skips-2.4.3.txt");

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn results_match_upstream_2_4_1() {
    check("cases-2.4.1.json", SKIPS).await;
}

/// psychoscript's own language tests (upstream `packages/codemode/test/*.test.ts` before the move, #65011): every
/// program they run, with the result 2.4.1's Code Mode gives (`tests/fixtures/language-2.4.1/<test>.json`, collected
/// by `tests/recorder/extract-programs.ts` and recorded by `tests/recorder/cases-2.4.1.ts`).
macro_rules! language_tests {
    ($($name:ident => $file:literal),* $(,)?) => {
        $(
            #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
            async fn $name() {
                check(concat!("language-2.4.1/", $file, ".json"), SKIPS).await;
            }
        )*
    };
}

language_tests! {
    accessors => "accessors",
    descriptors => "descriptors",
    errors => "errors",
    buffer => "buffer",
    classes => "classes",
    intl => "intl",
    array_callbacks_test262 => "array-callbacks-test262",
    callbacks => "callbacks",
    constructor_test262 => "constructor-test262",
    date_test262 => "date-test262",
    enumeration => "enumeration",
    for_await_test262 => "for-await-test262",
    generator_test262 => "generator-test262",
    groupby_test262 => "groupby-test262",
    json_callbacks_test262 => "json-callbacks-test262",
    labeled_control_test262 => "labeled-control-test262",
    language => "language",
    lexical_test262 => "lexical-test262",
    new_expression => "new-expression",
    object_coercion_test262 => "object-coercion-test262",
    parity => "parity",
    promise => "promise",
    promise_test262 => "promise-test262",
    regexp_math_test262 => "regexp-math-test262",
    set_methods_test262 => "set-methods-test262",
    stdlib => "stdlib",
    string_date_methods_test262 => "string-date-methods-test262",
    string_regexp_test262 => "string-regexp-test262",
    var_hoisting_test262 => "var-hoisting-test262",
    web_wpt => "web-wpt",
}
