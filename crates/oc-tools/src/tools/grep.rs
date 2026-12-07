//! `grep` (`core/src/tool/plugin/grep.ts`).

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::file_access;
use crate::ripgrep::{GrepInput, MAX_LINE_CHARS, MAX_SUBMATCHES, Ripgrep, RipgrepError};
use crate::tool::{DefinitionContext, ErrorCause, Tool, ToolContext, ToolDefinition, ToolError, ToolOptions, ToolResult, decode, meta};
use crate::util;
use crate::validate::{Issue, PathSegment};

pub const DEFAULT_SEARCH_LIMIT: usize = 100;
pub const DEFAULT_SEARCH_TIMEOUT_MS: u64 = 30_000;
pub const DESCRIPTION: &str = "Search file contents using ripgrep's regular expression syntax or literal text matching. Use it to locate specific code, symbols, or text patterns, and narrow searches with `path` or `include`. Returns matching file paths, line numbers, and line previews.";

pub(crate) fn timeout_error() -> ToolError {
    ToolError::new(format!(
        "Search timed out after {} seconds. Consider using a more specific path or pattern.",
        DEFAULT_SEARCH_TIMEOUT_MS / 1_000
    ))
}

/// One formatted match (paths absolute).
pub struct DisplayMatch {
    pub path: String,
    pub line: u64,
    pub text: String,
    /// How many submatches rg reported (at most [`MAX_SUBMATCHES`]).
    pub submatches: usize,
}

/// `note(match)` (2.4.3, #67042): a line longer than the limit is previewed as a window around its first match, which
/// can hide the others.
fn note(m: &DisplayMatch) -> String {
    if m.submatches < 2 || util::js::utf16_len(&m.text) <= MAX_LINE_CHARS {
        return String::new();
    }
    let count = if m.submatches < MAX_SUBMATCHES { m.submatches.to_string() } else { format!("{}+", m.submatches) };
    format!(" ({count} matches, showing the first)")
}

fn notice(shown: usize) -> String {
    format!("(Results are truncated: showing first {shown} results. Consider using a more specific path or pattern.)")
}

/// `render(matches, truncated, maxBytes)` (2.4.3, #67060): whole matches up to the tool output byte limit, leaving
/// room for the truncation notice. Returns the content and whether it is truncated.
pub fn render(matches: &[DisplayMatch], truncated: bool, max_bytes: usize) -> (String, bool) {
    let mut lines = vec![if matches.is_empty() { "No matches found".to_string() } else { format!("Found {} matches", matches.len()) }];
    let budget = max_bytes as i64 - format!("\n\n{}", notice(matches.len())).len() as i64;
    let mut bytes = lines[0].len() as i64;
    let mut current: Option<&str> = None;
    let mut shown = 0;
    for m in matches {
        let mut next = Vec::new();
        if current != Some(m.path.as_str()) {
            if current.is_some() {
                next.push(String::new());
            }
            next.push(format!("{}:", m.path));
        }
        next.push(format!("  Line {}{}: {}", m.line, note(m), m.text));
        let size: i64 = next.iter().map(|line| line.len() as i64 + 1).sum();
        if bytes + size > budget {
            break;
        }
        bytes += size;
        lines.extend(next);
        current = Some(&m.path);
        shown += 1;
    }
    let cut = truncated || shown < matches.len();
    if cut {
        lines.push(String::new());
        lines.push(notice(shown));
    }
    (lines.join("\n"), cut)
}

/// `toModelContent(matches, truncated)`.
pub fn to_model_content(matches: &[DisplayMatch], truncated: bool) -> String {
    render(matches, truncated, crate::tool_output::MAX_BYTES).0
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Input {
    pattern: String,
    path: Option<String>,
    include: Option<String>,
    literal: Option<bool>,
    case_sensitive: Option<bool>,
    limit: Option<usize>,
}

pub struct GrepTool {
    ripgrep: Arc<Ripgrep>,
}

impl GrepTool {
    pub fn new(ripgrep: Arc<Ripgrep>) -> Self {
        Self { ripgrep }
    }
}

#[async_trait]
impl Tool for GrepTool {
    fn name(&self) -> &str {
        "grep"
    }

    fn options(&self) -> ToolOptions {
        ToolOptions::direct()
    }

    fn definition(&self, _ctx: &DefinitionContext) -> ToolDefinition {
        super::definition("grep", DESCRIPTION, include_str!("../../schemas/grep.json"))
    }

    fn validate(&self, input: &Value) -> Vec<Issue> {
        let schema = self.definition(&DefinitionContext::default()).input_schema;
        crate::validate::validate(&schema, input, crate::validate::Flavor::Effect)
            .into_iter()
            .map(|mut issue| {
                if issue.path == [PathSegment::Key("pattern".into())] && issue.message == "Expected a value with a length of at least 1" {
                    issue.message = "Pattern must not be empty".into();
                }
                issue
            })
            .collect()
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let input: Input = decode(input)?;
        let leaf = format!("Unable to grep for {}", input.pattern);
        let target = file_access::resolve_at(&ctx, input.path.as_deref().unwrap_or("."), None, None).await.map_err(|e| e.into_tool_error(leaf.clone()))?;
        // A search needs a ripgrep the target's environment can start; a machine has none (`ToolSearch.available`).
        if let Some(machine) = &target.machine {
            return Err(ToolError::new(format!("Search is not available on {} yet.", machine.id)));
        }
        file_access::authorize_external(&ctx, &[&target], None).await.map_err(super::perm(leaf.clone()))?;
        let mut metadata = meta(vec![("root", json!("."))]);
        for (key, value) in [
            ("path", input.path.as_ref().map(|v| json!(v))),
            ("include", input.include.as_ref().map(|v| json!(v))),
            ("literal", input.literal.map(|v| json!(v))),
            ("caseSensitive", input.case_sensitive.map(|v| json!(v))),
            ("limit", input.limit.map(|v| json!(v))),
        ] {
            if let Some(value) = value {
                metadata.insert(key.into(), value);
            }
        }
        super::assert(&ctx, "grep", vec![input.pattern.clone()], Some(vec!["*".into()]), Some(metadata))
            .await
            .map_err(super::perm(leaf.clone()))?;
        let root = target.absolute.clone();
        let kind = match std::fs::metadata(&root) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(ToolError::new(format!("Search path does not exist: {}", input.path.as_deref().unwrap_or("."))));
            }
            Err(e) => return Err(ToolError::with_cause(leaf, ErrorCause::Error(e.to_string()))),
        };
        let is_dir = kind.is_dir();
        let cwd = if is_dir { root.clone() } else { util::dirname(&root) };
        let file_name = (!is_dir).then(|| root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
        let limit = input.limit.unwrap_or(DEFAULT_SEARCH_LIMIT);
        let search = self.ripgrep.grep(GrepInput {
            cwd: &cwd,
            pattern: &input.pattern,
            file: file_name.as_deref(),
            include: input.include.as_deref(),
            literal: input.literal == Some(true),
            case_sensitive: input.case_sensitive,
            limit: limit + 1,
        });
        let matches = match tokio::time::timeout(Duration::from_millis(DEFAULT_SEARCH_TIMEOUT_MS), search).await {
            Err(_) => return Err(timeout_error()),
            Ok(Err(RipgrepError::InvalidGlob(message))) => return Err(ToolError::new(format!("Invalid glob in include {message}"))),
            Ok(Err(RipgrepError::InvalidPattern(message))) => return Err(ToolError::new(format!("Invalid regex pattern: {message}"))),
            Ok(Err(RipgrepError::Failed(message))) => return Err(ToolError::with_cause(leaf, ErrorCause::Error(message))),
            Ok(Ok(matches)) => matches,
        };
        let truncated = matches.len() > limit;
        let matches: Vec<_> = matches.into_iter().take(limit).collect();
        let mut output = Vec::new();
        let mut display = Vec::new();
        for m in &matches {
            let absolute = util::resolve(&cwd, &m.path);
            let relative = util::relative(&ctx.directory, &absolute);
            output.push(json!({
                "entry": {"path": relative, "type": "file"},
                "line": m.line,
                "offset": m.offset,
                "text": m.text,
                "submatches": m.submatches.iter().map(|s| json!({"text": s.text, "start": s.start, "end": s.end})).collect::<Vec<_>>(),
            }));
            display.push(DisplayMatch {
                path: util::resolve(&ctx.directory, &relative).to_string_lossy().into_owned(),
                line: m.line,
                text: m.text.clone(),
                submatches: m.submatches.len(),
            });
        }
        let (content, truncated) = render(&display, truncated, ctx.config.max_bytes());
        Ok(ToolResult::text(content)
            .with_output(Value::Array(output))
            .with_metadata(meta(vec![("matches", json!(matches.len())), ("truncated", json!(truncated))])))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_groups() {
        let m = |p: &str, l: u64, t: &str| DisplayMatch { path: p.into(), line: l, text: t.into(), submatches: 1 };
        let text = to_model_content(&[m("/r/a.ts", 1, "x\n"), m("/r/a.ts", 3, "y\n"), m("/r/b.ts", 2, "z\n")], true);
        assert_eq!(
            text,
            "Found 3 matches\n/r/a.ts:\n  Line 1: x\n\n  Line 3: y\n\n\n/r/b.ts:\n  Line 2: z\n\n\n(Results are truncated: showing first 3 results. Consider using a more specific path or pattern.)"
        );
        assert_eq!(to_model_content(&[], false), "No matches found");
    }

    /// ripgrep.test.ts "truncates oversized lines" (2.4.3, #67042, #67060): a preview that hides other matches says
    /// so, and output stops at whole matches at the byte limit.
    #[test]
    fn notes_hidden_matches_and_caps_output() {
        let text = format!("...{}Cloudflare{}...", "y".repeat(1_000), "y".repeat(990));
        let m = |submatches: usize| DisplayMatch { path: "/r/generated.ts".into(), line: 2, text: text.clone(), submatches };
        assert!(to_model_content(&[m(2)], false).contains(&format!("  Line 2 (2 matches, showing the first): ...{}Cloudflare", "y".repeat(1_000))));
        assert!(to_model_content(&[m(100)], false).contains("  Line 2 (100+ matches, showing the first): "));
        assert!(to_model_content(&[m(1)], false).contains("  Line 2: ..."));
        let many: Vec<DisplayMatch> = (0..100).map(|_| m(2)).collect();
        let capped = to_model_content(&many, false);
        assert!(capped.len() <= 50 * 1024);
        assert!(capped.ends_with("(Results are truncated: showing first 24 results. Consider using a more specific path or pattern.)"), "{capped}");
        assert_eq!(render(&many, false, 4_096).1, true);
    }

    #[test]
    fn empty_pattern_message() {
        let tool = GrepTool::new(Arc::new(Ripgrep::new("/tmp".into(), reqwest::Client::new())));
        let issues = tool.validate(&json!({"pattern": "", "limit": 0}));
        let texts: Vec<_> = issues.iter().map(|i| (i.path_text(), i.message.clone())).collect();
        assert_eq!(
            texts,
            vec![("pattern".into(), "Pattern must not be empty".into()), ("limit".into(), "Expected a value greater than 0".into())]
        );
    }
}
