//! The `opencode.tool.session-search` built-in plugin (`core/src/tool/plugin/session-search.ts`, 2.4.5): `search` and
//! `read` in the `opencode.session` namespace, through Code Mode, while `sqlite_fts` is on.

use std::sync::{Arc, LazyLock};

use async_trait::async_trait;
use oc_storage::Database;
use oc_tools::tool::{DefinitionContext, ErrorCause, ToolOptions};
use oc_tools::{Registry, Tool, ToolContext, ToolDefinition, ToolError, ToolResult};
use serde_json::{json, Value};

use super::search::{self, ReadInput, SearchError, SearchInput};

pub const PLUGIN_ID: &str = "opencode.tool.session-search";
pub const NAMESPACE: &str = "opencode.session";

/// The tools' JSON Schemas as upstream's `definition` emits them (`scripts/session-search-schemas.ts`).
static SCHEMAS: LazyLock<Vec<(String, Value, Value)>> = LazyLock::new(|| {
    let list: Vec<Value> = serde_json::from_str(include_str!("../../../../assets/session-search/tools.json")).expect("session search tool schemas");
    list.into_iter()
        .map(|v| {
            (
                v["name"].as_str().unwrap_or_default().to_string(),
                v.get("inputSchema").cloned().unwrap_or(Value::Null),
                v.get("outputSchema").cloned().unwrap_or(Value::Null),
            )
        })
        .collect()
});

const SEARCH_DESCRIPTION: &str = "Find the user's past sessions, in this project unless scope is \"all\". With query: full-text search over session titles, user and assistant messages, and compaction summaries. Matches any query word, ranked so messages with more and rarer words come first; supports \"exact phrase\", prefix*, AND, OR, NOT. Returns the best-matching sessions with up to 3 snippets and messageIDs each. Without query: lists sessions, most recently updated first. Filter either way by directory. Follow up with opencode.session.read({ sessionID, messageID }).";
const READ_DESCRIPTION: &str = "Read messages from one session, including history from before compaction. With messageID (from opencode.session.search), returns messages around it; direction \"before\" or \"after\" reads only one side. Without messageID, reads the newest messages, or the oldest with direction \"after\". Tool calls are one-line summaries in calls unless full is true. To keep reading, pass older as messageID with direction \"before\", or newer with direction \"after\"; pages never repeat.";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Search,
    Read,
}

/// Whether a registered tool is one of this plugin's.
pub fn is_search_tool(tool: &dyn Tool) -> bool {
    tool.options().namespace.as_deref() == Some(NAMESPACE) && matches!(tool.name(), "search" | "read")
}

/// The two tools (`editor.add` in the plugin's tool transform).
pub fn tools(db: &Database) -> Vec<Arc<dyn Tool>> {
    [Kind::Search, Kind::Read].into_iter().map(|kind| Arc::new(SearchTool { kind, db: db.clone() }) as Arc<dyn Tool>).collect()
}

/// Registers the two tools at the end of `registry` (tests; the runner inserts them in plugin order).
pub fn register(registry: &mut Registry, db: &Database) {
    for tool in tools(db) {
        let _ = registry.add(tool);
    }
}

struct SearchTool {
    kind: Kind,
    db: Database,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Search => "search",
            Kind::Read => "read",
        }
    }
}

/// `new ToolFailure({ message: error.message, error })`
fn failure(error: SearchError) -> ToolError {
    let message = error.message();
    ToolError::with_cause(message.clone(), ErrorCause::Error(message))
}

fn int(input: &Value, key: &str) -> Option<i64> {
    input.get(key).and_then(Value::as_f64).map(|n| n as i64)
}

fn string(input: &Value, key: &str) -> Option<String> {
    input.get(key).and_then(Value::as_str).map(str::to_string)
}

#[async_trait]
impl Tool for SearchTool {
    fn name(&self) -> &str {
        self.kind.name()
    }

    fn options(&self) -> ToolOptions {
        ToolOptions::codemode(NAMESPACE)
    }

    fn definition(&self, _ctx: &DefinitionContext) -> ToolDefinition {
        let (input, output) = SCHEMAS
            .iter()
            .find(|(n, _, _)| n == self.kind.name())
            .map(|(_, i, o)| (i.clone(), o.clone()))
            .unwrap_or((json!({"type": "object"}), Value::Null));
        let description = match self.kind {
            Kind::Search => SEARCH_DESCRIPTION,
            Kind::Read => READ_DESCRIPTION,
        };
        ToolDefinition::new(format!("opencode_session_{}", self.kind.name()), description, input).with_output(Some(output))
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let db = self.db.clone();
        let kind = self.kind;
        let session_id = ctx.session_id.clone();
        let output = tokio::task::spawn_blocking(move || match kind {
            Kind::Search => {
                // Defaults to the caller's project; `scope: "all"` widens it.
                let project_id = if input.get("scope").and_then(Value::as_str) == Some("all") {
                    None
                } else {
                    db.session_get(&session_id).ok().flatten().map(|s| s.project_id)
                };
                search::search(
                    &db,
                    &SearchInput {
                        query: string(&input, "query"),
                        project_id,
                        session_id: string(&input, "sessionID"),
                        directory: string(&input, "directory"),
                        subagents: input.get("subagents").and_then(Value::as_bool),
                        limit: int(&input, "limit"),
                        offset: int(&input, "offset"),
                    },
                )
            }
            Kind::Read => search::read(
                &db,
                &ReadInput {
                    session_id: string(&input, "sessionID").unwrap_or_default(),
                    message_id: string(&input, "messageID"),
                    direction: string(&input, "direction"),
                    limit: int(&input, "limit"),
                    full: input.get("full").and_then(Value::as_bool) == Some(true),
                },
            ),
        })
        .await
        .map_err(|e| ToolError::new(e.to_string()))?
        .map_err(failure)?;
        Ok(ToolResult { output: Some(output), content: vec![], metadata: None })
    }
}
