//! The runtime the language recordings run in (`tests/recorder/cases-2.4.3.ts`), and the check that replays a file
//! of them: the tools `echo` (returns its input) and `shop.show` (returns nothing), and the extension `host` with
//! `echo` (returns its arguments), `echoAsync` (the same, asynchronously), `bytes` (a host Buffer of "host") and
//! `open` (throws a host Error with a cause). Used by `upstream_2_4_3.rs` and `psychoscript_0_3_0.rs`. The 2.4.5
//! recordings (`tests/recorder/cases-2.4.5.ts`, `psychoscript_0_11_0.rs`) add the tool `fail` (refuses with a
//! `ToolError`) and the async global `reject` (rejects with a host TypeError).

use std::sync::Arc;

use futures::future::BoxFuture;
use oc_codemode::codemode::{CodeMode, ExecutionLimits};
use oc_codemode::host::{Host, HostCall, HostFunction, HostValue, SimpleExtension, ToolCallError};
use oc_codemode::tool_runtime::{ToolDef, ToolEntry};
use serde_json::{json, Value as Json};

use super::common::{json_eq, json_eq_strict};

struct Echo;

impl Host for Echo {
    fn call(&self, path: &str, input: Option<Json>) -> BoxFuture<'static, Result<Option<Json>, ToolCallError>> {
        let refused = path == "fail";
        Box::pin(async move { if refused { Err(ToolCallError::Failure("refused".into())) } else { Ok(input) } })
    }
}

struct Function {
    name: &'static str,
    asynchronous: bool,
    reply: fn(Vec<HostValue>) -> Result<HostValue, HostValue>,
}

impl HostFunction for Function {
    fn name(&self) -> &str {
        self.name
    }
    fn length(&self) -> usize {
        0
    }
    fn asynchronous(&self) -> bool {
        self.asynchronous
    }
    fn call(&self, args: Vec<HostValue>) -> HostCall {
        let value = (self.reply)(args);
        if self.asynchronous {
            HostCall::Pending(Box::pin(async move { value }))
        } else {
            HostCall::Ready(value)
        }
    }
}

/// `open()` throws a host Error whose cause carries Node's file-system fields, as `extensions.test.ts` does.
fn open_failed() -> HostValue {
    let cause = HostValue::Error {
        name: "Error".into(),
        message: "ENOENT: no such file or directory, open 'x'".into(),
        cause: None,
        fields: vec![
            ("code".into(), HostValue::String("ENOENT".into())),
            ("errno".into(), HostValue::Number(-2.0)),
            ("path".into(), HostValue::String("x".into())),
            ("detail".into(), HostValue::Object(vec![("retried".into(), HostValue::Bool(true))])),
        ],
    };
    HostValue::Error { name: "Error".into(), message: "open failed".into(), cause: Some(Box::new(cause)), fields: vec![] }
}

#[allow(dead_code)] // each test binary uses only some of these
pub fn runtime() -> CodeMode {
    make_runtime(false)
}

/// The runtime of the 2.4.5 recordings: the 2.4.3 one plus the tool `fail` and the async global `reject`.
#[allow(dead_code)] // each test binary uses only some of these
pub fn runtime_2_4_5() -> CodeMode {
    make_runtime(true)
}

fn make_runtime(extras: bool) -> CodeMode {
    let mut globals: Vec<(String, Arc<dyn HostFunction>)> = vec![
        ("echo".into(), Arc::new(Function { name: "echo", asynchronous: false, reply: |args| Ok(HostValue::Array(args)) })),
        ("echoAsync".into(), Arc::new(Function { name: "echoAsync", asynchronous: true, reply: |args| Ok(HostValue::Array(args)) })),
        ("bytes".into(), Arc::new(Function { name: "bytes", asynchronous: false, reply: |_| Ok(HostValue::Buffer(b"host".to_vec())) })),
        ("open".into(), Arc::new(Function { name: "open", asynchronous: false, reply: |_| Err(open_failed()) })),
    ];
    let mut tools = vec![
        ToolEntry::Tool(ToolDef::new("echo", "Echo the input", json!({})).with_output(json!({}))),
        ToolEntry::Tool(ToolDef::new("shop.show", "Show raw input", json!({ "type": "object" }))),
    ];
    if extras {
        globals.insert(
            2,
            ("reject".into(), Arc::new(Function {
                name: "reject",
                asynchronous: true,
                reply: |_| Err(HostValue::Error { name: "TypeError".into(), message: "nope".into(), cause: None, fields: vec![] }),
            })),
        );
        tools.push(ToolEntry::Tool(ToolDef::new("fail", "Fail", json!({}))));
    }
    CodeMode::new(
        tools,
        Arc::new(Echo),
        vec![Arc::new(SimpleExtension { name: "host".into(), globals })],
        ExecutionLimits { timeout_ms: Some(5000.0), ..Default::default() },
    )
    .unwrap()
}

/// The transcendental `Math` functions come from the platform's libm, in JavaScriptCore as in ocd, so their last
/// digits depend on the platform. The recordings come from Bun on Linux x86_64 (glibc); elsewhere a mismatch in a
/// program that calls them counts as a known divergence, since upstream there prints that platform's digits too.
pub fn libm_dependent(code: &str) -> bool {
    const LIBM: &[&str] = &[
        "sin", "cos", "tan", "asin", "acos", "atan", "atan2", "sinh", "cosh", "tanh", "asinh", "acosh", "atanh", "log",
        "log2", "log10", "log1p", "exp", "expm1", "cbrt", "pow", "hypot",
    ];
    !cfg!(all(target_arch = "x86_64", target_os = "linux", target_env = "gnu"))
        && LIBM.iter().any(|f| code.contains(&format!("Math.{f}(")) || code.contains(&format!("\"{f}\"")) || code.contains(&format!("'{f}'")))
}

/// Runs every case of `file` (under `tests/fixtures`); a case's `gap` note says it must still differ.
#[allow(dead_code)] // each test binary uses only some of these
pub async fn check(file: &str) {
    check_in(file, runtime()).await
}

/// `check` in the given runtime.
pub async fn check_in(file: &str, runtime: CodeMode) {
    // The recordings run with `TZ=UTC`, and the host time zone is process-wide: every test here pins the same one.
    unsafe { std::env::set_var("TZ", "UTC") };
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(file);
    let text = super::common::sanitize_surrogates(&std::fs::read_to_string(&path).unwrap());
    // Some results nest 255 deep (the value depth limit is 256), past serde_json's default recursion limit.
    let mut reader = serde_json::Deserializer::from_str(&text);
    reader.disable_recursion_limit();
    let cases: Vec<Json> = serde::Deserialize::deserialize(&mut reader).unwrap();
    let only = std::env::var("CASES_ONLY").ok();
    let strict = file.contains("0.11.0");
    let (mut failures, mut stale) = (Vec::new(), Vec::new());
    for case in &cases {
        let code = case["code"].as_str().unwrap();
        if let Some(only) = &only
            && !code.contains(only.as_str())
        {
            continue;
        }
        let ours = runtime.execute(code).await.to_json();
        // Recordings of 2.4.5 and later compare diagnostics as they read; older ones as `json_eq` maps them.
        let same = if strict { json_eq_strict(&ours, &case["result"]) } else { json_eq(&ours, &case["result"]) };
        // A program whose result 2.4.5 changed must still differ from its older recording.
        let gap = case.get("gap").is_some() || (!strict && super::common::changed_in_2_4_5(code));
        match (same, gap) {
            (false, false) if libm_dependent(code) => {}
            (false, false) => failures.push(format!("{code}\n  expected {}\n  got      {ours}", case["result"])),
            (true, true) => stale.push(code.to_string()),
            _ => {}
        }
    }
    let report = failures.join("\n\n");
    let name = file.replace('/', "-");
    std::fs::write(std::env::temp_dir().join(format!("oc-codemode-{name}.txt")), &report).ok();
    assert!(
        stale.is_empty(),
        "{file}: these cases now match; delete their gap notes:\n{}",
        stale.join("\n\n")
    );
    assert!(failures.is_empty(), "{file}: {} of {} differ:\n\n{report}", failures.len(), cases.len());
}

