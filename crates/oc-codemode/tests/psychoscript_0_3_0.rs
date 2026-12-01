//! What opencode 2.4.3 changed in the Code Mode language by moving to the `psychoscript` 0.3.0 package (#65990): the
//! well-known symbols `Symbol.toPrimitive` and
//! `Symbol.toStringTag` (and `Symbol(Symbol.iterator)` as the iterator's name), `Symbol.prototype`,
//! `Object.getOwnPropertySymbols` and the `[object Tag]` tags; the console's `assert`, `count`, `group`, `trace` and
//! `time` families and nested `undefined` shown as itself; `matchAll` as an iterator, match `groups` always present and
//! without a prototype, `RegExp(re)`, the `RegExp.prototype` getters and a string `String.raw` template; primitive
//! receivers of `hasOwnProperty` and `propertyIsEnumerable`, string keys by UTF-16 code unit, `Object.fromEntries` of
//! entries holding functions, and `Array.prototype.toString` calling `join`; `Promise.try` rejecting and executors that
//! are any callable; `Array.fromAsync`; the `JSON.parse` reviver's `{ source }`; the `Uint8Array`, `TextEncoder` and
//! `Buffer` additions; the supported-syntax text; BigInt (`psychoscript-0.3.0-bigint.json`); and locale-aware number
//! formatting (`psychoscript-0.3.0-number-format.json`).
//!
//! psychoscript 0.3.0 ships no tests, so `tests/fixtures/psychoscript-0.3.0.json` holds programs written for it, and
//! the 2.4.1 recordings whose result it changed, with the results 2.4.3's Code Mode gives
//! (`tests/recorder/cases-2.4.1.ts` regenerates them, run against 2.4.3's `packages/codemode`), in the runtime of
//! `tests/upstream_2_4_1.rs`. Every result must be identical, except the cases with a `gap` note, which must still
//! differ.

mod common;
#[path = "common/language.rs"]
mod language;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn results_match_psychoscript_0_3_0() {
    language::check("psychoscript-0.3.0.json", None).await;
}

/// BigInt (2.4.3): literals, the operators and their refusals, the size limit, `BigInt()` and its methods, the
/// conversions, JSON, the console, `Buffer`'s 64-bit methods and the refusal to cross to the host, recorded through
/// 2.4.3's Code Mode in `psychoscript-0.3.0-bigint.json`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bigint_results_match_psychoscript_0_3_0() {
    language::check("psychoscript-0.3.0-bigint.json", None).await;
}

/// Locale-aware number formatting (2.4.3): `Number`, `BigInt` and `Array` `toLocaleString` with locales and options
/// as Bun's `Intl.NumberFormat` gives them, across the locales with data, every style, notation, sign display, digit
/// and rounding option, the error texts and the order options are read in, plus 100 programs of random option sets
/// (seeded), recorded through 2.4.3's Code Mode in `psychoscript-0.3.0-number-format.json`. The cases with a `gap`
/// note format a locale ocd has no data for.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn number_format_results_match_psychoscript_0_3_0() {
    language::check("psychoscript-0.3.0-number-format.json", None).await;
}

/// `console.time` and `timeEnd`/`timeLog` give the wall-clock time between them as Node shows it (`label: 1.234ms`),
/// which a recording can't hold.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn console_timers_show_elapsed_milliseconds() {
    let runtime = language::runtime();
    let code = "console.group('g'); console.time('t'); console.timeLog('t', 1, [undefined]); console.timeEnd('t'); console.timeEnd('t'); console.time(); console.timeEnd()";
    let result = runtime.execute(code).await.to_json();
    let logs: Vec<String> =
        result["logs"].as_array().unwrap().iter().map(|l| l.as_str().unwrap().to_string()).collect();
    assert_eq!(logs.len(), 5, "{logs:?}");
    assert_eq!(logs[0], "g");
    let elapsed = |line: &str, prefix: &str| {
        let rest = line.strip_prefix(prefix).unwrap_or_else(|| panic!("{line:?} should start with {prefix:?}"));
        let number = rest.split("ms").next().unwrap();
        assert!(rest.contains("ms"), "{line:?}");
        let (whole, fraction) = number.split_once('.').unwrap();
        assert!(whole.chars().all(|c| c.is_ascii_digit()) && fraction.len() == 3, "{line:?}");
        rest[number.len() + 2..].to_string()
    };
    assert_eq!(elapsed(&logs[1], "  t: "), " 1 [undefined]");
    assert_eq!(elapsed(&logs[2], "  t: "), "");
    assert_eq!(logs[3], "[warn]   No such label 't' for console.timeEnd()");
    assert_eq!(elapsed(&logs[4], "  default: "), "");
}

/// A BigInt literal past 2^20 bits is a `RangeError` where it is evaluated (and nothing while it is not), as 2.4.3
/// gives it. The programs are too long to keep in the recording, so they are built here; the results are 2.4.3's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bigint_literals_past_the_size_limit_throw_when_evaluated() {
    let runtime = language::runtime();
    let exceeded = |column: u32| {
        serde_json::json!({
            "ok": false,
            "error": {
                "kind": "ExecutionFailure",
                "message": format!("RangeError: Maximum BigInt size exceeded (line 2, col {column})"),
                "location": { "line": 2, "column": column },
            },
            "toolCalls": [],
        })
    };
    let value = |v: &str| serde_json::json!({ "ok": true, "value": v, "toolCalls": [] });
    let cases = [
        (format!("const a = 1;\nreturn String(0x{}n > 0n)", "f".repeat(262144)), value("true")),
        (format!("const a = 1;\nreturn String(0x1{}n > 0n)", "0".repeat(262144)), exceeded(15)),
        (format!("const a = 1;\nreturn String({}n > 0n)", "9".repeat(315653)), exceeded(15)),
        (format!("const a = 1;\nreturn String({}n > 0n)", "9".repeat(315652)), value("true")),
        (format!("const a = 1;\nreturn [1, 2].map(() => 0b1{}n)", "0".repeat(1048576)), exceeded(25)),
        (format!("const a = 1;\nreturn typeof (() => 0o1{}n)", "0".repeat(349526)), value("function")),
    ];
    for (code, expected) in cases {
        let result = runtime.execute(&code).await.to_json();
        assert_eq!(result, expected, "{}...", &code[..40]);
    }
}
