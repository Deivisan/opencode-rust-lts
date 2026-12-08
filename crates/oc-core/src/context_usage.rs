//! Session context usage attribution (`core/session/context-usage.ts`, 2.4.6 #68429): the experimental
//! `session.contextUsage` / `session.contextRaw` reads, as pure functions over explicit inputs.
//!
//! The caller (the backend engine) resolves the session's active-epoch messages, the current model, the
//! rendered system/instruction/tool prompt parts (live from selection, or estimated from the stored
//! instruction baseline), the blob metadata media sizes need, and the model's window limits; this module
//! projects the messages onto the wire (`lower::to_llm_message`), attributes every part to a bucket,
//! calibrates each provider step's pending items to its measured prompt delta, and builds the usage and
//! raw views. Character counts are JS string lengths (UTF-16 code units), as upstream counts them.

use std::collections::{HashMap, HashSet};

use base64::Engine as _;
use oc_ai::types::{ContentPart, Role, ToolContent as LlmToolContent, ToolResultValue};
use oc_schema::message::{AssistantContent, Message as SessionMessage, ToolState};
use oc_schema::types::{AttachmentSource, FileAttachment, ModelRef};
use serde_json::{Map, Value};

use crate::compaction;
use crate::context_usage_classify::{
    bucket_for_source, classify_synthetic, classify_tool_call, estimate_tokens, estimate_tokens_default, is_global_agents_path,
    prompt_chars_per_token, route_system_update, snip, split_instruction_blocks,
};
pub use crate::context_usage_classify::GlobalPaths;
use crate::history::is_native_compaction;
use crate::lower::to_llm_message;

// ---------------------------------------------------------------------------------------------
// Output types (mirroring `schema/session-context-usage.ts`)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BucketId {
    Codemode,
    Files,
    Shell,
    Agents,
    Media,
    Compaction,
    Notices,
    Skills,
    AgentsGlobal,
    AgentsLocal,
    Mcp,
    CmCatalog,
    Baseline,
    Reasoning,
    Chat,
}

impl BucketId {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Codemode => "codemode",
            Self::Files => "files",
            Self::Shell => "shell",
            Self::Agents => "agents",
            Self::Media => "media",
            Self::Compaction => "compaction",
            Self::Notices => "notices",
            Self::Skills => "skills",
            Self::AgentsGlobal => "agents_global",
            Self::AgentsLocal => "agents_local",
            Self::Mcp => "mcp",
            Self::CmCatalog => "cm_catalog",
            Self::Baseline => "baseline",
            Self::Reasoning => "reasoning",
            Self::Chat => "chat",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemRefKind {
    System,
    Tools,
    Instruction,
    Message,
    Part,
    Compaction,
}

impl ItemRefKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Tools => "tools",
            Self::Instruction => "instruction",
            Self::Message => "message",
            Self::Part => "part",
            Self::Compaction => "compaction",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ItemRef {
    pub kind: ItemRefKind,
    pub source: Option<String>,
    pub message_id: Option<String>,
    pub part_id: Option<String>,
    pub index: Option<i64>,
    pub name: Option<String>,
    pub tool_name: Option<String>,
}

impl ItemRef {
    fn new(kind: ItemRefKind) -> ItemRef {
        ItemRef { kind, source: None, message_id: None, part_id: None, index: None, name: None, tool_name: None }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptSource {
    Live,
    Estimated,
}

impl PromptSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Estimated => "estimated",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct PromptPartInfo {
    pub label: String,
    pub source: String,
    pub chars: i64,
    pub tokens: i64,
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WindowInfo {
    pub measured: i64,
    pub limit: i64,
    pub compaction_trigger: Option<i64>,
    pub reserve: Option<i64>,
    pub last_output: i64,
    pub last_reasoning: i64,
    pub model: Option<ModelRef>,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct CacheTokens {
    pub input: i64,
    pub cache_read: i64,
    pub cache_write: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CacheInfo {
    pub last: CacheTokens,
    pub session: CacheTokens,
    pub misses: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MediaDim {
    pub width: i64,
    pub height: i64,
    pub mime: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MediaInfo {
    pub count: i64,
    pub bytes: i64,
    pub dims: Option<Vec<MediaDim>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PromptInfo {
    pub source: PromptSource,
    pub system: Vec<PromptPartInfo>,
    pub tools: Vec<PromptPartInfo>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BucketItemInfo {
    pub id: String,
    pub label: String,
    pub tokens: i64,
    pub chars: i64,
    pub r#ref: Option<ItemRef>,
    pub in_tok: Option<i64>,
    pub out_tok: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BucketInfo {
    pub id: BucketId,
    pub tokens: i64,
    pub count: i64,
    pub items: Vec<BucketItemInfo>,
    pub in_tok: Option<i64>,
    pub out_tok: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StepInfo {
    pub seq: i64,
    pub message_id: String,
    pub prompt: i64,
    pub input: i64,
    pub output: i64,
    pub reasoning: i64,
    pub cache_read: i64,
    pub cache_write: i64,
    pub delta: i64,
    pub primary: Option<BucketId>,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UsageInfo {
    pub session_id: String,
    pub through_seq: i64,
    pub compacted: bool,
    pub compaction_count: i64,
    pub estimated_total: i64,
    pub window: WindowInfo,
    pub cache: CacheInfo,
    pub media: MediaInfo,
    pub prompt: PromptInfo,
    pub buckets: Vec<BucketInfo>,
    pub steps: Vec<StepInfo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawSlot {
    System,
    Tools,
    Messages,
}

impl RawSlot {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Tools => "tools",
            Self::Messages => "messages",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawRole {
    System,
    Tools,
    User,
    Assistant,
    Tool,
}

impl RawRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Tools => "tools",
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Tool => "tool",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RawPartInfo {
    pub index: i64,
    pub slot: RawSlot,
    pub wire: String,
    pub role: RawRole,
    pub category: BucketId,
    pub title: String,
    pub chars: i64,
    pub tokens: i64,
    pub offset_tokens: i64,
    pub meta: Option<String>,
    pub r#ref: Option<ItemRef>,
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RawInfo {
    pub session_id: String,
    pub through_seq: i64,
    pub source: PromptSource,
    pub model: Option<ModelRef>,
    pub measured_prompt: i64,
    pub parts: Vec<RawPartInfo>,
}

// ---------------------------------------------------------------------------------------------
// Inputs
// ---------------------------------------------------------------------------------------------

/// A stored blob's facts media sizing needs (`BlobTable` row).
#[derive(Debug, Clone, PartialEq)]
pub struct BlobMeta {
    pub bytes: i64,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub mime: String,
}

/// One tool definition as the prompt estimator serializes it (`ToolDefinition`).
#[derive(Debug, Clone, PartialEq)]
pub struct ToolDefInput {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

/// The live selection's prompt inputs (`resolvePrompt`'s mounted branch): the agent's own system text,
/// the baseline rendered initial per instruction source, and (via [`ResolvePromptInput::tool_defs`]) the
/// request's tool definitions.
#[derive(Debug, Clone, PartialEq)]
pub struct LivePrompt {
    pub agent_id: String,
    pub agent_system: Option<String>,
    pub rendered_initial: Vec<(String, String)>,
}

/// Everything [`resolve_prompt`] needs beyond the messages.
#[derive(Debug, Clone)]
pub struct ResolvePromptInput {
    pub model: Option<ModelRef>,
    /// The catalog name for the model identity block (`Model.Service.get(...)?.name ?? model.id`); the
    /// caller resolves `None` catalogs to the model id, as the plain read has no catalog.
    pub model_name: Option<String>,
    pub live: Option<LivePrompt>,
    /// Cold instruction values dereferenced from the stored baseline (`initial_values`); unused live.
    pub raw_values: Map<String, Value>,
    pub tool_defs: Vec<ToolDefInput>,
    pub keep_text: bool,
    pub paths: GlobalPaths,
}

/// The model's window limits (`resolveWindowLimits`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct WindowLimits {
    pub limit: i64,
    pub compaction_trigger: Option<i64>,
    pub reserve: Option<i64>,
}

/// `resolveWindowLimits` over a catalog limit and the folded compaction buffer.
pub fn window_limits(limit: Option<&oc_ai::catalog::types::Limit>, buffer: Option<&oc_config::schema::CompactionBuffer>) -> WindowLimits {
    let Some(limit) = limit else { return WindowLimits::default() };
    let window = non_neg(compaction::input_window(limit.context, limit.input));
    if window <= 0 {
        return WindowLimits::default();
    }
    match compaction::calculate_ceiling(limit.context, limit.input, buffer) {
        None => WindowLimits { limit: window, ..Default::default() },
        Some(ceiling) => {
            let trigger = ceiling.clamp(0, window);
            WindowLimits { limit: window, compaction_trigger: Some(trigger), reserve: Some(window - trigger) }
        }
    }
}

/// One prepared context-usage read: the active epoch plus the resolved prompt and limits.
#[derive(Debug, Clone)]
pub struct PrepareInput {
    pub session_id: String,
    pub entries: Vec<(i64, SessionMessage)>,
    pub model: Option<ModelRef>,
    pub prompt: ResolvedPrompt,
    pub tool_blobs: HashMap<String, BlobMeta>,
    pub through_seq: i64,
    pub compaction_count: i64,
    pub limits: WindowLimits,
    pub paths: GlobalPaths,
}

// ---------------------------------------------------------------------------------------------
// Small helpers (upstream `nonNeg`, `snip`, `safeJson`, JS string lengths)
// ---------------------------------------------------------------------------------------------

fn non_neg(v: i64) -> i64 {
    v.max(0)
}

fn non_neg_u64(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

/// JS `string.length`: UTF-16 code units.
fn js_len(s: &str) -> i64 {
    s.encode_utf16().count() as i64
}

fn safe_json(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

fn non_empty(s: &str) -> Option<String> {
    (!s.is_empty()).then(|| s.to_string())
}

fn msg_ref(message_id: &str, index: Option<i64>, name: Option<String>, source: Option<String>) -> ItemRef {
    ItemRef {
        kind: ItemRefKind::Message,
        message_id: Some(message_id.to_string()),
        index,
        name: name.filter(|n| !n.is_empty()),
        source: source.filter(|s| !s.is_empty()),
        ..ItemRef::new(ItemRefKind::Message)
    }
}

const IMAGE_MIMES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];

/// Matches `isMediaMime` in context-usage.ts (and `isMediaAttachment` in to-llm-message.ts).
fn is_media_mime(mime: &str) -> bool {
    IMAGE_MIMES.contains(&mime) || mime == "application/pdf" || oc_tools::mime::AUDIO_VIDEO.contains(&mime)
}

fn is_media_ref(uri: &str) -> bool {
    oc_storage::stored::is_media_ref(uri)
}

fn ref_hash(uri: &str) -> &str {
    uri.strip_prefix("media:").unwrap_or(uri)
}

fn hash_of_b64(data: &str) -> Option<String> {
    let bytes = base64::engine::general_purpose::STANDARD.decode(data).ok()?;
    Some(oc_util::hash::sha256(&bytes))
}

fn ceil_4_3(bytes: i64) -> i64 {
    ((bytes as i128 * 4 + 2) / 3) as i64
}

fn round_3_4(len: usize) -> i64 {
    (len as f64 * 0.75).round() as i64
}

fn media_dim(meta: &BlobMeta, mime: &str) -> Option<MediaDim> {
    match (meta.width, meta.height) {
        (Some(w), Some(h)) if w > 0 && h > 0 => Some(MediaDim { width: w, height: h, mime: mime.to_string() }),
        _ => None,
    }
}

/// Sizes a user media file (`projectMessages`' media branch): a stored ref takes its blob's bytes and
/// dimensions; inline data is sized from its base64 length unless the same bytes are stored as a blob.
fn user_media_sizing(f: &FileAttachment, blobs: &HashMap<String, BlobMeta>) -> (i64, u64, Option<MediaDim>) {
    if let AttachmentSource::Uri { uri } = &f.source
        && is_media_ref(uri)
    {
        return match blobs.get(ref_hash(uri)) {
            Some(meta) => {
                let b64 = if meta.bytes > 0 { ceil_4_3(meta.bytes) as u64 } else { uri.len() as u64 };
                (meta.bytes, b64, media_dim(meta, &f.mime))
            }
            None => (0, uri.len() as u64, None),
        };
    }
    match hash_of_b64(&f.data).and_then(|h| blobs.get(&h)) {
        Some(meta) => {
            let b64 = if meta.bytes > 0 { ceil_4_3(meta.bytes) as u64 } else { f.data.len() as u64 };
            (meta.bytes, b64, media_dim(meta, &f.mime))
        }
        None => (round_3_4(f.data.len()), f.data.len() as u64, None),
    }
}

/// The extra bytes a text attachment contributes on top of its wired text (`bytes` of a ref file).
fn user_ref_bytes(f: &FileAttachment, blobs: &HashMap<String, BlobMeta>) -> i64 {
    if let AttachmentSource::Uri { uri } = &f.source
        && is_media_ref(uri)
    {
        return blobs.get(ref_hash(uri)).map(|m| m.bytes).unwrap_or(0);
    }
    0
}

// ---------------------------------------------------------------------------------------------
// Prompt resolution (`resolvePrompt`)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct SystemSlice {
    pub wire: String,
    pub source: String,
    pub label: String,
    pub category: BucketId,
    pub chars: i64,
    pub tokens: i64,
    pub text: Option<String>,
    pub r#ref: ItemRef,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedPrompt {
    pub source: PromptSource,
    pub system: Vec<SystemSlice>,
    pub tools: Vec<PromptPartInfo>,
}

fn tools_len(tools: &[PromptPartInfo]) -> i64 {
    if tools.is_empty() {
        0
    } else {
        tools.iter().map(|t| t.chars).sum::<i64>() + tools.len() as i64 + 1
    }
}

fn push_slice(system: &mut Vec<SystemSlice>, keep: bool, wire: String, source: &str, label: String, category: BucketId, text: &str, r#ref: ItemRef) {
    let chars = js_len(text);
    system.push(SystemSlice {
        tokens: estimate_tokens(chars, prompt_chars_per_token(source)),
        wire,
        source: source.to_string(),
        label,
        category,
        chars,
        text: keep.then(|| text.to_string()),
        r#ref,
    });
}

fn push_instruction(system: &mut Vec<SystemSlice>, slot: usize, keep: bool, paths: &GlobalPaths, key: &str, text: &str) {
    if text.is_empty() {
        return;
    }
    let wire = format!("system[{slot}] · {key}");
    if key == "core/instructions" || key == "core/cwd-instructions" {
        for block in split_instruction_blocks(text).into_iter().filter(|b| !b.is_empty()) {
            let line = block.split('\n').next().unwrap_or("");
            let file = line.strip_prefix("Instructions from: ").map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
            let cat = if file.as_deref().is_some_and(|f| is_global_agents_path(f, paths)) {
                BucketId::AgentsGlobal
            } else {
                BucketId::AgentsLocal
            };
            let label = file.clone().unwrap_or_else(|| key.to_string());
            push_slice(
                system,
                keep,
                wire.clone(),
                key,
                label,
                cat,
                &block,
                ItemRef { kind: ItemRefKind::Instruction, source: Some(key.to_string()), name: file, ..ItemRef::new(ItemRefKind::Instruction) },
            );
        }
        return;
    }
    let (label, name) = match key.strip_prefix("api/") {
        Some(rest) => (rest.to_string(), Some(rest.to_string())),
        None => (key.strip_prefix("core/").unwrap_or(key).to_string(), None),
    };
    push_slice(
        system,
        keep,
        wire,
        key,
        label.clone(),
        bucket_for_source(key),
        text,
        ItemRef { kind: ItemRefKind::Instruction, source: Some(key.to_string()), name, ..ItemRef::new(ItemRefKind::Instruction) },
    );
    let _ = label;
}

/// `resolvePrompt`: the system slices and tool parts a request to `model` would carry. Live when the
/// selection resolved (the caller passes `live`); otherwise estimated from the stored baseline.
pub fn resolve_prompt(input: &ResolvePromptInput) -> ResolvedPrompt {
    let live = input.live.as_ref();
    let tool_names: Vec<String> = match live {
        Some(_) => input.tool_defs.iter().map(|t| t.name.clone()).collect(),
        None => {
            if input.raw_values.contains_key("core/codemode") {
                vec!["execute".to_string()]
            } else {
                Vec::new()
            }
        }
    };
    let agent_system = live.and_then(|l| l.agent_system.as_deref()).filter(|s| !s.is_empty());
    let name_refs: Vec<&str> = tool_names.iter().map(String::as_str).collect();
    let raw_base = match agent_system {
        Some(s) => s.to_string(),
        None => crate::prompt::render(crate::prompt::SYSTEM, &name_refs),
    };
    let base_text = match (&agent_system, &input.model) {
        (Some(_), _) | (None, None) => raw_base.clone(),
        (None, Some(m)) => crate::prompt::optimize_apply(&raw_base, &m.id, &name_refs),
    };
    let base_src = if agent_system.is_some() {
        format!("agent/{}", live.map(|l| l.agent_id.as_str()).unwrap_or_default())
    } else if base_text != raw_base {
        "core/system-model".to_string()
    } else {
        "core/system".to_string()
    };

    let mut system: Vec<SystemSlice> = Vec::new();
    if !base_text.is_empty() {
        let label = if let Some(l) = live.filter(|_| agent_system.is_some()) {
            format!("Agent prompt: {}", l.agent_id)
        } else if base_text != raw_base {
            match &input.model {
                Some(m) => format!("Model system prompt ({})", m.id),
                None => "Base harness prompt".to_string(),
            }
        } else {
            "Base harness prompt".to_string()
        };
        push_slice(
            &mut system,
            input.keep_text,
            "system[0]".to_string(),
            &base_src.clone(),
            label,
            BucketId::Baseline,
            &base_text,
            ItemRef { kind: ItemRefKind::System, source: Some(base_src.clone()), ..ItemRef::new(ItemRefKind::System) },
        );
    }
    if let (Some(model), Some(model_name)) = (&input.model, &input.model_name) {
        let text = crate::prompt::identity(&crate::prompt::ModelIdentity {
            id: &model.id,
            name: model_name,
            provider_id: &model.provider_id,
        });
        let wire = format!("system[{}]", system.len());
        push_slice(
            &mut system,
            input.keep_text,
            wire,
            "plugin/identity",
            "Model identity".to_string(),
            BucketId::Baseline,
            &text,
            ItemRef { kind: ItemRefKind::System, source: Some("plugin/identity".into()), ..ItemRef::new(ItemRefKind::System) },
        );
    }

    let slot = system.len();
    match live {
        Some(l) => {
            for (key, text) in &l.rendered_initial {
                push_instruction(&mut system, slot, input.keep_text, &input.paths, key, text);
            }
        }
        None => {
            let mut keys: Vec<&String> = input.raw_values.keys().collect();
            keys.sort();
            for key in keys {
                let val = &input.raw_values[key];
                if key == "core/codemode" {
                    if let Ok(summary) = serde_json::from_value::<oc_codemode::catalog::Summary>(val.clone()) {
                        let rendered = oc_codemode::catalog::render(&summary);
                        push_instruction(&mut system, slot, input.keep_text, &input.paths, key, &rendered);
                        continue;
                    }
                }
                if key == "core/instructions" || key == "core/cwd-instructions" {
                    let files: Vec<(String, String)> = match val {
                        Value::Array(items) => items
                            .iter()
                            .filter_map(|v| {
                                let o = v.as_object()?;
                                Some((o.get("path")?.as_str()?.to_string(), o.get("content")?.as_str()?.to_string()))
                            })
                            .collect(),
                        Value::Object(o) => match (o.get("path").and_then(Value::as_str), o.get("content").and_then(Value::as_str)) {
                            (Some(p), Some(c)) => vec![(p.to_string(), c.to_string())],
                            _ => Vec::new(),
                        },
                        _ => Vec::new(),
                    };
                    if !files.is_empty() {
                        let text = files.iter().map(|(p, c)| format!("Instructions from: {p}\n{c}")).collect::<Vec<_>>().join("\n\n");
                        push_instruction(&mut system, slot, input.keep_text, &input.paths, key, &text);
                        continue;
                    }
                }
                let text = match val {
                    Value::String(s) => s.clone(),
                    other => safe_json(other),
                };
                push_instruction(&mut system, slot, input.keep_text, &input.paths, key, &text);
            }
        }
    }

    let tools = input
        .tool_defs
        .iter()
        .map(|t| {
            let text = format!(
                "{{\"name\":{},\"description\":{},\"inputSchema\":{}}}",
                safe_json(&Value::String(t.name.clone())),
                safe_json(&Value::String(t.description.clone())),
                safe_json(&t.input_schema)
            );
            let chars = js_len(&text);
            PromptPartInfo {
                label: t.name.clone(),
                source: format!("tool/{}", t.name),
                chars,
                tokens: estimate_tokens(chars, 3.5),
                text: input.keep_text.then_some(text),
            }
        })
        .filter(|t| t.chars > 0 || t.text.as_deref().is_some_and(|x| !x.is_empty()))
        .collect();

    ResolvedPrompt { source: if live.is_some() { PromptSource::Live } else { PromptSource::Estimated }, system, tools }
}

// ---------------------------------------------------------------------------------------------
// Message projection (`projectMessages`)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
struct RawDraft {
    slot: RawSlot,
    wire: String,
    role: RawRole,
    category: BucketId,
    title: String,
    chars: i64,
    tokens: i64,
    meta: Option<String>,
    r#ref: Option<ItemRef>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dir {
    In,
    Out,
}

#[derive(Debug, Clone, PartialEq)]
struct WireMedia {
    bytes: i64,
    dim: Option<MediaDim>,
}

#[derive(Debug, Clone, PartialEq)]
struct WireItem {
    part: RawDraft,
    gid: Option<String>,
    dir: Option<Dir>,
    is_cm: bool,
    media: Option<WireMedia>,
}

#[derive(Debug, Clone, PartialEq)]
struct StepEvent {
    seq: i64,
    message_id: String,
    prompt: i64,
    input: i64,
    output: i64,
    reasoning: i64,
    cache_read: i64,
    cache_write: i64,
}

#[derive(Debug, Clone, PartialEq)]
enum EpochItem {
    Wire(WireItem),
    Step(StepEvent),
}

fn to_role(role: Role) -> RawRole {
    match role {
        Role::System => RawRole::System,
        Role::Assistant => RawRole::Assistant,
        Role::Tool => RawRole::Tool,
        _ => RawRole::User,
    }
}

/// `partChars`: the character size of one wired content part.
fn part_chars(p: &ContentPart) -> i64 {
    match p {
        ContentPart::Text(t) => js_len(&t.text),
        ContentPart::Reasoning(r) => js_len(&r.text),
        ContentPart::Compaction(c) => c.text.clone().flatten().map(|t| js_len(&t)).unwrap_or(0),
        ContentPart::ToolCall(c) => js_len(&c.name) + js_len(&safe_json(&c.input)),
        ContentPart::ToolResult(r) => match &r.result {
            ToolResultValue::Content(items) => items
                .iter()
                .map(|c| match c {
                    LlmToolContent::Text { text } => js_len(text),
                    LlmToolContent::File { .. } => 0,
                })
                .sum(),
            ToolResultValue::Json(v) | ToolResultValue::Text(v) | ToolResultValue::Error(v) => match v {
                Value::String(s) => js_len(s),
                other => js_len(&safe_json(other)),
            },
        },
        ContentPart::Media(_) | ContentPart::Effort(_) => 0,
    }
}

type PutFn<'a> = Box<dyn FnMut(BucketId, String, i64, i64, ItemRef, Option<WireExtra>) + 'a>;

#[derive(Default)]
struct WireExtra {
    gid: Option<String>,
    dir: Option<Dir>,
    is_cm: bool,
    media: Option<WireMedia>,
    meta: Option<String>,
}

fn make_put<'a>(items: &'a mut Vec<EpochItem>, wire: String, role: RawRole) -> PutFn<'a> {
    Box::new(move |category: BucketId, title: String, chars: i64, tokens: i64, r#ref: ItemRef, extra: Option<WireExtra>| {
        let extra = extra.unwrap_or_default();
        items.push(EpochItem::Wire(WireItem {
            part: RawDraft {
                slot: RawSlot::Messages,
                wire: wire.clone(),
                role,
                category,
                title,
                chars,
                tokens,
                meta: extra.meta.clone(),
                r#ref: Some(r#ref),
            },
            gid: extra.gid.clone(),
            dir: extra.dir,
            is_cm: extra.is_cm,
            media: extra.media.clone(),
        }));
    })
}

fn pick_file<'a>(files: &[(usize, &'a FileAttachment)], fi: &mut usize, pred: impl Fn(&FileAttachment) -> bool, adv: bool) -> Option<(usize, &'a FileAttachment)> {
    let mut k = *fi;
    while k < files.len() && !pred(files[k].1) {
        k += 1;
    }
    let entry = files.get(k).copied();
    if adv {
        *fi = if entry.is_some() { k + 1 } else { k };
    }
    entry
}

fn file_ref_opts(hit: Option<(usize, &FileAttachment)>) -> (Option<i64>, Option<String>) {
    match hit {
        Some((index, f)) => (Some(index as i64), non_empty(f.name.as_deref().unwrap_or(""))),
        None => (None, None),
    }
}

/// The state input/metadata a tool part carries, as JSON values (`toolInput`/`state.metadata`).
fn tool_input_value(state: &ToolState) -> Value {
    match state {
        ToolState::Streaming { input } => serde_json::from_str(input).unwrap_or_else(|_| Value::String(input.clone())),
        ToolState::Running { input, .. } | ToolState::Completed { input, .. } | ToolState::Error { input, .. } => Value::Object(input.clone()),
    }
}

fn tool_metadata_value(state: &ToolState) -> Option<Value> {
    match state {
        ToolState::Completed { metadata, .. } => metadata.as_ref().map(|m| Value::Object(m.clone())),
        ToolState::Error { content: _, .. } => None,
        _ => None,
    }
}

fn project_messages(
    entries: &[(i64, SessionMessage)],
    target_model: &ModelRef,
    tool_blobs: &HashMap<String, BlobMeta>,
    paths: &GlobalPaths,
) -> Vec<EpochItem> {
    let mut items: Vec<EpochItem> = Vec::new();
    let mut mi: i64 = 0;

    for (seq, m) in entries {
        if let SessionMessage::Assistant(a) = m
            && let Some(t) = &a.tokens
        {
            let prompt = non_neg_u64(compaction::prompt_tokens(t));
            if prompt > 0 {
                items.push(EpochItem::Step(StepEvent {
                    seq: *seq,
                    message_id: a.id.clone(),
                    prompt,
                    input: non_neg_u64(t.input),
                    output: non_neg_u64(t.output),
                    reasoning: non_neg_u64(t.reasoning),
                    cache_read: non_neg_u64(t.cache.read),
                    cache_write: non_neg_u64(t.cache.write),
                }));
            }
        }
        let wired = to_llm_message(m, target_model, &target_model.provider_id);
        if wired.is_empty() {
            continue;
        }

        match m {
            SessionMessage::User { id, text, files, skills, .. } => {
                let wm = &wired[0];
                let skill_list: Vec<(usize, &oc_schema::types::SkillAttachment)> = skills
                    .as_deref()
                    .unwrap_or(&[])
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| s.text.is_some())
                    .collect();
                // Dedupe eligible inline media mentions exactly as the wired lowering does
                // (`lower::user_attachment_content`): images inline with a mention, first payload wins.
                let eligible = |f: &FileAttachment| {
                    IMAGE_MIMES.contains(&f.mime.as_str())
                        && matches!(f.source, AttachmentSource::Inline)
                        && f.mention.as_ref().is_some_and(|mn| !mn.text.is_empty())
                };
                let mut seen: HashMap<String, HashSet<String>> = HashMap::new();
                let file_list: Vec<(usize, &FileAttachment)> = files
                    .as_deref()
                    .unwrap_or(&[])
                    .iter()
                    .enumerate()
                    .filter_map(|(index, file)| {
                        if eligible(file) {
                            let meta = safe_json(&serde_json::json!([
                                file.mime,
                                file.name,
                                file.description,
                                file.mention.as_ref().map(|mn| mn.text.clone())
                            ]));
                            let payload = if let AttachmentSource::Uri { uri } = &file.source {
                                if is_media_ref(uri) { uri.clone() } else { file.data.clone() }
                            } else {
                                file.data.clone()
                            };
                            let set = seen.entry(meta).or_default();
                            if !set.insert(payload) {
                                return None;
                            }
                        }
                        Some((index, file))
                    })
                    .collect();
                let mut fi = 0usize;
                for (pi, p) in wm.content.iter().enumerate() {
                    let wire = if wm.content.len() > 1 { format!("messages[{mi}].content[{pi}]") } else { format!("messages[{mi}]") };
                    let mut put = make_put(&mut items, wire, RawRole::User);
                    match p {
                        ContentPart::Text(t) if pi < skill_list.len() => {
                            let (index, s) = skill_list[pi];
                            put(
                                BucketId::Skills,
                                s.name.clone(),
                                js_len(&t.text),
                                estimate_tokens_default(js_len(&t.text)),
                                msg_ref(id, Some(index as i64), non_empty(&s.name), None),
                                None,
                            );
                        }
                        ContentPart::Text(t) if !text.is_empty() && pi == skill_list.len() => {
                            let label = snip(text, 56);
                            put(
                                BucketId::Chat,
                                if label.is_empty() { "User message".into() } else { label },
                                js_len(&t.text),
                                estimate_tokens_default(js_len(&t.text)),
                                msg_ref(id, None, None, None),
                                None,
                            );
                        }
                        ContentPart::Text(t) if t.text.starts_with("\n\nAttached ") => {
                            let hit = pick_file(&file_list, &mut fi, |f| f.mime == "text/plain" || f.mime == "application/x-directory", true);
                            let extra = hit.map(|(_, f)| user_ref_bytes(f, tool_blobs)).unwrap_or(0);
                            let chars = js_len(&t.text) + extra;
                            let (index, name) = file_ref_opts(hit);
                            put(
                                BucketId::Files,
                                hit.and_then(|(_, f)| non_empty(f.name.as_deref().unwrap_or(""))).unwrap_or_else(|| "attachment".into()),
                                chars,
                                estimate_tokens_default(chars),
                                msg_ref(id, index, name, None),
                                None,
                            );
                        }
                        ContentPart::Text(t) => {
                            let hit = pick_file(&file_list, &mut fi, |f| is_media_mime(&f.mime), false);
                            let (index, name) = file_ref_opts(hit);
                            let snipped = snip(&t.text, 56);
                            let label = match hit.and_then(|(_, f)| non_empty(f.name.as_deref().unwrap_or(""))) {
                                Some(n) => n,
                                None if !snipped.is_empty() => snipped,
                                None => "attachment".into(),
                            };
                            put(
                                BucketId::Files,
                                label,
                                js_len(&t.text),
                                estimate_tokens_default(js_len(&t.text)),
                                msg_ref(id, index, name, None),
                                None,
                            );
                        }
                        ContentPart::Media(mp) => {
                            let hit = pick_file(&file_list, &mut fi, |f| is_media_mime(&f.mime), true);
                            let f = hit.map(|(_, f)| f);
                            let mime = f.map(|f| f.mime.clone()).unwrap_or_else(|| mp.media.media_type());
                            let (bytes, b64_len, dim) = match f {
                                Some(f) => user_media_sizing(f, tool_blobs),
                                None => (0, 0, None),
                            };
                            let name = f.and_then(|f| f.name.clone()).or_else(|| mp.filename.clone());
                            let r#ref = msg_ref(id, hit.map(|(i, _)| i as i64), name.clone().filter(|n| !n.is_empty()), None);
                            put(
                                BucketId::Media,
                                name.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| mime.clone()),
                                0,
                                non_neg(compaction::estimate_media(&mime, b64_len) as i64),
                                r#ref,
                                Some(WireExtra {
                                    meta: Some(mime.clone()),
                                    media: Some(WireMedia { bytes, dim }),
                                    ..Default::default()
                                }),
                            );
                        }
                        _ => {}
                    }
                }
            }
            SessionMessage::Synthetic { id, text, description, metadata, .. } => {
                let mut put = make_put(&mut items, format!("messages[{mi}]"), RawRole::User);
                let slices = classify_synthetic(text, description.as_deref(), metadata.as_ref(), js_len(text), paths);
                let many = slices.len() > 1;
                for (i, s) in slices.into_iter().enumerate() {
                    put(
                        s.cat,
                        s.label,
                        s.chars,
                        s.est,
                        msg_ref(id, many.then_some(i as i64), None, None),
                        None,
                    );
                }
            }
            SessionMessage::System { id, text, description, metadata, .. } => {
                let mut put = make_put(&mut items, format!("messages[{mi}]"), RawRole::System);
                for s in route_system_update(text, js_len(text), metadata.as_ref()) {
                    let label = match description.as_deref().filter(|d| !d.is_empty()) {
                        Some(d) => d.to_string(),
                        None if !s.source.is_empty() => s.source.clone(),
                        None => "system update".to_string(),
                    };
                    put(s.cat, label, s.chars, s.est, msg_ref(id, None, None, non_empty(&s.source)), None);
                }
            }
            SessionMessage::Skill { id, name, text, .. } => {
                let mut put = make_put(&mut items, format!("messages[{mi}]"), RawRole::User);
                put(
                    BucketId::Skills,
                    name.clone(),
                    js_len(text),
                    estimate_tokens_default(js_len(text)),
                    msg_ref(id, None, non_empty(name), None),
                    None,
                );
            }
            SessionMessage::Shell { id, command, .. } => {
                let chars: i64 = wired[0].content.iter().map(part_chars).sum();
                let label = snip(command, 48);
                let mut put = make_put(&mut items, format!("messages[{mi}]"), RawRole::User);
                put(
                    BucketId::Shell,
                    if label.is_empty() { "shell".into() } else { label },
                    chars,
                    estimate_tokens(chars, 3.5),
                    msg_ref(id, None, None, None),
                    None,
                );
            }
            SessionMessage::LocationSwitched { id, location, .. } => {
                let chars: i64 = wired[0].content.iter().map(part_chars).sum();
                let mut put = make_put(&mut items, format!("messages[{mi}]"), to_role(wired[0].role));
                put(
                    BucketId::Notices,
                    location.directory.clone(),
                    chars,
                    estimate_tokens_default(chars),
                    msg_ref(id, None, None, None),
                    None,
                );
            }
            SessionMessage::ModelSwitched { id, .. } => {
                let chars: i64 = wired[0].content.iter().map(part_chars).sum();
                let mut put = make_put(&mut items, format!("messages[{mi}]"), to_role(wired[0].role));
                put(
                    BucketId::Notices,
                    "Effort change".to_string(),
                    chars,
                    estimate_tokens_default(chars),
                    msg_ref(id, None, None, None),
                    None,
                );
            }
            SessionMessage::Compaction(c) => {
                let nat = is_native_compaction(m);
                let recent_len = c
                    .metadata
                    .as_ref()
                    .and_then(|md| md.get("recent"))
                    .and_then(Value::as_str)
                    .map(js_len)
                    .unwrap_or(0);
                for (wi, wm) in wired.iter().enumerate() {
                    let chars: i64 = wm.content.iter().map(part_chars).sum();
                    let summary_tok = if recent_len > 0 && recent_len < chars {
                        estimate_tokens_default(chars - recent_len) + estimate_tokens(recent_len, 3.1)
                    } else {
                        estimate_tokens(chars, if recent_len > 0 { 3.1 } else { 4.0 })
                    };
                    let tok = if nat {
                        wm.content.iter().map(compaction::estimate_part).sum::<u64>() as i64
                    } else {
                        summary_tok
                    };
                    let mut r#ref = ItemRef { kind: ItemRefKind::Compaction, message_id: Some(c.id.clone()), ..ItemRef::new(ItemRefKind::Compaction) };
                    if wired.len() > 1 {
                        r#ref.index = Some(wi as i64);
                    }
                    let mut put = make_put(&mut items, format!("messages[{}]", mi + wi as i64), to_role(wm.role));
                    put(
                        BucketId::Compaction,
                        if nat { "Native compaction window".into() } else { "Compaction checkpoint".into() },
                        chars,
                        tok,
                        r#ref,
                        None,
                    );
                }
            }
            SessionMessage::Assistant(a) => {
                let tools: HashMap<&str, &AssistantContent> = a
                    .content
                    .iter()
                    .filter_map(|c| match c {
                        AssistantContent::Tool { id, .. } => Some((id.as_str(), c)),
                        _ => None,
                    })
                    .collect();
                let rsn_parts: i64 = wired.iter().map(|wm| wm.content.iter().filter(|p| matches!(p, ContentPart::Reasoning(_))).count() as i64).sum();
                let rsn_tok: i64 = a.tokens.as_ref().map(|t| non_neg_u64(t.reasoning)).unwrap_or(0);
                let mut rsn_seen: i64 = 0;
                let meta_of = |id: &str| -> Option<Value> {
                    let AssistantContent::Tool { state, .. } = tools.get(id)? else { return None };
                    tool_metadata_value(state)
                };
                for (wi, wm) in wired.iter().enumerate() {
                    let role = to_role(wm.role);
                    for (pi, p) in wm.content.iter().enumerate() {
                        let wire = if wm.content.len() > 1 {
                            format!("messages[{}].content[{pi}]", mi + wi as i64)
                        } else {
                            format!("messages[{}]", mi + wi as i64)
                        };
                        let mut put = make_put(&mut items, wire, role);
                        match p {
                            ContentPart::Text(t) => {
                                let label = snip(&t.text, 56);
                                put(
                                    BucketId::Chat,
                                    if label.is_empty() { "Assistant reply".into() } else { label },
                                    js_len(&t.text),
                                    estimate_tokens_default(js_len(&t.text)),
                                    ItemRef {
                                        kind: ItemRefKind::Part,
                                        message_id: Some(a.id.clone()),
                                        index: Some(pi as i64),
                                        ..ItemRef::new(ItemRefKind::Part)
                                    },
                                    None,
                                );
                            }
                            ContentPart::Reasoning(r) => {
                                let tok = if rsn_tok > 0 && rsn_parts > 0 {
                                    let base = rsn_tok / rsn_parts + i64::from(rsn_seen < rsn_tok % rsn_parts);
                                    rsn_seen += 1;
                                    base
                                } else {
                                    estimate_tokens_default(js_len(&r.text))
                                };
                                let label = if r.text.is_empty() {
                                    "Encrypted thinking".to_string()
                                } else {
                                    let s = snip(&r.text, 56);
                                    if s.is_empty() { "Reasoning".into() } else { s }
                                };
                                put(
                                    BucketId::Reasoning,
                                    label,
                                    js_len(&r.text),
                                    tok,
                                    ItemRef {
                                        kind: ItemRefKind::Part,
                                        message_id: Some(a.id.clone()),
                                        index: Some(pi as i64),
                                        name: Some("reasoning".into()),
                                        ..ItemRef::new(ItemRefKind::Part)
                                    },
                                    None,
                                );
                            }
                            ContentPart::ToolCall(tc) => {
                                let cls = classify_tool_call(&tc.name, Some(&tc.input), meta_of(&tc.id).as_ref());
                                let chars = js_len(&tc.name) + js_len(&safe_json(&tc.input));
                                put(
                                    cls.cat,
                                    cls.label,
                                    chars,
                                    estimate_tokens(chars, 3.5),
                                    ItemRef {
                                        kind: ItemRefKind::Part,
                                        message_id: Some(a.id.clone()),
                                        part_id: Some(tc.id.clone()),
                                        tool_name: Some(tc.name.clone()),
                                        ..ItemRef::new(ItemRefKind::Part)
                                    },
                                    Some(WireExtra { gid: Some(format!("{}:{}", a.id, tc.id)), dir: Some(Dir::In), is_cm: cls.is_cm, ..Default::default() }),
                                );
                            }
                            ContentPart::ToolResult(tr) => {
                                let input = tools.get(tr.id.as_str()).map(|c| {
                                    let AssistantContent::Tool { state, .. } = c else { unreachable!() };
                                    tool_input_value(state)
                                });
                                let cls = classify_tool_call(&tr.name, input.as_ref(), meta_of(&tr.id).as_ref());
                                let r#ref = ItemRef {
                                    kind: ItemRefKind::Part,
                                    message_id: Some(a.id.clone()),
                                    part_id: Some(tr.id.clone()),
                                    tool_name: Some(tr.name.clone()),
                                    ..ItemRef::new(ItemRefKind::Part)
                                };
                                let mut text_chars: i64 = 0;
                                match &tr.result {
                                    ToolResultValue::Content(content) => {
                                        for (ci, c) in content.iter().enumerate() {
                                            match c {
                                                LlmToolContent::Text { text } => text_chars += js_len(text),
                                                LlmToolContent::File { uri, mime, name } => {
                                                    let blob = if is_media_ref(uri) {
                                                        tool_blobs.get(ref_hash(uri))
                                                    } else {
                                                        data_uri_payload(uri).and_then(hash_of_b64).and_then(|h| tool_blobs.get(&h))
                                                    };
                                                    let comma = if blob.is_none() && uri.starts_with("data:") { uri.find(',').map(|i| i as i64) } else { None };
                                                    let b64_len: u64 = if let Some(meta) = blob {
                                                        if meta.bytes > 0 { ceil_4_3(meta.bytes) as u64 } else { uri.len() as u64 }
                                                    } else if let Some(comma) = comma {
                                                        (uri.len() as i64 - comma - 1).max(0) as u64
                                                    } else {
                                                        uri.len() as u64
                                                    };
                                                    let bytes = if let Some(meta) = blob {
                                                        meta.bytes
                                                    } else if comma.is_some() {
                                                        round_3_4(b64_len as usize)
                                                    } else {
                                                        0
                                                    };
                                                    let mime2 = blob.map(|b| b.mime.clone()).unwrap_or_else(|| mime.clone());
                                                    let tok = compaction::estimate_media(&mime2, b64_len);
                                                    if tok == 0 {
                                                        continue;
                                                    }
                                                    let dim = blob.and_then(|b| media_dim(b, &mime2));
                                                    let mut mref = r#ref.clone();
                                                    mref.index = Some(ci as i64);
                                                    mref.name = name.clone().filter(|n| !n.is_empty());
                                                    put(
                                                        BucketId::Media,
                                                        name.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| mime2.clone()),
                                                        0,
                                                        tok as i64,
                                                        mref,
                                                        Some(WireExtra {
                                                            meta: Some(mime2.clone()),
                                                            media: Some(WireMedia { bytes, dim }),
                                                            ..Default::default()
                                                        }),
                                                    );
                                                }
                                            }
                                        }
                                    }
                                    ToolResultValue::Json(v) | ToolResultValue::Text(v) | ToolResultValue::Error(v) => {
                                        text_chars = match v {
                                            Value::String(s) => js_len(s),
                                            other => js_len(&safe_json(other)),
                                        };
                                    }
                                }
                                if text_chars > 0 {
                                    put(
                                        cls.cat,
                                        cls.label,
                                        text_chars,
                                        estimate_tokens(text_chars, 3.5),
                                        r#ref,
                                        Some(WireExtra {
                                            gid: Some(format!("{}:{}", a.id, tr.id)),
                                            dir: Some(Dir::Out),
                                            is_cm: cls.is_cm,
                                            ..Default::default()
                                        }),
                                    );
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            SessionMessage::AgentSwitched { .. } | SessionMessage::Idle { .. } => {}
        }
        mi += wired.len() as i64;
    }
    items
}

fn data_uri_payload(uri: &str) -> Option<&str> {
    let rest = uri.strip_prefix("data:")?;
    let comma = rest.find(',')?;
    Some(&rest[comma + 1..])
}

// ---------------------------------------------------------------------------------------------
// Attribution (`attributeEpoch`)
// ---------------------------------------------------------------------------------------------

#[derive(Default)]
struct MutItem {
    id: String,
    label: String,
    tokens: i64,
    chars: i64,
    r#ref: Option<ItemRef>,
    in_tok: i64,
    out_tok: i64,
}

#[derive(Default)]
struct MutBucket {
    tokens: i64,
    count: i64,
    in_tok: i64,
    out_tok: i64,
    items: Vec<MutItem>,
}

struct Attribution {
    last_step: Option<StepEvent>,
    estimated_total: i64,
    buckets: Vec<BucketInfo>,
    steps: Vec<StepInfo>,
    media: MediaInfo,
    cache: CacheInfo,
}

fn get_bucket<'a>(buckets: &'a mut Vec<(BucketId, MutBucket)>, id: BucketId) -> &'a mut MutBucket {
    if let Some(pos) = buckets.iter().position(|(b, _)| *b == id) {
        return &mut buckets[pos].1;
    }
    buckets.push((id, MutBucket::default()));
    &mut buckets.last_mut().unwrap().1
}

fn commit(
    buckets: &mut Vec<(BucketId, MutBucket)>,
    merged: &mut HashMap<String, (BucketId, usize)>,
    pending: &mut Vec<(BucketId, i64)>,
    top: &mut (i64, String),
    seq: &mut i64,
    ev: &WireItem,
    tokens: i64,
) {
    if tokens <= 0 {
        return;
    }
    let category = ev.part.category;
    let hit = ev.gid.as_ref().and_then(|gid| merged.get(gid).copied());
    {
        let b = get_bucket(buckets, category);
        b.tokens += tokens;
        if ev.is_cm && ev.dir == Some(Dir::In) {
            b.in_tok += tokens;
        }
        if ev.is_cm && ev.dir == Some(Dir::Out) {
            b.out_tok += tokens;
        }
    }
    if let Some((hit_cat, idx)) = hit {
        // The merged item lives in the bucket its first half landed in, even when this half
        // classifies elsewhere (upstream holds the item object, not a bucket slot).
        let hb = get_bucket(buckets, hit_cat);
        let it = &mut hb.items[idx];
        it.tokens += tokens;
        it.chars += ev.part.chars;
        if ev.dir == Some(Dir::In) {
            it.in_tok += tokens;
        }
        if ev.dir == Some(Dir::Out) {
            it.out_tok += tokens;
        }
    } else {
        *seq += 1;
        let id = ev.gid.clone().unwrap_or_else(|| format!("item:{seq}"));
        let b = get_bucket(buckets, category);
        let idx = b.items.len();
        b.items.push(MutItem {
            id,
            label: ev.part.title.clone(),
            tokens,
            chars: ev.part.chars,
            r#ref: ev.part.r#ref.clone(),
            in_tok: if ev.dir == Some(Dir::In) { tokens } else { 0 },
            out_tok: if ev.dir == Some(Dir::Out) { tokens } else { 0 },
        });
        b.count += 1;
        if let Some(gid) = &ev.gid {
            merged.insert(gid.clone(), (category, idx));
        }
    }
    match pending.iter_mut().find(|(c, _)| *c == category) {
        Some((_, t)) => *t += tokens,
        None => pending.push((category, tokens)),
    }
    if tokens > top.0 {
        *top = (tokens, ev.part.title.clone());
    }
}

fn attribute_epoch(items: &[EpochItem], prompt: &ResolvedPrompt, top_items: i64) -> Attribution {
    let mut buckets: Vec<(BucketId, MutBucket)> = Vec::new();
    for (i, s) in prompt.system.iter().enumerate() {
        if s.tokens <= 0 {
            continue;
        }
        let b = get_bucket(&mut buckets, s.category);
        b.tokens += s.tokens;
        b.count += 1;
        b.items.push(MutItem {
            id: format!("sys:{i}:{}", s.source),
            label: s.label.clone(),
            tokens: s.tokens,
            chars: s.chars,
            r#ref: Some(s.r#ref.clone()),
            in_tok: 0,
            out_tok: 0,
        });
    }
    if !prompt.tools.is_empty() {
        let chars = tools_len(&prompt.tools);
        let tokens = estimate_tokens(chars, 3.5);
        if tokens > 0 {
            let b = get_bucket(&mut buckets, BucketId::CmCatalog);
            b.tokens += tokens;
            b.count += 1;
            b.items.push(MutItem {
                id: "tools".to_string(),
                label: format!("Tool definitions ({})", prompt.tools.len()),
                tokens,
                chars,
                r#ref: Some(ItemRef::new(ItemRefKind::Tools)),
                in_tok: 0,
                out_tok: 0,
            });
        }
    }

    let last_idx = items.iter().rposition(|e| matches!(e, EpochItem::Step(_)));
    let end = last_idx.map(|i| i + 1).unwrap_or(items.len());
    let mut merged: HashMap<String, (BucketId, usize)> = HashMap::new();
    let mut steps: Vec<StepInfo> = Vec::new();
    let mut pending: Vec<(BucketId, i64)> = Vec::new();
    let mut pending_evs: Vec<&WireItem> = Vec::new();
    let mut dims: Vec<MediaDim> = Vec::new();
    let mut top: (i64, String) = (-1, String::new());
    let mut prev_prompt: Option<i64> = None;
    let mut last_step: Option<StepEvent> = None;
    let (mut tot_in, mut tot_cr, mut tot_cw, mut misses) = (0i64, 0i64, 0i64, 0i64);
    let (mut media_count, mut media_bytes) = (0i64, 0i64);
    let mut seq: i64 = 0;

    for ev in &items[..end] {
        match ev {
            EpochItem::Wire(w) => {
                if let Some(media) = &w.media {
                    media_count += 1;
                    media_bytes += media.bytes;
                    if let Some(dim) = &media.dim {
                        dims.push(dim.clone());
                    }
                }
                if w.part.tokens > 0 {
                    pending_evs.push(w);
                }
            }
            EpochItem::Step(step) => {
                let is_first = prev_prompt.is_none();
                let delta = if is_first { step.prompt } else { step.prompt - prev_prompt.unwrap() };
                if !is_first && delta < 0 {
                    if let Some(pos) = buckets.iter().position(|(b, _)| *b == BucketId::Reasoning) {
                        let rsn = &mut buckets[pos].1;
                        if rsn.tokens > 0 {
                            let keep = (rsn.tokens + delta).max(0);
                            let scale = keep as f64 / rsn.tokens as f64;
                            rsn.tokens = keep;
                            for it in rsn.items.iter_mut() {
                                it.tokens = (it.tokens as f64 * scale).round() as i64;
                            }
                            rsn.items.retain(|it| it.tokens > 0);
                            rsn.count = rsn.items.len() as i64;
                        }
                    }
                }
                // Auto-calibrate each post-initial step's pending items to the exact provider prompt
                // delta when the ratio is plausible.
                let est_sum: i64 = pending_evs.iter().map(|e| e.part.tokens).sum();
                let ratio = if !is_first && delta > 0 && est_sum > 0 { delta as f64 / est_sum as f64 } else { 1.0 };
                let use_delta = !is_first && delta > 0 && est_sum > 0 && (0.3..=3.0).contains(&ratio);
                let mut rem = delta;
                let n = pending_evs.len();
                for (idx, pe) in pending_evs.iter().enumerate() {
                    let tok = if use_delta {
                        if idx == n - 1 { rem.max(0) } else { (pe.part.tokens as f64 * ratio).round() as i64 }
                    } else {
                        pe.part.tokens
                    };
                    rem -= tok;
                    commit(&mut buckets, &mut merged, &mut pending, &mut top, &mut seq, pe, tok);
                }
                let mut primary: Option<BucketId> = None;
                let mut best: i64 = -1;
                for (cat, tok) in &pending {
                    if *tok > best {
                        primary = Some(*cat);
                        best = *tok;
                    }
                }
                if primary.is_none() && is_first && !prompt.system.is_empty() {
                    primary = Some(BucketId::Baseline);
                }
                let label_src = if !top.1.is_empty() {
                    top.1.clone()
                } else if is_first {
                    "initial request".to_string()
                } else {
                    "continuation".to_string()
                };
                let label: String = label_src.chars().take(64).collect();
                steps.push(StepInfo {
                    seq: step.seq,
                    message_id: step.message_id.clone(),
                    prompt: step.prompt,
                    input: step.input,
                    output: step.output,
                    reasoning: step.reasoning,
                    cache_read: step.cache_read,
                    cache_write: step.cache_write,
                    delta,
                    primary,
                    label,
                });
                tot_in += step.input;
                tot_cr += step.cache_read;
                tot_cw += step.cache_write;
                if steps.len() > 1 && step.prompt > 0 && (step.cache_read as f64 / step.prompt as f64) < 0.5 {
                    misses += 1;
                }
                prev_prompt = Some(step.prompt);
                last_step = Some(step.clone());
                pending.clear();
                pending_evs.clear();
                top = (-1, String::new());
            }
        }
    }
    if last_idx.is_none() {
        for pe in pending_evs.iter() {
            let tok = pe.part.tokens;
            commit(&mut buckets, &mut merged, &mut pending, &mut top, &mut seq, pe, tok);
        }
    }

    let top_n = top_items.max(0) as usize;
    let mut built: Vec<BucketInfo> = buckets
        .into_iter()
        .filter(|(_, b)| b.tokens > 0)
        .map(|(id, b)| {
            let mut its: Vec<MutItem> = b.items;
            its.sort_by(|a, c| c.tokens.cmp(&a.tokens));
            BucketInfo {
                id,
                tokens: b.tokens,
                count: b.count,
                in_tok: (id == BucketId::Codemode && b.in_tok > 0).then_some(b.in_tok),
                out_tok: (id == BucketId::Codemode && b.out_tok > 0).then_some(b.out_tok),
                items: its
                    .into_iter()
                    .take(top_n)
                    .map(|it| BucketItemInfo {
                        id: it.id,
                        label: it.label,
                        tokens: it.tokens,
                        chars: it.chars,
                        r#ref: it.r#ref,
                        in_tok: (id == BucketId::Codemode && it.in_tok > 0).then_some(it.in_tok),
                        out_tok: (id == BucketId::Codemode && it.out_tok > 0).then_some(it.out_tok),
                    })
                    .collect(),
            }
        })
        .collect();
    built.sort_by(|a, b| b.tokens.cmp(&a.tokens));

    let estimated_total: i64 = built.iter().map(|b| b.tokens).sum();
    let last = last_step.as_ref().map(|s| CacheTokens { input: s.input, cache_read: s.cache_read, cache_write: s.cache_write }).unwrap_or_default();
    let steps = steps[steps.len().saturating_sub(200)..].to_vec();
    Attribution {
        last_step,
        estimated_total,
        buckets: built,
        steps,
        media: MediaInfo { count: media_count, bytes: media_bytes, dims: (!dims.is_empty()).then_some(dims) },
        cache: CacheInfo { last, session: CacheTokens { input: tot_in, cache_read: tot_cr, cache_write: tot_cw }, misses },
    }
}

// ---------------------------------------------------------------------------------------------
// The two reads (`get` / `raw`)
// ---------------------------------------------------------------------------------------------

fn fallback_model() -> ModelRef {
    ModelRef { id: "unknown".into(), provider_id: "unknown".into(), variant: None }
}

fn projected(input: &PrepareInput) -> Vec<EpochItem> {
    let target = input.model.clone().unwrap_or_else(fallback_model);
    project_messages(&input.entries, &target, &input.tool_blobs, &input.paths)
}

pub fn usage(input: &PrepareInput, top_items: i64) -> UsageInfo {
    let items = projected(input);
    let attr = attribute_epoch(&items, &input.prompt, top_items);
    let last_step = attr.last_step.clone();
    UsageInfo {
        session_id: input.session_id.clone(),
        through_seq: non_neg(input.through_seq),
        compacted: input.compaction_count > 0,
        compaction_count: non_neg(input.compaction_count),
        estimated_total: attr.estimated_total,
        window: WindowInfo {
            measured: last_step.as_ref().map(|s| s.prompt).unwrap_or(0),
            limit: input.limits.limit,
            compaction_trigger: input.limits.compaction_trigger,
            reserve: input.limits.reserve,
            last_output: last_step.as_ref().map(|s| s.output).unwrap_or(0),
            last_reasoning: last_step.as_ref().map(|s| s.reasoning).unwrap_or(0),
            model: input.model.clone(),
        },
        cache: attr.cache,
        media: attr.media,
        prompt: PromptInfo {
            source: input.prompt.source,
            system: input
                .prompt
                .system
                .iter()
                .map(|s| PromptPartInfo { label: s.label.clone(), source: s.source.clone(), chars: s.chars, tokens: s.tokens, text: s.text.clone() })
                .collect(),
            tools: input.prompt.tools.clone(),
        },
        buckets: attr.buckets,
        steps: attr.steps,
    }
}

pub fn raw(input: &PrepareInput, include_prompt: bool) -> RawInfo {
    let items = projected(input);
    let mut parts: Vec<RawPartInfo> = Vec::new();
    let mut offset: i64 = 0;
    let mut push = |parts: &mut Vec<RawPartInfo>, offset: &mut i64, draft: RawDraft, text: Option<String>| {
        let tokens = non_neg(draft.tokens);
        let index = parts.len() as i64;
        parts.push(RawPartInfo {
            index,
            slot: draft.slot,
            wire: draft.wire,
            role: draft.role,
            category: draft.category,
            title: draft.title,
            chars: non_neg(draft.chars),
            tokens,
            offset_tokens: *offset,
            meta: draft.meta,
            r#ref: draft.r#ref,
            text,
        });
        *offset += tokens;
    };
    for s in &input.prompt.system {
        push(
            &mut parts,
            &mut offset,
            RawDraft {
                slot: RawSlot::System,
                wire: s.wire.clone(),
                role: RawRole::System,
                category: s.category,
                title: s.label.clone(),
                chars: s.chars,
                tokens: s.tokens,
                meta: None,
                r#ref: Some(s.r#ref.clone()),
            },
            if include_prompt { s.text.clone() } else { None },
        );
    }
    if !input.prompt.tools.is_empty() {
        let n = input.prompt.tools.len();
        let text = if include_prompt {
            Some(format!("[{}]", input.prompt.tools.iter().filter_map(|t| t.text.as_deref()).filter(|t| !t.is_empty()).collect::<Vec<_>>().join(",")))
        } else {
            None
        };
        let chars = text.as_ref().map(|t| js_len(t)).unwrap_or_else(|| tools_len(&input.prompt.tools));
        push(
            &mut parts,
            &mut offset,
            RawDraft {
                slot: RawSlot::Tools,
                wire: "tools.definitions[]".to_string(),
                role: RawRole::Tools,
                category: BucketId::CmCatalog,
                title: format!("Tool definitions ({n})"),
                chars,
                tokens: estimate_tokens(chars, 3.5),
                meta: Some(format!("{n} {}", if n == 1 { "tool" } else { "tools" })),
                r#ref: Some(ItemRef::new(ItemRefKind::Tools)),
            },
            text,
        );
    }
    let mut measured_prompt: i64 = 0;
    for it in &items {
        match it {
            EpochItem::Wire(w) => {
                let draft = w.part.clone();
                push(&mut parts, &mut offset, draft, None);
            }
            EpochItem::Step(s) => measured_prompt = s.prompt,
        }
    }
    RawInfo {
        session_id: input.session_id.clone(),
        through_seq: non_neg(input.through_seq),
        source: input.prompt.source,
        model: input.model.clone(),
        measured_prompt,
        parts,
    }
}

#[cfg(test)]
mod tests {
    // Ported from `core/test/session-context-usage.test.ts` (2.4.6 #68429) onto the pure functions:
    // same scenarios and expectations, with messages fabricated as serde_json values (the stored row
    // shape) instead of DB rows.
    use super::*;
    use serde_json::json;

    fn jmsg(v: Value) -> SessionMessage {
        serde_json::from_value(v).unwrap()
    }

    fn claude() -> ModelRef {
        ModelRef { id: "claude-sonnet-4".into(), provider_id: "anthropic".into(), variant: None }
    }

    fn paths() -> GlobalPaths {
        GlobalPaths { home: "/home/dev".into(), config: "/home/dev/.config/opencode".into() }
    }

    fn cold(raw_values: Map<String, Value>, keep_text: bool) -> ResolvedPrompt {
        resolve_prompt(&ResolvePromptInput {
            model: Some(claude()),
            model_name: Some("claude-sonnet-4".into()),
            live: None,
            raw_values,
            tool_defs: Vec::new(),
            keep_text,
            paths: paths(),
        })
    }

    fn input(entries: Vec<(i64, SessionMessage)>, prompt: ResolvedPrompt) -> PrepareInput {
        let through = entries.last().map(|(seq, _)| *seq).unwrap_or(0);
        PrepareInput {
            session_id: "ses_test".into(),
            entries,
            model: Some(claude()),
            prompt,
            tool_blobs: HashMap::new(),
            through_seq: through,
            compaction_count: 0,
            limits: WindowLimits::default(),
            paths: paths(),
        }
    }

    fn bucket<'a>(info: &'a UsageInfo, id: BucketId) -> Option<&'a BucketInfo> {
        info.buckets.iter().find(|b| b.id == id)
    }

    fn tool_part(id: &str, name: &str, input: Value, content: Vec<Value>, metadata: Option<Value>) -> Value {
        let mut state = json!({ "status": "completed", "input": input, "content": content });
        if let Some(m) = metadata {
            state["metadata"] = m;
        }
        json!({
            "type": "tool",
            "id": id,
            "name": name,
            "state": state,
            "time": { "created": 1, "ran": 2, "completed": 3 },
        })
    }

    fn assistant(id: &str, tokens: Value, content: Vec<Value>) -> SessionMessage {
        jmsg(json!({
            "type": "assistant",
            "id": id,
            "agent": "build",
            "model": { "id": "claude-sonnet-4", "providerID": "anthropic" },
            "finish": "tool-calls",
            "tokens": tokens,
            "content": content,
            "time": { "created": 1, "completed": 2 },
        }))
    }

    // session-context-usage.test.ts case 1: unscaled buckets, merged tool pairs, cache misses,
    // topItems, encrypted reasoning, global/local split.
    #[test]
    fn core_case_unscaled_buckets_merges_and_cache() {
        let mut raw_values = Map::new();
        raw_values.insert(
            "core/instructions".into(),
            json!([
                { "path": "/home/dev/.config/opencode/AGENTS.md", "content": "Global rules: be concise." },
                { "path": "/project/AGENTS.md", "content": "Local rules: keep PRs small." },
            ]),
        );
        raw_values.insert("core/codemode".into(), json!({ "catalog": "execute(code)" }));

        let entries = vec![
            (
                1,
                jmsg(json!({
                    "type": "user", "id": "msg_u1", "text": "Run a quick inspection.",
                    "skills": [
                        { "id": "sk_empty", "name": "empty" },
                        { "id": "sk_audit", "name": "audit", "text": "Always verify token math." },
                    ],
                    "time": { "created": 1 },
                })),
            ),
            (
                2,
                jmsg(json!({
                    "type": "system", "id": "msg_sys1",
                    "text": "<system-update>Catalog refreshed.</system-update>",
                    "metadata": { "instructionSources": ["core/codemode", "core/skill-guidance"] },
                    "time": { "created": 1 },
                })),
            ),
            (
                3,
                assistant(
                    "msg_a1",
                    json!({ "input": 200, "output": 120, "reasoning": 300, "cache": { "read": 800, "write": 100 } }),
                    vec![
                        json!({ "type": "reasoning", "text": "", "native": { "signature": "enc_sig" } }),
                        tool_part(
                            "call_cm1",
                            "execute",
                            json!({ "code": "return await tools.custom.ping()" }),
                            vec![json!({ "type": "text", "text": "pong ".repeat(40) })],
                            Some(json!({ "toolCalls": [{ "tool": "custom.ping", "input": {} }] })),
                        ),
                        tool_part("call_r1", "read", json!({ "path": "a.ts" }), vec![json!({ "type": "text", "text": "alpha ".repeat(30) })], None),
                        tool_part("call_r2", "read", json!({ "path": "b.ts" }), vec![json!({ "type": "text", "text": "beta ".repeat(50) })], None),
                    ],
                ),
            ),
            (
                4,
                assistant(
                    "msg_a2",
                    json!({ "input": 1600, "output": 90, "reasoning": 0, "cache": { "read": 200, "write": 200 } }),
                    vec![json!({ "type": "text", "text": "All done!" })],
                ),
            ),
        ];
        let prompt = cold(raw_values, false);
        let prepared = input(entries, prompt);
        let usage = usage(&prepared, 1);
        let raw = raw(&prepared, false);

        assert_eq!(usage.prompt.source, PromptSource::Estimated);
        assert_eq!(usage.through_seq, 4);
        assert!(!usage.compacted);
        assert_eq!(usage.window.measured, 2000);
        assert_eq!(usage.window.limit, 0);
        assert_eq!(usage.window.last_output, 90);
        assert_eq!(usage.estimated_total, usage.buckets.iter().map(|b| b.tokens).sum::<i64>());
        assert_eq!(usage.cache.misses, 1);
        assert_eq!(usage.cache.last, CacheTokens { input: 1600, cache_read: 200, cache_write: 200 });
        assert_eq!(usage.cache.session, CacheTokens { input: 1800, cache_read: 1000, cache_write: 300 });
        assert_eq!(usage.steps.len(), 2);
        assert_eq!(usage.steps[0].seq, 3);
        assert_eq!(usage.steps[1].delta, 900);

        assert!(bucket(&usage, BucketId::AgentsGlobal).is_some_and(|b| b.tokens > 0));
        assert!(bucket(&usage, BucketId::AgentsLocal).is_some_and(|b| b.tokens > 0));

        let reasoning_raw = raw.parts.iter().find(|p| p.category == BucketId::Reasoning).expect("reasoning part");
        assert_eq!(reasoning_raw.tokens, 300);
        assert!(bucket(&usage, BucketId::Reasoning).is_some_and(|b| b.tokens > 300));

        let files = bucket(&usage, BucketId::Files).expect("files bucket");
        assert_eq!(files.count, 2);
        assert_eq!(files.items.len(), 1);
        assert_eq!(files.items[0].label, "b.ts");

        let cm = bucket(&usage, BucketId::Codemode).expect("codemode bucket");
        assert_eq!(cm.count, 1);
        assert!(cm.in_tok.unwrap_or(0) > 0 && cm.out_tok.unwrap_or(0) > 0);
        assert_eq!(cm.in_tok.unwrap_or(0) + cm.out_tok.unwrap_or(0), cm.tokens);
        let cm_ref = cm.items[0].r#ref.as_ref().expect("codemode item ref");
        assert_eq!(cm_ref.kind, ItemRefKind::Part);
        assert_eq!(cm_ref.message_id.as_deref(), Some("msg_a1"));
        assert_eq!(cm_ref.tool_name.as_deref(), Some("execute"));
        assert_eq!(raw.parts.iter().filter(|p| p.r#ref.as_ref().is_some_and(|r| r.part_id.as_deref() == cm_ref.part_id.as_deref())).count(), 2);

        // Final reply appears in raw with sequential offsets; refs align 1:1 between views.
        assert!(raw.parts.iter().any(|p| p.r#ref.as_ref().is_some_and(|r| r.message_id.as_deref() == Some("msg_a2"))));
        let mut off = 0;
        for p in &raw.parts {
            assert_eq!(p.offset_tokens, off);
            off += p.tokens;
        }
        for b in &usage.buckets {
            for it in &b.items {
                if let Some(r) = &it.r#ref {
                    assert!(raw.parts.iter().any(|p| p.r#ref.as_ref() == Some(r)), "ref {r:?} missing in raw");
                }
            }
        }

        // routeSystemUpdate reads metadata.instructionSources[0].
        let mut metadata = Map::new();
        metadata.insert("instructionSources".into(), json!(["core/mcp-guidance"]));
        let spans = crate::context_usage_classify::route_system_update("<system-update>x</system-update>", 29, Some(&metadata));
        assert_eq!(spans[0].cat, BucketId::Mcp);
    }

    // session-context-usage.test.ts case 2: media sizing from inline data, and from a blob's stored
    // bytes/dimensions when the same payload is a stored blob.
    #[test]
    fn media_sized_from_data_and_blob_meta() {
        use base64::Engine as _;
        let b64 = |n: usize, byte: u8| base64::engine::general_purpose::STANDARD.encode(vec![byte; n]);
        let img_data = b64(12_000, 7);
        let aud_data = b64(65_000, 9);
        let vid_data = b64(1_500_000, 3);
        let entries = vec![
            (
                1,
                jmsg(json!({
                    "type": "user", "id": "msg_u1", "text": "Check media.",
                    "files": [
                        { "mime": "application/octet-stream", "name": "skip.bin", "data": b64(1, 120), "source": { "type": "inline" } },
                        { "mime": "image/png", "name": "shot.png", "data": img_data.clone(), "source": { "type": "inline" } },
                        { "mime": "audio/mpeg", "name": "clip.mp3", "data": aud_data.clone(), "source": { "type": "inline" } },
                    ],
                    "time": { "created": 1 },
                })),
            ),
            (
                2,
                assistant(
                    "msg_a1",
                    json!({ "input": 500, "output": 40, "reasoning": 0, "cache": { "read": 0, "write": 0 } }),
                    vec![{
                        let mut p = tool_part("call_vid", "read", json!({ "path": "demo.mp4" }), vec![], None);
                        p["state"]["content"] = json!([{ "type": "file", "mime": "video/mp4", "name": "demo.mp4", "uri": format!("data:video/mp4;base64,{vid_data}") }]);
                        p
                    }],
                ),
            ),
            (
                3,
                assistant(
                    "msg_a2",
                    json!({ "input": 600, "output": 20, "reasoning": 0, "cache": { "read": 4000, "write": 0 } }),
                    vec![json!({ "type": "text", "text": "Looks good." })],
                ),
            ),
        ];
        let mut prepared = input(entries, cold(Map::new(), false));
        // The image payload is a stored blob with dimensions.
        let hash = hash_of_b64(&img_data).expect("hashable data");
        prepared.tool_blobs.insert(
            hash,
            BlobMeta { bytes: 12_000, width: Some(800), height: Some(600), mime: "image/png".into() },
        );
        let usage = usage(&prepared, 12);
        let raw = raw(&prepared, false);

        let expected_tokens = crate::compaction::estimate_media("image/png", (12_000f64 * 4.0 / 3.0).ceil() as u64)
            + crate::compaction::estimate_media("audio/mpeg", aud_data.len() as u64)
            + crate::compaction::estimate_media("video/mp4", vid_data.len() as u64);
        assert_eq!(usage.media.count, 3);
        assert_eq!(usage.media.bytes, 12_000 + round_3_4(aud_data.len()) + round_3_4(vid_data.len()));
        assert_eq!(usage.media.dims, Some(vec![MediaDim { width: 800, height: 600, mime: "image/png".into() }]));
        assert_eq!(
            raw.parts.iter().filter(|p| p.category == BucketId::Media).map(|p| p.tokens).sum::<i64>(),
            expected_tokens as i64
        );
        assert!(bucket(&usage, BucketId::Media).is_some_and(|b| b.tokens > 0));
    }

    // session-context-usage.test.ts case 3: compaction boundary + recent text, live prompt tools part.
    #[test]
    fn compaction_boundary_live_prompt_raw_tools() {
        let entries = vec![
            (
                3,
                jmsg(json!({
                    "type": "compaction", "id": "msg_cmp", "status": "completed", "reason": "auto",
                    "summary": "Earlier work completed.",
                    "metadata": { "keepID": "msg_kept", "recent": "Kept tail note for recent-context." },
                    "time": { "created": 1 },
                })),
            ),
            (4, jmsg(json!({ "type": "user", "id": "msg_u2", "text": "Continue.", "time": { "created": 1 } }))),
        ];
        let prompt = resolve_prompt(&ResolvePromptInput {
            model: Some(claude()),
            model_name: Some("claude-sonnet-4".into()),
            live: Some(LivePrompt {
                agent_id: "build".into(),
                agent_system: None,
                rendered_initial: vec![(
                    "core/instructions".into(),
                    "Instructions from: /home/dev/.config/opencode/AGENTS.md\nGlobal\n\nInstructions from: /project/AGENTS.md\nLocal".into(),
                )],
            }),
            raw_values: Map::new(),
            tool_defs: vec![
                ToolDefInput { name: "execute".into(), description: "Run JS".into(), input_schema: json!({ "type": "object" }) },
                ToolDefInput { name: "skill".into(), description: "Load skill".into(), input_schema: json!({ "type": "object" }) },
            ],
            keep_text: true,
            paths: paths(),
        });
        let mut prepared = input(entries, prompt);
        prepared.compaction_count = 1;
        prepared.through_seq = 4;
        let usage = usage(&prepared, 12);
        let raw = raw(&prepared, true);

        assert!(usage.compacted);
        assert_eq!(usage.compaction_count, 1);
        assert_eq!(usage.prompt.source, PromptSource::Live);
        assert!(!raw.parts.iter().any(|p| p.r#ref.as_ref().is_some_and(|r| r.message_id.as_deref() == Some("msg_old"))));
        let cmp = raw.parts.iter().find(|p| p.r#ref.as_ref().is_some_and(|r| r.kind == ItemRefKind::Compaction)).expect("compaction part");
        assert_eq!(cmp.r#ref.as_ref().unwrap().message_id.as_deref(), Some("msg_cmp"));
        assert!(cmp.chars > ("Earlier work completed.".len() + "Kept tail note for recent-context.".len()) as i64);
        assert!(usage.buckets.iter().any(|b| b.id == BucketId::AgentsGlobal));
        assert!(usage.buckets.iter().any(|b| b.id == BucketId::AgentsLocal));
        let tools = raw.parts.iter().find(|p| p.slot == RawSlot::Tools).expect("tools part");
        assert_eq!(tools.r#ref.as_ref().map(|r| r.kind), Some(ItemRefKind::Tools));
        assert_eq!(tools.chars, js_len(tools.text.as_deref().unwrap()));
    }

    // session-context-usage.test.ts case 5: zero-usage steps ignored; indices preserved across
    // deduplicated inline media.
    #[test]
    fn zero_usage_steps_and_media_dedupe_indices() {
        let mention = |text: &str, start: u64, end: u64| json!({ "text": text, "start": start, "end": end });
        let entries = vec![
            (
                1,
                jmsg(json!({
                    "type": "user", "id": "msg_u1", "text": "compare @img.png @pasted.png",
                    "files": [
                        { "mime": "image/png", "name": "img.png", "data": "iVBORw0KGgo=", "source": { "type": "inline" }, "mention": mention("@img.png", 8, 16) },
                        { "mime": "image/png", "name": "img.png", "data": "iVBORw0KGgo=", "source": { "type": "inline" }, "mention": mention("@img.png", 8, 16) },
                        { "mime": "image/bmp", "name": "skip.bmp", "data": "iVBORw0KGgo=", "source": { "type": "inline" } },
                        { "mime": "application/pdf", "name": "spec.pdf", "data": "JVBERi0xLjQK", "source": { "type": "inline" } },
                        { "mime": "image/png", "name": "pasted.png", "data": "AAAA", "source": { "type": "inline" }, "mention": mention("@pasted.png", 17, 28) },
                        { "mime": "image/png", "name": "pasted.png", "data": "AQID", "source": { "type": "inline" }, "mention": mention("@pasted.png", 17, 28) },
                    ],
                    "time": { "created": 1 },
                })),
            ),
            (
                2,
                assistant(
                    "msg_a1",
                    json!({ "input": 5000, "output": 100, "reasoning": 400, "cache": { "read": 0, "write": 0 } }),
                    vec![json!({ "type": "reasoning", "text": "" }), json!({ "type": "text", "text": "working" })],
                ),
            ),
            (
                3,
                assistant(
                    "msg_a2",
                    json!({ "input": 0, "output": 0, "reasoning": 0, "cache": { "read": 0, "write": 0 } }),
                    vec![json!({ "type": "text", "text": "done" })],
                ),
            ),
        ];
        let prepared = input(entries, cold(Map::new(), false));
        let usage = usage(&prepared, 12);
        let raw = raw(&prepared, false);

        assert_eq!(usage.through_seq, 3);
        assert_eq!(usage.window.measured, 5000);
        assert_eq!(usage.steps.len(), 1);
        assert_eq!(usage.steps[0].seq, 2);
        let media: Vec<(Option<i64>, String, Option<String>)> = raw
            .parts
            .iter()
            .filter(|p| p.category == BucketId::Media)
            .map(|p| (p.r#ref.as_ref().and_then(|r| r.index), p.title.clone(), p.meta.clone()))
            .collect();
        assert_eq!(
            media,
            vec![
                (Some(0), "img.png".into(), Some("image/png".into())),
                (Some(3), "spec.pdf".into(), Some("application/pdf".into())),
                (Some(4), "pasted.png".into(), Some("image/png".into())),
                (Some(5), "pasted.png".into(), Some("image/png".into())),
            ]
        );
        assert_eq!(usage.media.count, 4);
    }

    #[test]
    fn empty_session_has_only_prompt_buckets() {
        let prepared = input(Vec::new(), cold(Map::new(), false));
        let usage = usage(&prepared, 12);
        assert_eq!(usage.through_seq, 0);
        assert!(usage.steps.is_empty());
        assert_eq!(usage.window.measured, 0);
        assert!(bucket(&usage, BucketId::Baseline).is_some_and(|b| b.tokens > 0));
        assert_eq!(usage.estimated_total, usage.buckets.iter().map(|b| b.tokens).sum::<i64>());
        // `raw(includePrompt)` prepares with keep_text (per-call, as upstream's loadAndPrepare and
        // the backend's context_usage_prepare do), so the text-carrying read needs its own prepare.
        let raw_prepared = input(Vec::new(), cold(Map::new(), true));
        let raw = raw(&raw_prepared, true);
        assert_eq!(raw.measured_prompt, 0);
        assert!(raw.parts.iter().all(|p| p.slot == RawSlot::System));
        assert!(raw.parts.iter().all(|p| p.text.is_some()));
    }
}
