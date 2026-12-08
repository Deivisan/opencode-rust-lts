//! Bucket classification for context usage (`core/session/context-usage-classify.ts`, 2.4.6 #68429):
//! which bucket a tool call, a synthetic notice or a system update belongs to, and the shared token
//! estimates the usage/raw attribution runs on.

use serde_json::{Map, Value};

use crate::context_usage::BucketId;

/// `GlobalPaths`: the home and config roots the global-vs-local AGENTS.md split reads.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GlobalPaths {
    pub home: String,
    pub config: String,
}

const FILE_INNER: [&str; 6] = ["read", "edit", "write", "grep", "glob", "ls"];
const FILE_DIRECT: [&str; 7] = ["read", "edit", "write", "grep", "glob", "ls", "list"];
const SHELL_TOOLS: [&str; 2] = ["shell", "bash"];

fn norm(s: &str) -> String {
    s.replace('\\', "/").trim_end_matches('/').to_lowercase()
}

fn str_field<'a>(v: Option<&'a Value>, key: &str) -> &'a str {
    v.and_then(|v| v.as_object()).and_then(|o| o.get(key)).and_then(Value::as_str).unwrap_or("")
}

/// `snip`/`compact`: whitespace collapsed, trimmed, cut to `max` characters.
pub fn snip(s: &str, max: usize) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(max).collect()
}

/// Estimates tokens from chars (4.0 prose default; pass 3.5 for dense code, schemas, or tool I/O).
/// `Math.round` semantics: exact halves round up.
pub fn estimate_tokens(chars: i64, cpt: f64) -> i64 {
    if chars > 0 { (chars as f64 / cpt).round() as i64 } else { 0 }
}

pub fn estimate_tokens_default(chars: i64) -> i64 {
    estimate_tokens(chars, 4.0)
}

pub fn prompt_chars_per_token(source: &str) -> f64 {
    if source == "core/codemode" || source.starts_with("tool/") || source.starts_with("api/") { 3.5 } else { 4.0 }
}

pub fn is_global_agents_path(raw_path: &str, paths: &GlobalPaths) -> bool {
    let n = norm(raw_path);
    let cfg = norm(&paths.config);
    if !cfg.is_empty() && n.starts_with(&format!("{cfg}/")) {
        return true;
    }
    let home = norm(&paths.home);
    !home.is_empty() && n.starts_with(&format!("{home}/."))
}

/// `SOURCE_BUCKET` / `bucketForSource`.
pub fn bucket_for_source(key: &str) -> BucketId {
    match key {
        "core/codemode" | "core/codemode-agents" => BucketId::CmCatalog,
        "core/mcp-guidance" => BucketId::Mcp,
        "core/skill-guidance" => BucketId::Skills,
        "core/instructions" | "core/cwd-instructions" => BucketId::AgentsLocal,
        _ => BucketId::Baseline,
    }
}

/// `classifyToolCall`: the bucket (and label) a tool call/result pair is attributed to. Code Mode
/// `execute` calls are attributed to the inner tools they ran in `metadata.toolCalls` when they are
/// uniform; anything else stays `codemode` and is flagged `is_cm` for the in/out split.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCallClass {
    pub cat: BucketId,
    pub label: String,
    pub is_cm: bool,
}

#[derive(PartialEq, Eq, Hash, Clone, Copy)]
enum InnerKind {
    Files,
    Shell,
    Other,
}

pub fn classify_tool_call(name: &str, input: Option<&Value>, metadata: Option<&Value>) -> ToolCallClass {
    let inp = input;
    if name == "execute" {
        let calls: Vec<&Value> = metadata
            .and_then(|m| m.as_object())
            .and_then(|o| o.get("toolCalls"))
            .and_then(Value::as_array)
            .map(|a| a.iter().collect())
            .unwrap_or_default();
        let mut kinds: Vec<InnerKind> = Vec::new();
        let (mut path, mut cmd, mut tool) = (String::new(), String::new(), String::new());
        for c in calls {
            let Some(obj) = c.as_object() else { continue };
            let inner = obj.get("tool").and_then(Value::as_str).unwrap_or("");
            if tool.is_empty() && !inner.is_empty() {
                tool = inner.to_string();
            }
            let ci = obj.get("input");
            if path.is_empty() {
                path = str_field(ci, "path").to_string();
            }
            if cmd.is_empty() {
                cmd = str_field(ci, "command").to_string();
            }
            let kind = if FILE_INNER.contains(&inner) {
                InnerKind::Files
            } else if SHELL_TOOLS.contains(&inner) {
                InnerKind::Shell
            } else {
                InnerKind::Other
            };
            if !kinds.contains(&kind) {
                kinds.push(kind);
            }
        }
        if kinds.len() == 1 && kinds[0] == InnerKind::Files {
            return ToolCallClass { cat: BucketId::Files, label: if path.is_empty() { "execute".into() } else { path }, is_cm: false };
        }
        if kinds.len() == 1 && kinds[0] == InnerKind::Shell {
            let label = snip(&cmd, 48);
            return ToolCallClass { cat: BucketId::Shell, label: if label.is_empty() { "shell".into() } else { label }, is_cm: false };
        }
        return ToolCallClass {
            cat: BucketId::Codemode,
            label: if tool.is_empty() { "execute".into() } else { format!("execute ({tool})") },
            is_cm: true,
        };
    }
    if name == "skill" {
        let label = str_field(inp, "id");
        return ToolCallClass { cat: BucketId::Skills, label: if label.is_empty() { "skill".into() } else { label.into() }, is_cm: false };
    }
    if name == "subagent" || name == "task" {
        let label = snip(str_field(inp, "description"), 48);
        return ToolCallClass { cat: BucketId::Agents, label: if label.is_empty() { name.into() } else { label }, is_cm: false };
    }
    if FILE_DIRECT.contains(&name) {
        let mut label = str_field(inp, "path");
        if label.is_empty() {
            label = str_field(inp, "filePath");
        }
        if label.is_empty() {
            label = str_field(inp, "pattern");
        }
        return ToolCallClass {
            cat: BucketId::Files,
            label: if label.is_empty() { name.into() } else { label.into() },
            is_cm: false,
        };
    }
    if SHELL_TOOLS.contains(&name) {
        let label = snip(str_field(inp, "command"), 48);
        return ToolCallClass { cat: BucketId::Shell, label: if label.is_empty() { "shell".into() } else { label }, is_cm: false };
    }
    ToolCallClass { cat: BucketId::Codemode, label: name.into(), is_cm: true }
}

/// One slice of a synthetic message (`classifySynthetic`): a per-file instruction block, or the whole
/// notice routed by `metadata.source`.
#[derive(Debug, Clone, PartialEq)]
pub struct SyntheticSlice {
    pub cat: BucketId,
    pub label: String,
    pub chars: i64,
    pub est: i64,
}

/// Splits on `\n\n(?=Instructions from: )` (a blank line before an instructions header), as the regex
/// split in `classifySynthetic`/`resolvePrompt` does.
pub fn split_instruction_blocks(text: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut start = 0;
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'\n' && bytes[i + 1] == b'\n' && text[i + 2..].starts_with("Instructions from: ") {
            blocks.push(text[start..i].to_string());
            start = i + 2;
            i = start;
            continue;
        }
        i += 1;
    }
    blocks.push(text[start..].to_string());
    blocks
}

pub fn classify_synthetic(
    text: &str,
    description: Option<&str>,
    metadata: Option<&Map<String, Value>>,
    js_len: i64,
    paths: &GlobalPaths,
) -> Vec<SyntheticSlice> {
    let instr = metadata.and_then(|m| m.get("instruction")).and_then(Value::as_object);
    let files: Vec<String> = instr
        .and_then(|o| o.get("paths"))
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|p| p.as_str().filter(|s| !s.is_empty()).map(str::to_string)).collect())
        .unwrap_or_default();
    if !files.is_empty() {
        let blocks = if files.len() > 1 { split_instruction_blocks(text) } else { vec![text.to_string()] };
        let share = ((js_len as f64 / files.len() as f64).round() as i64).max(1);
        return files
            .iter()
            .enumerate()
            .map(|(i, file)| {
                let cat = if is_global_agents_path(file, paths) { BucketId::AgentsGlobal } else { BucketId::AgentsLocal };
                let chars = if blocks.len() == files.len() { blocks[i].encode_utf16().count() as i64 } else { share };
                SyntheticSlice { cat, label: file.clone(), chars, est: estimate_tokens_default(chars).max(1) }
            })
            .collect();
    }
    let src = metadata.and_then(|m| m.get("source")).and_then(Value::as_str).unwrap_or("");
    let hit: Option<(BucketId, f64)> = match src {
        "subagent" => Some((BucketId::Agents, 4.0)),
        "codemode" => Some((BucketId::Codemode, 3.5)),
        "shell" => Some((BucketId::Shell, 3.5)),
        _ => None,
    };
    let (cat, cpt) = hit.unwrap_or((BucketId::Notices, 4.0));
    let desc = description.unwrap_or("");
    let label = if !desc.is_empty() {
        desc.to_string()
    } else if hit.is_some() {
        src.to_string()
    } else if !src.is_empty() {
        format!("{src} notice")
    } else {
        "notice".into()
    };
    vec![SyntheticSlice { cat, label, chars: js_len, est: estimate_tokens(js_len, cpt) }]
}

/// One slice of a durable system message (`routeSystemUpdate`): its bucket comes from the first
/// `metadata.instructionSources` entry.
#[derive(Debug, Clone, PartialEq)]
pub struct SystemSlice {
    pub source: String,
    pub cat: BucketId,
    pub chars: i64,
    pub est: i64,
}

pub fn route_system_update(text: &str, js_len: i64, metadata: Option<&Map<String, Value>>) -> Vec<SystemSlice> {
    if text.is_empty() {
        return Vec::new();
    }
    let source = metadata
        .and_then(|m| m.get("instructionSources"))
        .and_then(Value::as_array)
        .and_then(|a| a.iter().filter_map(Value::as_str).find(|s| !s.is_empty()))
        .unwrap_or("")
        .to_string();
    let cat = if source.is_empty() { BucketId::Notices } else { bucket_for_source(&source) };
    vec![SystemSlice {
        est: estimate_tokens(js_len, prompt_chars_per_token(&source)).max(1),
        source,
        cat,
        chars: js_len,
    }]
}
