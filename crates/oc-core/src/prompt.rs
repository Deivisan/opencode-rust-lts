//! System prompt assembly (`session/system-prompt.ts`, `plugin/optimize.ts`, `plugin/identity.ts`)
//! and request shaping (`session/model-request.ts` output limit + media rules).

use oc_ai::types::{ContentPart, Message, ToolContent, ToolResultValue};

pub const SYSTEM: &str = include_str!("../../../assets/prompt/system/default.txt");
const GPT: &str = include_str!("../../../assets/prompt/system/gpt.txt");
const ASTRA: &str = include_str!("../../../assets/prompt/system/gpt-astra.txt");
const GPT_6_2: &str = include_str!("../../../assets/prompt/system/gpt-6.2.txt");
const META: &str = include_str!("../../../assets/prompt/system/meta.txt");
const TRINITY: &str = include_str!("../../../assets/prompt/system/trinity.txt");
const ANTHROPIC: &str = include_str!("../../../assets/prompt/system/anthropic.txt");

/// Model ids that take the GPT-6.2 prompt (`GPT_6_2` in `plugin/optimize.ts`), matched anywhere in the id.
const GPT_6_2_IDS: &[&str] = &["gpt-6.2", "gpt-6-2", "gpt-62", "gpt-latest", "gpt-sol-latest", "gpt-astra-latest", "gpt-terra-latest"];

/// `SessionSystemPrompt.render`: replaces the first `${OPENCODE_TOOL_GUIDANCE}`.
pub fn render(prompt: &str, tools: &[&str]) -> String {
    let mut lines: Vec<&str> = Vec::new();
    if tools.contains(&"shell") {
        lines.push("- Prefer dedicated tools over shell commands; fall back to the shell when a tool cannot do what you need.");
        lines.push("- Do not chain shell commands with separators like `echo \"====\";` or `printf '---'`; the output becomes noisy in a way that makes the user's side of the conversation worse.");
    }
    if tools.contains(&"write") {
        lines.push("- Use the write tool to create files or completely replace their content. Prefer using the edit tool for targeted changes.");
    }
    if tools.contains(&"edit") {
        lines.push("- Use the edit tool for targeted changes to existing text files. It replaces the exact text in `oldString` with `newString`, and the values must differ. By default, `oldString` must occur exactly once. If it occurs multiple times, include more surrounding context to make it unique or set `replaceAll` to true to replace every occurrence.");
    }
    prompt.replacen("${OPENCODE_TOOL_GUIDANCE}", &lines.join("\n"), 1)
}

pub struct ModelIdentity<'a> {
    /// Catalog model id (`Model.Info.id`).
    pub id: &'a str,
    pub name: &'a str,
    pub provider_id: &'a str,
}

impl<'a> ModelIdentity<'a> {
    /// The request's model as the prompt plugins see it (`OptimizePlugin.resolveModel`): its listed info, or
    /// `Model.Info.default` (named after its id) for a model hidden from the list, such as the one Copilot Auto
    /// picked.
    pub fn of(model: &'a oc_ai::catalog::types::ModelInfo) -> Self {
        let name = if model.enabled { model.name.as_str() } else { model.id.as_str() };
        ModelIdentity { id: &model.id, name, provider_id: &model.provider_id }
    }
}

/// System parts for primary/compaction/generate requests:
/// `[base (agent.system || system.txt, then model-family hooks), identity, baseline]`.
pub fn system_parts(agent_system: Option<&str>, tools: &[&str], model: &ModelIdentity, baseline: &str) -> Vec<String> {
    let base = match agent_system {
        Some(s) => s.to_string(),
        None => family(render(SYSTEM, tools), tools, model),
    };
    let guidance = oc_tools::tools::opencode::system_hint(tools).unwrap_or_default().to_string();
    [base, identity(model), baseline.to_string(), guidance].into_iter().filter(|p| !p.is_empty()).collect()
}

/// The system parts of a request without history (Code Mode's `llm()`, `SessionGenerate` with `history: false`):
/// the caller's `system` text, which the model-family hooks rewrite when the agent has no system prompt of its own
/// (`OptimizePlugin` changes `event.system[0]` only when there is one), then the identity inserted at index 1.
pub fn stateless_parts(system: Option<&str>, agent_system: bool, tools: &[&str], model: &ModelIdentity) -> Vec<String> {
    let mut parts: Vec<String> = system.map(|s| s.to_string()).into_iter().collect();
    if !agent_system && let Some(first) = parts.first_mut() {
        *first = family(std::mem::take(first), tools, model);
    }
    parts.insert(parts.len().min(1), identity(model));
    parts
}

/// `OptimizePlugin.apply` (2.4.6 #68429): the pure model-family transform over `base` for `model_id` and
/// `tool_names`, matching the registered optimize plugins ([`family`]).
pub fn optimize_apply(base: &str, model_id: &str, tool_names: &[&str]) -> String {
    family(
        base.to_string(),
        tool_names,
        &ModelIdentity { id: model_id, name: model_id, provider_id: "" },
    )
}

/// `IdentityPlugin.identity` (exported for context usage, 2.4.6).
pub fn identity(model: &ModelIdentity) -> String {
    format!("# Your Model\n- Name: {}\n- Provider ID: {}\n- Model ID: {}", model.name, model.provider_id, model.id)
}

/// The model-family hooks (`OptimizePlugin`): each matching family's template overrides or is appended to `base`.
fn family(mut base: String, tools: &[&str], model: &ModelIdentity) -> String {
    let id = model.id.to_lowercase();
    // Derived from Codex's prompts, where GPT-6.2 Sol and Astra share the same core instructions.
    let gpt_6_2 = GPT_6_2_IDS.iter().any(|prefix| id.contains(prefix));
    let gpt = if gpt_6_2 {
        GPT_6_2
    } else if id.contains("astra") {
        ASTRA
    } else {
        GPT
    };
    let hooks: [(bool, &str, bool); 4] = [
        (gpt_6_2 || id.contains("gpt"), gpt, false),
        (id.contains("claude"), ANTHROPIC, true),
        (id.contains("trinity"), TRINITY, false),
        (id.contains("muse"), META, true),
    ];
    for (matched, template, append) in hooks {
        if !matched {
            continue;
        }
        let rendered = render(template, tools);
        base = if append { format!("{base}\n\n{rendered}") } else { rendered };
    }
    base
}

/// The request's system parts: the instruction baseline carries its sources as
/// `metadata.experimental.instructions` (`[{key, text}]`, `model-request.ts` `baseTranscript`), for
/// request hooks; no protocol sends the metadata.
pub fn system_request(parts: Vec<String>, initial: &str, rendered: &[(String, String)]) -> Vec<oc_ai::types::SystemPart> {
    let mut tagged = false;
    parts
        .into_iter()
        .enumerate()
        .map(|(i, text)| {
            let mut part = oc_ai::types::SystemPart::text(text);
            if i > 0 && !tagged && !initial.is_empty() && part.text == initial {
                tagged = true;
                let sources: Vec<serde_json::Value> = rendered.iter().map(|(key, text)| serde_json::json!({ "key": key, "text": text })).collect();
                part.metadata = serde_json::json!({ "experimental": { "instructions": sources } }).as_object().cloned();
            }
            part
        })
        .collect()
}

/// System part the built-in `opencode.tools` plugin appends on every `context`, `compaction` and
/// `generate` hook (core/src/tool/plugin/opencode.ts) where the request offers `execute`; see
/// [`oc_tools::tools::opencode::system_hint`] for the direct-tool variant.
pub const SESSION_MOVE_GUIDANCE: &str = oc_tools::tools::opencode::SYSTEM_HINT;

/// Whether a system part is the `opencode.tools` worktree hint, in either variant.
pub fn is_session_move_guidance(text: &str) -> bool {
    text == oc_tools::tools::opencode::SYSTEM_HINT || text == oc_tools::tools::opencode::SYSTEM_HINT_DIRECT
}

/// Share of the window a primary turn leaves unused when its output limit is fitted to the room left
/// (`WINDOW_HEADROOM`). Providers count a few tokens more than we do (chat template, tool schemas), and strict ones
/// reject input plus output past the window. Compaction sizes its summary against its own reserve instead.
pub const WINDOW_HEADROOM: f64 = 0.01;

/// `outputLimit` (`model-request.ts`): the catalog limit, fitted to the room the prompt leaves in the context
/// window less `headroom`. `input` is `(measured, estimated)`.
pub fn output_limit(limit_output: u64, limit_context: u64, input: Option<(u64, u64)>, headroom: f64) -> u64 {
    let requested = (if limit_output > 0 { limit_output } else { 32_000 }).min(256_000);
    let Some((measured, estimated)) = input else { return requested };
    if limit_context == 0 {
        return requested;
    }
    let window = (limit_context as f64 * (1.0 - headroom)).floor() as i64;
    let room = window - measured as i64 - (estimated as f64 * 1.15).ceil() as i64;
    requested.min(room.max(1_024) as u64)
}

fn modality(mime: &str) -> Option<&'static str> {
    if mime.starts_with("image/") {
        Some("image")
    } else if mime.starts_with("audio/") {
        Some("audio")
    } else if mime.starts_with("video/") {
        Some("video")
    } else if mime == "application/pdf" {
        Some("pdf")
    } else {
        None
    }
}

/// xAI rejects any other image type (e.g. GIF) with invalid_image, and the stored image would fail every later turn.
const XAI_IMAGE_MIMES: [&str; 3] = ["image/png", "image/jpeg", "image/webp"];

/// Only Gemini's protocols carry audio and video; other protocols reject them, even for a model that lists the
/// modality (e.g. a Gemini model behind an OpenAI Chat-compatible route) (2.4.6, #68388).
const AUDIO_VIDEO_APIS: [&str; 2] = ["generate-content", "interactions"];

/// What a `replaceMedia` callback asks for: nothing, a text replacement, or a repaired MIME type
/// (upstream `string | { mime } | undefined`, 2.4.6 #69008).
enum MediaUpdate {
    None,
    Text(String),
    RepairMime(String),
}

/// An inline payload as `replaceMedia` hands it over: base64 text or raw bytes.
enum MediaInline<'a> {
    Base64(&'a str),
    Bytes(&'a [u8]),
}

/// A media item as `replaceMedia` hands it to its callback.
struct MediaItem<'a> {
    mime: String,
    name: Option<&'a str>,
    inline: Option<MediaInline<'a>>,
}

impl MediaItem<'_> {
    /// Decoded payload, decoded on demand: upstream's `data()` is only consulted for PDFs, so
    /// base64 decoding never runs for the other callbacks (bound-media counting stays cheap).
    fn data(&self) -> Option<Vec<u8>> {
        use base64::Engine;
        match self.inline {
            Some(MediaInline::Bytes(bytes)) => Some(bytes.to_vec()),
            Some(MediaInline::Base64(data)) => {
                let cleaned: Vec<u8> = data.bytes().filter(|byte| !byte.is_ascii_whitespace()).collect();
                base64::engine::general_purpose::STANDARD.decode(cleaned).ok()
            }
            None => None,
        }
    }
}

/// The payload of a `data:...;base64,` URI (upstream `/^data:[^,]*;base64,/i`, payload after the
/// first comma).
fn data_uri_base64(uri: &str) -> Option<&str> {
    if !uri.get(..5).is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:")) {
        return None;
    }
    let comma = uri.find(',')?;
    let segment = &uri[5..comma];
    if segment.len() < 7 || !segment.get(segment.len() - 7..).is_some_and(|tail| tail.eq_ignore_ascii_case(";base64")) {
        return None;
    }
    Some(&uri[comma + 1..])
}

/// `unsupportedMedia` (2.4.6, #69008/#68911): stored media is classified by its essence; image
/// payloads are validated and sniffed, and a PDF that needs a password is replaced outright.
fn unsupported_media(media: &MediaItem, capabilities_input: &[String], provider: &str, api: Option<&str>) -> MediaUpdate {
    // Stored media can carry any case or parameters (MCP servers report them as-is), so classify
    // the bare type (2.4.6, #68390).
    let declared = oc_tools::mime::essence(&media.mime);
    let Some(md) = modality(&declared) else { return MediaUpdate::None };
    let label = media.name.map(|n| format!("\"{n}\"")).unwrap_or_else(|| md.to_string());
    let mut mime = declared.clone();
    if md == "image" {
        if let Some(inline) = &media.inline {
            let valid = match inline {
                MediaInline::Base64(data) => oc_tools::mime::is_valid_base64(data),
                MediaInline::Bytes(bytes) => !bytes.is_empty(),
            };
            if !valid {
                return MediaUpdate::Text(format!(
                    "ERROR: Cannot read {label} (the image data is empty or not valid base64). Inform the user."
                ));
            }
            let detected = match inline {
                MediaInline::Base64(data) => oc_tools::mime::detect_media_from_base64(data),
                MediaInline::Bytes(bytes) => oc_tools::mime::detect_media(&bytes[..bytes.len().min(64)]),
            };
            if let Some(detected) = detected {
                if !detected.starts_with("image/") {
                    return MediaUpdate::Text(format!(
                        "ERROR: Cannot read {label} (unsupported image format: {detected}). Inform the user."
                    ));
                }
                mime = detected.to_string();
            }
        }
    }
    // xAI's allow-list compares the possibly repaired type, as upstream.
    let unsupported = if !capabilities_input.iter().any(|c| c.starts_with(md))
        || ((md == "audio" || md == "video") && api.is_some_and(|api| !AUDIO_VIDEO_APIS.contains(&api)))
    {
        Some(md.to_string())
    } else if provider == "xai" && md == "image" && !XAI_IMAGE_MIMES.contains(&mime.as_str()) {
        Some(mime.clone())
    } else {
        None
    };
    if let Some(unsupported) = unsupported {
        return MediaUpdate::Text(format!(
            "ERROR: Cannot read {label} (this model does not support {unsupported} input). Inform the user."
        ));
    }
    // Providers reject a PDF that needs a password, and the stored one would fail every later turn.
    if md == "pdf" {
        if let Some(bytes) = media.data() {
            if oc_util::pdf::needs_password(&bytes) {
                return MediaUpdate::Text(format!(
                    "ERROR: Cannot read {label} (the PDF is password protected). Inform the user and ask for a copy without a password."
                ));
            }
        }
    }
    if mime != declared { MediaUpdate::RepairMime(mime) } else { MediaUpdate::None }
}

/// `replaceMedia`: replaces media with text or a repaired MIME type; messages without changes are
/// left unchanged. Only the MIME type changes on repair — remote sources keep their part as-is.
fn replace_media(messages: &mut [Message], mut replace: impl FnMut(&MediaItem) -> MediaUpdate) {
    for msg in messages.iter_mut() {
        for part in msg.content.iter_mut() {
            match part {
                ContentPart::Media(m) => {
                    let update = {
                        let inline = match &m.media.source {
                            oc_ai::media::MediaSource::Bytes { data, .. } => Some(MediaInline::Bytes(data)),
                            oc_ai::media::MediaSource::Base64 { data, .. } => Some(MediaInline::Base64(data)),
                            _ => None,
                        };
                        let item = MediaItem { mime: m.media.media_type(), name: m.filename.as_deref(), inline };
                        replace(&item)
                    };
                    match update {
                        MediaUpdate::None => {}
                        MediaUpdate::Text(text) => *part = ContentPart::text(text),
                        MediaUpdate::RepairMime(new_mime) => {
                            match &mut m.media.source {
                                oc_ai::media::MediaSource::Bytes { media_type, .. }
                                | oc_ai::media::MediaSource::Base64 { media_type, .. } => {
                                    *media_type = new_mime;
                                }
                                _ => {}
                            }
                        }
                    }
                }
                ContentPart::ToolResult(r) => {
                    let ToolResultValue::Content(items) = &mut r.result else { continue };
                    for tool_item in items.iter_mut() {
                        let extracted = match tool_item {
                            ToolContent::File { uri, mime, name } => {
                                Some((mime.clone(), name.clone(), data_uri_base64(uri).map(str::to_string)))
                            }
                            _ => None,
                        };
                        let Some((mime, name, base64)) = extracted else { continue };
                        let update = {
                            let inline = base64.as_deref().map(MediaInline::Base64);
                            let item = MediaItem { mime, name: name.as_deref(), inline };
                            replace(&item)
                        };
                        match update {
                            MediaUpdate::None => {}
                            MediaUpdate::Text(text) => *tool_item = ToolContent::Text { text },
                            MediaUpdate::RepairMime(new_mime) => {
                                if let ToolContent::File { uri, mime, .. } = tool_item {
                                    if let Some(payload) = &base64 {
                                        *uri = format!("data:{new_mime};base64,{payload}");
                                    }
                                    *mime = new_mime;
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// `unsupportedParts`: replace media the model cannot read. `api` is the model's API name (`model.api.name`);
/// audio/video are refused on any API but `generate-content`/`interactions` even when the model lists the
/// modality. `None` (a caller with no resolved model) skips that hard gate, as upstream's `api === undefined`.
pub fn unsupported_parts(messages: &mut [Message], capabilities_input: &[String], provider: &str, api: Option<&str>) {
    replace_media(messages, |m| unsupported_media(m, capabilities_input, provider, api));
}

/// Remote and provider-referenced media carry no local payload and never count toward the inline budget.
/// (`SessionModelRequest.mediaBytes`, exported for compaction's token estimates in 2.4.6 #68645.)
pub(crate) fn encoded_len(m: &oc_ai::media::MediaAsset) -> usize {
    match &m.source {
        oc_ai::media::MediaSource::Base64 { data, .. } => data.len(),
        oc_ai::media::MediaSource::Bytes { data, .. } => data.len().div_ceil(3) * 4,
        _ => 0,
    }
}

pub const REMOVED_IMAGE: &str = "[This image was removed to reduce the request size and is no longer visible. Do not make claims about its contents from memory. If needed, retrieve it again with an available tool or ask the user to attach it again.]";
const IMAGE_BYTES_TRIGGER: usize = 25 * 1024 * 1024;
const IMAGE_BYTES_TARGET: usize = 15 * 1024 * 1024;
// Audio and video are larger and fewer, so they keep a few of the newest within a budget of their own. Together
// with the image budget a request stays under Gemini's 100 MB inline limit (2.4.6, #68388).
const AUDIO_VIDEO_TRIGGER_BYTES: usize = 60 * 1024 * 1024;
const AUDIO_VIDEO_TRIGGER_COUNT: usize = 4;
const AUDIO_VIDEO_TARGET_BYTES: usize = 30 * 1024 * 1024;
const AUDIO_VIDEO_TARGET_COUNT: usize = 2;

fn media_kind(mime: &str) -> Option<crate::media_limit::MediaKind> {
    use crate::media_limit::MediaKind;
    // `Mime.essence`: parameters such as `; charset=binary` do not change the modality.
    let essence = mime.split(';').next().unwrap_or(mime).trim().to_lowercase();
    if essence.starts_with("image/") {
        Some(MediaKind::Image)
    } else if essence.starts_with("audio/") {
        Some(MediaKind::Audio)
    } else if essence.starts_with("video/") {
        Some(MediaKind::Video)
    } else if essence == "application/pdf" {
        Some(MediaKind::Pdf)
    } else {
        None
    }
}

fn removed_note(media: &MediaItem) -> String {
    use crate::media_limit::MediaKind;
    match media_kind(&media.mime) {
        Some(MediaKind::Image) => REMOVED_IMAGE.to_string(),
        kind => {
            let label = match kind {
                Some(MediaKind::Pdf) => "PDF",
                Some(kind) => kind.as_str(),
                None => "attachment",
            };
            format!(
                "[This {label} was removed to reduce the request size and is no longer available. Do not make claims about its contents from memory. If needed, read {} again or ask the user to attach it again.]",
                media.name.unwrap_or("the file")
            )
        }
    }
}

fn for_each_media(messages: &[Message], mut visit: impl FnMut(&str, usize)) {
    for part in messages.iter().flat_map(|m| m.content.iter()) {
        match part {
            ContentPart::Media(m) => visit(&m.media.media_type(), encoded_len(&m.media)),
            ContentPart::ToolResult(r) => {
                if let ToolResultValue::Content(items) = &r.result {
                    for item in items {
                        if let ToolContent::File { uri, mime, .. } = item {
                            visit(mime, if uri.starts_with("data:") { uri.len() } else { 0 });
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

/// `measureMedia`: counts sendable media parts per kind and sums their inline byte size in `boundMedia` units.
pub struct MeasuredMedia {
    pub counts: crate::media_limit::MediaCounts,
    pub bytes: usize,
}

pub fn measure_media(messages: &[Message]) -> MeasuredMedia {
    let mut counts = crate::media_limit::MediaCounts::default();
    let mut bytes = 0usize;
    for_each_media(messages, |mime, size| {
        if let Some(kind) = media_kind(mime) {
            counts.increment(kind);
            bytes += size;
        }
    });
    MeasuredMedia { counts, bytes }
}

#[derive(Clone, Copy)]
struct Budget {
    bytes: usize,
    count: Option<usize>,
}

fn bound(messages: &mut [Message], matches: impl Fn(&str) -> bool, trigger: Budget, target: Budget) {
    let mut sizes: Vec<usize> = Vec::new();
    for_each_media(messages, |mime, size| {
        if matches(mime) {
            sizes.push(size);
        }
    });
    if sizes.is_empty() {
        return;
    }
    // Replay the media in order, dropping the oldest down to the target whenever the kept payload passes the
    // trigger. A new item then moves the cut only every (trigger - target) instead of on every request, so the
    // replaced prefix, and with it the provider's prompt cache, stays the same between cuts.
    let mut cut = 0usize;
    let mut kept = 0usize;
    for index in 0..sizes.len() {
        kept += sizes[index];
        if kept <= trigger.bytes && index + 1 - cut <= trigger.count.unwrap_or(usize::MAX) {
            continue;
        }
        while kept > target.bytes || index + 1 - cut > target.count.unwrap_or(usize::MAX) {
            kept -= sizes[cut];
            cut += 1;
        }
    }
    if cut == 0 {
        return;
    }
    let mut index = 0usize;
    replace_media(messages, |m| {
        if !matches(&m.mime) {
            return MediaUpdate::None;
        }
        let gone = index < cut;
        index += 1;
        if gone { MediaUpdate::Text(removed_note(m)) } else { MediaUpdate::None }
    });
}

/// `boundMedia`: keeps the newest media within default and learned budgets, replacing older items with a note
/// to read them again. The default budgets are the image one (`boundImages`: images are replayed in order,
/// and whenever the kept payload passes 25 MiB the oldest are dropped down to 15 MiB, so a new image moves
/// the cut only every 10 MiB) and the audio/video one from P2 (larger and fewer, so they keep a few of the
/// newest within 60 MiB/4 down to 30 MiB/2; with the image budget a request stays under Gemini's 100 MB
/// inline limit). Learned `overrides` then cap each kind by count (trigger/target) and all media together
/// by inline bytes. Image files in tool results count and are dropped like attached images.
pub fn bound_media(messages: &mut [Message], overrides: Option<&crate::media_limit::Bounds>) {
    use crate::media_limit::MediaKind;
    bound(
        messages,
        |mime| media_kind(mime) == Some(MediaKind::Image),
        Budget { bytes: IMAGE_BYTES_TRIGGER, count: None },
        Budget { bytes: IMAGE_BYTES_TARGET, count: None },
    );
    bound(
        messages,
        |mime| matches!(media_kind(mime), Some(MediaKind::Audio) | Some(MediaKind::Video)),
        Budget { bytes: AUDIO_VIDEO_TRIGGER_BYTES, count: Some(AUDIO_VIDEO_TRIGGER_COUNT) },
        Budget { bytes: AUDIO_VIDEO_TARGET_BYTES, count: Some(AUDIO_VIDEO_TARGET_COUNT) },
    );
    let Some(overrides) = overrides else { return };
    for kind in crate::media_limit::KINDS {
        if let Some(cap) = overrides.counts.get(kind) {
            bound(
                messages,
                |mime| media_kind(mime) == Some(kind),
                Budget { bytes: usize::MAX, count: Some(cap.trigger) },
                Budget { bytes: usize::MAX, count: Some(cap.target) },
            );
        }
    }
    if let Some(total) = overrides.total_bytes {
        bound(
            messages,
            |mime| media_kind(mime).is_some(),
            Budget { bytes: total.trigger, count: None },
            Budget { bytes: total.target, count: None },
        );
    }
}

/// `boundImages`: [`bound_media`] without learned overrides.
pub fn bound_images(messages: &mut [Message]) {
    bound_media(messages, None);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn limits() {
        assert_eq!(output_limit(0, 0, None, 0.0), 32_000);
        assert_eq!(output_limit(400_000, 0, None, 0.0), 256_000);
        // Summaries no longer have their own 32k cap.
        assert_eq!(output_limit(64_000, 200_000, None, 0.0), 64_000);
        assert_eq!(output_limit(64_000, 100_000, Some((90_000, 10_000)), 0.0), 1_024);
        // Primary requests leave 1% of the window unused (#59934).
        assert_eq!(output_limit(64_000, 200_000, Some((150_000, 0)), 0.0), 50_000);
        assert_eq!(output_limit(64_000, 200_000, Some((150_000, 0)), WINDOW_HEADROOM), 48_000);
        assert_eq!(output_limit(64_000, 200_000, Some((140_000, 1_000)), WINDOW_HEADROOM), 56_850);
    }

    fn image(bytes: usize) -> ContentPart {
        ContentPart::Media(oc_ai::types::MediaPart {
            media: oc_ai::MediaAsset::base64("a".repeat(bytes), "image/png".to_string()),
            filename: None,
            cache: None,
            metadata: None,
            provider_metadata: None,
        })
    }

    fn tool_image(bytes: usize) -> ContentPart {
        ContentPart::ToolResult(oc_ai::types::ToolResultPart {
            id: "call".into(),
            name: "read".into(),
            namespace: None,
            result: ToolResultValue::Content(vec![
                ToolContent::Text { text: "Image read successfully".into() },
                // Only `data:` URIs count toward the inline budget (2.4.6 `forEachMedia`).
                ToolContent::File {
                    uri: if bytes >= 5 { format!("data:{}", "u".repeat(bytes - 5)) } else { "u".repeat(bytes) },
                    mime: "image/png".into(),
                    name: None,
                },
            ]),
            provider_executed: None,
            cache: None,
            metadata: None,
            provider_metadata: None,
        })
    }

    fn removed(messages: &[Message]) -> Vec<bool> {
        messages
            .iter()
            .flat_map(|m| m.content.iter())
            .map(|p| match p {
                ContentPart::Text(t) => t.text == REMOVED_IMAGE,
                ContentPart::ToolResult(r) => matches!(&r.result, ToolResultValue::Content(items) if items.iter().any(|i| matches!(i, ToolContent::Text { text } if text == REMOVED_IMAGE))),
                _ => false,
            })
            .collect()
    }

    // session-model-request.test.ts "image budget": the cut is stable as images are added, and tool-result
    // images count and are removed too.
    #[test]
    fn bound_media_cut_is_stable() {
        const MIB: usize = 1024 * 1024;
        let build = |n: usize| -> Vec<Message> { (0..n).map(|i| Message::user(vec![if i % 2 == 0 { image(4 * MIB) } else { tool_image(4 * MIB) }])).collect() };
        // 6 × 4 MiB = 24 MiB: under the trigger, nothing removed.
        let mut six = build(6);
        bound_media(&mut six, None);
        assert_eq!(removed(&six), vec![false; 6]);
        // The 7th passes 25 MiB: the oldest go until at most 15 MiB is kept (28 → 12 MiB: 4 dropped).
        let mut seven = build(7);
        bound_media(&mut seven, None);
        assert_eq!(removed(&seven), vec![true, true, true, true, false, false, false]);
        // Adding more keeps the same cut until the kept payload passes the trigger again.
        for n in 8..=9 {
            let mut more = build(n);
            bound_media(&mut more, None);
            let mut expected = vec![true; 4];
            expected.extend(vec![false; n - 4]);
            assert_eq!(removed(&more), expected, "{n} images");
        }
        // 10 images: kept 12 + 3 × 4 = 24, still ≤ 25; 11: 28 → cut moves.
        let mut eleven = build(11);
        bound_media(&mut eleven, None);
        assert_eq!(removed(&eleven).iter().filter(|r| **r).count(), 8);
    }

    // Upstream: "keeps the replaced prefix stable as new images arrive, so the prompt cache survives".
    #[test]
    fn bound_media_keeps_replaced_prefix_stable() {
        let count = |n: usize| {
            let mut history: Vec<Message> = (0..n).map(|_| Message::user(vec![image(3 * 1024 * 1024)])).collect();
            bound_media(&mut history, None);
            history.iter().filter(|m| matches!(m.content[0], ContentPart::Text(_))).count()
        };
        assert_eq!(count(9), 4);
        assert_eq!(count(10), 4);
        assert_eq!(count(12), 4);
        assert_eq!(count(13), 8);
    }

    fn media_part_sized(mime: &str, bytes: usize, name: Option<&str>) -> ContentPart {
        ContentPart::Media(oc_ai::types::MediaPart {
            media: oc_ai::MediaAsset::base64("a".repeat(bytes), mime.to_string()),
            filename: name.map(String::from),
            cache: None,
            metadata: None,
            provider_metadata: None,
        })
    }

    // media-limit.test.ts "applies count hysteresis so following turns keep a stable trimmed prefix".
    #[test]
    fn bound_media_count_hysteresis() {
        use crate::media_limit::{Bounds, MediaWindows, Window};
        let img = |n: usize| Message::user(vec![media_part_sized("image/png", 4, Some(&format!("{n}.png")))]);
        let removed_count = |msgs: &[Message]| msgs.iter().filter(|m| matches!(m.content[0], ContentPart::Text(_))).count();
        let overrides = Bounds {
            counts: MediaWindows { image: Some(Window { trigger: 4, target: 3 }), ..Default::default() },
            total_bytes: None,
        };

        let mut five: Vec<Message> = (0..5).map(img).collect();
        bound_media(&mut five, Some(&overrides));
        assert_eq!(removed_count(&five), 2);
        assert_eq!(measure_media(&five).counts.image, 3);

        // Adding a 6th image leaves 4 retained (<= trigger 4), so the removed prefix does not move.
        let mut six: Vec<Message> = (0..6).map(img).collect();
        bound_media(&mut six, Some(&overrides));
        assert_eq!(removed_count(&six), 2);
        assert_eq!(measure_media(&six).counts.image, 4);

        // A 7th image crosses trigger 4 and trims down to target 3.
        let mut seven: Vec<Message> = (0..7).map(img).collect();
        bound_media(&mut seven, Some(&overrides));
        assert_eq!(removed_count(&seven), 4);
        assert_eq!(measure_media(&seven).counts.image, 3);
    }

    // media-limit.test.ts "totalBytes drops a single oversized file while keeping a smaller follow-up file".
    #[test]
    fn bound_media_total_bytes_drops_oversized_pdf() {
        use crate::media_limit::{Bounds, MediaWindows, Window};
        let huge = Message::user(vec![media_part_sized("application/pdf", 1000, Some("big.pdf"))]);
        let small = Message::user(vec![media_part_sized("image/png", 100, None)]);
        let overrides = Bounds {
            counts: MediaWindows::default(),
            total_bytes: Some(Window { trigger: 999, target: 499 }),
        };

        let mut first = vec![huge.clone()];
        bound_media(&mut first, Some(&overrides));
        assert_eq!(measure_media(&first).bytes, 0);
        assert_eq!(
            first[0].content[0],
            ContentPart::text(
                "[This PDF was removed to reduce the request size and is no longer available. Do not make claims about its contents from memory. If needed, read big.pdf again or ask the user to attach it again.]"
            )
        );

        let mut second = vec![huge, small.clone()];
        bound_media(&mut second, Some(&overrides));
        assert!(matches!(second[0].content[0], ContentPart::Text(_)));
        assert_eq!(second[1], small);
        assert_eq!(measure_media(&second).bytes, 100);
        assert_eq!(measure_media(&second).counts.image, 1);
    }

    #[test]
    fn unsupported_tool_result_media() {
        let mut messages = vec![Message::user(vec![tool_image(10)])];
        unsupported_parts(&mut messages, &["text".to_string()], "", None);
        let ContentPart::ToolResult(r) = &messages[0].content[0] else { panic!() };
        assert_eq!(
            r.result,
            ToolResultValue::Content(vec![
                ToolContent::Text { text: "Image read successfully".into() },
                ToolContent::Text { text: "ERROR: Cannot read image (this model does not support image input). Inform the user.".into() },
            ])
        );
        // xAI: a supported modality with an unsupported image type names the type.
        let mut gif = vec![Message::user(vec![ContentPart::Media(oc_ai::types::MediaPart {
            media: oc_ai::MediaAsset::base64("aa".to_string(), "image/gif".to_string()),
            filename: Some("a.gif".into()),
            cache: None,
            metadata: None,
            provider_metadata: None,
        })])];
        unsupported_parts(&mut gif, &["image".to_string()], "xai", None);
        assert_eq!(
            gif[0].content[0],
            ContentPart::text("ERROR: Cannot read \"a.gif\" (this model does not support image/gif input). Inform the user.")
        );
    }
    fn tool_result(files: Vec<ToolContent>) -> ContentPart {
        ContentPart::ToolResult(oc_ai::types::ToolResultPart {
            id: "call".into(),
            name: "read".into(),
            namespace: None,
            result: ToolResultValue::Content(files),
            provider_executed: None,
            cache: None,
            metadata: None,
            provider_metadata: None,
        })
    }

    fn media_part(mime: &str, name: &str) -> ContentPart {
        media_part_sized(mime, 4, Some(name))
    }

    fn tool_file(mime: &str, name: &str) -> ContentPart {
        tool_result(vec![ToolContent::File { uri: format!("data:{mime};base64,AAAA"), mime: mime.into(), name: Some(name.into()) }])
    }

    fn tool_texts(part: &ContentPart) -> Vec<String> {
        match part {
            ContentPart::ToolResult(r) => match &r.result {
                ToolResultValue::Content(items) => items
                    .iter()
                    .filter_map(|i| match i {
                        ToolContent::Text { text } => Some(text.clone()),
                        ToolContent::File { .. } => None,
                    })
                    .collect(),
                _ => vec![],
            },
            ContentPart::Text(t) => vec![t.text.clone()],
            _ => vec![],
        }
    }

    // session-model-request.test.ts (2.4.6, #68390): stored media is classified by its bare type.
    #[test]
    fn unsupported_classifies_by_essence() {
        let mut messages = vec![Message::user(vec![tool_result(vec![
            ToolContent::File { uri: "data:IMAGE/PNG;base64,aGVsbG8=".into(), mime: "IMAGE/PNG".into(), name: Some("chart.png".into()) },
            ToolContent::File {
                uri: "data:application/pdf;name=Report.PDF;base64,JVBERg==".into(),
                mime: "application/pdf;name=Report.PDF".into(),
                name: Some("Report.PDF".into()),
            },
        ])])];
        unsupported_parts(&mut messages, &["text".to_string()], "", None);
        assert_eq!(
            tool_texts(&messages[0].content[0]),
            vec![
                "ERROR: Cannot read \"chart.png\" (this model does not support image input). Inform the user.".to_string(),
                "ERROR: Cannot read \"Report.PDF\" (this model does not support pdf input). Inform the user.".to_string(),
            ]
        );
        // xAI's allow-list compares the bare type too.
        let mut gif = vec![Message::user(vec![media_part("IMAGE/GIF; x=1", "a.gif")])];
        unsupported_parts(&mut gif, &["image".to_string()], "xai", None);
        assert_eq!(
            gif[0].content[0],
            ContentPart::text("ERROR: Cannot read \"a.gif\" (this model does not support image/gif input). Inform the user.")
        );
        let mut png = vec![Message::user(vec![media_part("IMAGE/PNG; x=1", "a.png")])];
        unsupported_parts(&mut png, &["image".to_string()], "xai", None);
        assert!(matches!(png[0].content[0], ContentPart::Media(_)));
    }

    // session-model-request.test.ts (2.4.6, #68388): audio and video are refused on protocols that cannot
    // carry them, even when the model lists the modality.
    #[test]
    fn unsupported_audio_video_api_gate() {
        let accepts = vec!["text".to_string(), "audio".to_string(), "video".to_string()];
        let build = || vec![Message::user(vec![media_part("audio/wav", "clip.wav"), media_part("video/mp4", "clip.mp4")])];
        for api in [Some("generate-content"), Some("interactions"), None] {
            let mut messages = build();
            unsupported_parts(&mut messages, &accepts, "google", api);
            assert!(matches!(messages[0].content[0], ContentPart::Media(_)), "{api:?}");
        }
        let mut messages = build();
        unsupported_parts(&mut messages, &accepts, "openrouter", Some("chat-completions"));
        assert_eq!(
            messages[0].content[0],
            ContentPart::text("ERROR: Cannot read \"clip.wav\" (this model does not support audio input). Inform the user.")
        );
        assert_eq!(
            messages[0].content[1],
            ContentPart::text("ERROR: Cannot read \"clip.mp4\" (this model does not support video input). Inform the user.")
        );
    }

    // session-model-request.test.ts (2.4.6, #69008): magic bytes repair a mismatched image MIME,
    // and empty/invalid base64 or a non-image payload are replaced with an error note.
    #[test]
    fn unsupported_repairs_image_mime_from_magic_bytes() {
        use base64::Engine;
        let enc = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
        let jpeg = enc(&[0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10]);
        let gif = enc(b"GIF89a");
        let pdf = enc(b"%PDF-1.7");
        let part = |data: &str, mime: &str, name: &str| {
            ContentPart::Media(oc_ai::types::MediaPart {
                media: oc_ai::MediaAsset::base64(data.to_string(), mime.to_string()),
                filename: Some(name.to_string()),
                cache: None,
                metadata: None,
                provider_metadata: None,
            })
        };
        let mut messages = vec![
            Message::user(vec![
                part(&jpeg, "image/png", "photo.png"),
                part(&gif, "image/png", "anim.png"),
                part("", "image/png", "empty.png"),
                part("not!valid!b64", "image/png", "bad.png"),
            ]),
            Message::user(vec![tool_result(vec![
                ToolContent::File { uri: format!("data:image/png;base64,{jpeg}"), mime: "image/png".into(), name: Some("shot.png".into()) },
                ToolContent::File { uri: format!("data:image/png;base64,{pdf}"), mime: "image/png".into(), name: Some("fake.png".into()) },
            ])]),
        ];
        unsupported_parts(&mut messages, &["text".to_string(), "image".to_string()], "xai", None);
        let ContentPart::Media(photo) = &messages[0].content[0] else { panic!() };
        assert_eq!(photo.media.media_type(), "image/jpeg");
        assert_eq!(photo.filename.as_deref(), Some("photo.png"));
        assert_eq!(
            messages[0].content[1],
            ContentPart::text("ERROR: Cannot read \"anim.png\" (this model does not support image/gif input). Inform the user.")
        );
        for (at, name) in [(2, "empty.png"), (3, "bad.png")] {
            assert_eq!(
                messages[0].content[at],
                ContentPart::text(format!(
                    "ERROR: Cannot read \"{name}\" (the image data is empty or not valid base64). Inform the user."
                ))
            );
        }
        let ContentPart::ToolResult(result) = &messages[1].content[0] else { panic!() };
        let ToolResultValue::Content(items) = &result.result else { panic!() };
        assert_eq!(
            items[0],
            ToolContent::File {
                uri: format!("data:image/jpeg;base64,{jpeg}"),
                mime: "image/jpeg".into(),
                name: Some("shot.png".into()),
            }
        );
        assert_eq!(
            items[1],
            ToolContent::Text {
                text: "ERROR: Cannot read \"fake.png\" (unsupported image format: application/pdf). Inform the user.".into(),
            }
        );

        // A valid BMP stays intact on models that accept image/bmp.
        let mut bmp = vec![0u8; 18];
        bmp[..2].copy_from_slice(b"BM");
        bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        let mut bmp_msg = vec![Message::user(vec![part(&enc(&bmp), "image/bmp", "ok.bmp")])];
        let before = bmp_msg.clone();
        unsupported_parts(&mut bmp_msg, &["text".to_string(), "image/bmp".to_string()], "", None);
        assert_eq!(bmp_msg, before);
    }

    // session-model-request.test.ts (2.4.6, #68911): PDFs that need a password are replaced and
    // permissions-only ones kept, via a media part (base64 or bytes) and via a tool result file.
    #[test]
    fn unsupported_replaces_password_pdfs() {
        use base64::Engine;
        let enc = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
        let user_rc4: &[u8] = include_bytes!("../../oc-util/tests/fixtures/pdf/user-rc4.pdf");
        let owner_rc4: &[u8] = include_bytes!("../../oc-util/tests/fixtures/pdf/owner-rc4.pdf");
        let user_aes256: &[u8] = include_bytes!("../../oc-util/tests/fixtures/pdf/user-aes256.pdf");
        let part = |data: Vec<u8>, mime: &str, name: Option<&str>| {
            ContentPart::Media(oc_ai::types::MediaPart {
                media: oc_ai::MediaAsset::base64(enc(&data), mime.to_string()),
                filename: name.map(String::from),
                cache: None,
                metadata: None,
                provider_metadata: None,
            })
        };
        let mut messages = vec![
            Message::user(vec![
                part(user_rc4.to_vec(), "application/pdf", Some("statement.pdf")),
                part(owner_rc4.to_vec(), "application/pdf", Some("terms.pdf")),
                part(user_rc4.to_vec(), "application/pdf", None),
                ContentPart::Media(oc_ai::types::MediaPart {
                    media: oc_ai::MediaAsset::bytes(user_rc4.to_vec(), Some("application/pdf")),
                    filename: Some("bytes.pdf".into()),
                    cache: None,
                    metadata: None,
                    provider_metadata: None,
                }),
            ]),
            Message::user(vec![tool_result(vec![ToolContent::File {
                uri: format!("data:application/pdf;base64,{}", enc(user_aes256)),
                mime: "application/pdf".into(),
                name: Some("payslip.pdf".into()),
            }])]),
        ];
        let owner = messages[0].content[1].clone();
        unsupported_parts(&mut messages, &["text".to_string(), "pdf".to_string()], "", None);
        assert_eq!(
            messages[0].content[0],
            ContentPart::text(
                "ERROR: Cannot read \"statement.pdf\" (the PDF is password protected). Inform the user and ask for a copy without a password."
            )
        );
        assert_eq!(messages[0].content[1], owner);
        assert_eq!(
            messages[0].content[2],
            ContentPart::text(
                "ERROR: Cannot read pdf (the PDF is password protected). Inform the user and ask for a copy without a password."
            )
        );
        assert_eq!(
            messages[0].content[3],
            ContentPart::text(
                "ERROR: Cannot read \"bytes.pdf\" (the PDF is password protected). Inform the user and ask for a copy without a password."
            )
        );
        assert_eq!(
            tool_texts(&messages[1].content[0]),
            vec!["ERROR: Cannot read \"payslip.pdf\" (the PDF is password protected). Inform the user and ask for a copy without a password.".to_string()]
        );
    }

    // session-model-request.test.ts (2.4.6, #68388): the newest audio and video are kept; older ones are
    // replaced with a note asking the model to read them again.
    #[test]
    fn bound_media_audio_video_budget() {
        let image = Message::user(vec![media_part("image/png", "logo.png")]);
        let history = vec![
            Message::user(vec![tool_file("audio/wav", "a.wav")]),
            image.clone(),
            Message::user(vec![tool_file("video/mp4", "b.mp4")]),
            Message::user(vec![tool_file("audio/wav", "c.wav")]),
        ];
        let mut four = history.clone();
        four.push(Message::user(vec![tool_file("video/mp4", "d.mp4")]));
        let mut kept = four.clone();
        bound_media(&mut kept, None);
        assert_eq!(kept, four);
        kept.push(Message::user(vec![tool_file("audio/wav", "e.wav")]));
        bound_media(&mut kept, None);
        assert_eq!(kept[1], image);
        assert!(tool_texts(&kept[0].content[0])[0].contains("This audio was removed"), "{:?}", tool_texts(&kept[0].content[0]));
        assert!(tool_texts(&kept[2].content[0])[0].contains("read b.mp4 again"), "{:?}", tool_texts(&kept[2].content[0]));
        assert!(tool_texts(&kept[3].content[0])[0].contains("read c.wav again"), "{:?}", tool_texts(&kept[3].content[0]));
        assert!(matches!(&kept[4].content[0], ContentPart::ToolResult(_)));
        assert!(matches!(&kept[5].content[0], ContentPart::ToolResult(_)));
    }

    #[test]
    fn family_prompts() {
        let m = ModelIdentity { id: "claude-sonnet", name: "Claude", provider_id: "anthropic" };
        let parts = system_parts(None, &["shell", "edit", "execute"], &m, "");
        assert_eq!(parts.len(), 3);
        assert!(parts[0].ends_with(&format!("\n\n{ANTHROPIC}")));
        assert!(parts[1].starts_with("# Your Model\n- Name: Claude"));
        assert_eq!(parts[2], SESSION_MOVE_GUIDANCE);
        // 2.4.1 (#65080): the hint names the direct tool without Code Mode, and is left out when neither is offered.
        let direct = system_parts(None, &["opencode_session_move", "shell"], &m, "");
        assert_eq!(direct[2], oc_tools::tools::opencode::SYSTEM_HINT_DIRECT);
        assert_eq!(system_parts(None, &["shell", "edit"], &m, "").len(), 2);
    }

    /// `generate` hooks on a request without history (`llm()`): the identity goes second, or alone, and the
    /// family prompt rewrites the caller's system text only when the agent has none.
    #[test]
    fn stateless_system() {
        let mock = ModelIdentity { id: "m1", name: "Mock One", provider_id: "mock" };
        let identity = "# Your Model\n- Name: Mock One\n- Provider ID: mock\n- Model ID: m1";
        assert_eq!(stateless_parts(Some("Be brief."), false, &["respond"], &mock), ["Be brief.", identity]);
        assert_eq!(stateless_parts(None, false, &[], &mock), [identity]);
        let claude = ModelIdentity { id: "claude-sonnet", name: "Claude", provider_id: "anthropic" };
        let parts = stateless_parts(Some("Be brief."), false, &[], &claude);
        assert_eq!(parts[0], format!("Be brief.\n\n{}", render(ANTHROPIC, &[])));
        assert_eq!(stateless_parts(Some("Be brief."), true, &[], &claude)[0], "Be brief.");
        assert_eq!(stateless_parts(None, false, &[], &claude).len(), 1);
    }

    /// optimize.test.ts "selects model-lab prompts through session context hooks" and "appends the Meta prompt for
    /// Muse model IDs" (2.4.3: the GPT-6.2 prompt, no Kimi prompt, Meta's appended).
    #[test]
    fn selects_model_lab_prompts() {
        let tools: &[&str] = &[];
        let base = |id: &str| {
            let m = ModelIdentity { id, name: "Some Model", provider_id: "test" };
            system_parts(None, tools, &m, "").remove(0)
        };
        let fallback = render(SYSTEM, tools);
        let cases: &[(&str, String)] = &[
            ("gpt-5", render(GPT, tools)),
            ("gpt-4.1", render(GPT, tools)),
            ("gpt-6-astra", render(ASTRA, tools)),
            ("gpt-35-turbo", render(GPT, tools)),
            ("chatgpt-4o-latest", render(GPT, tools)),
            ("gpt-6.1-sol", render(GPT, tools)),
            ("gpt-6-1-sol", render(GPT, tools)),
            ("openai-gpt-61-sol", render(GPT, tools)),
            ("gpt-oss-120b", render(GPT, tools)),
            ("gpt-6.2-sol", render(GPT_6_2, tools)),
            ("gpt-6-2-sol", render(GPT_6_2, tools)),
            ("openai-gpt-62-sol", render(GPT_6_2, tools)),
            ("gpt-6.2-astra", render(GPT_6_2, tools)),
            ("gpt-sol-latest", render(GPT_6_2, tools)),
            ("gpt-latest", render(GPT_6_2, tools)),
            ("gpt-6.3-sol", render(GPT, tools)),
            ("gpt-7", render(GPT, tools)),
            ("gemini-2.5-pro", fallback.clone()),
            ("claude-sonnet-4", format!("{fallback}\n\n{}", render(ANTHROPIC, tools))),
            ("kimi-k2", fallback.clone()),
            ("trinity", render(TRINITY, tools)),
            ("meta/muse-spark-1.1", format!("{fallback}\n\n{}", render(META, tools))),
            ("muse-ember-1.0", format!("{fallback}\n\n{}", render(META, tools))),
            ("llama-3.3", fallback.clone()),
        ];
        for (id, expected) in cases {
            assert_eq!(&base(id), expected, "{id}");
        }
        assert!(!META.contains("{{MODEL_NAME}}"));
    }
}
