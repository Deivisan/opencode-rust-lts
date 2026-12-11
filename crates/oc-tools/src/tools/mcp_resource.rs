//! MCP resource tools (`core/src/tool/plugin/mcp-resource.ts`, namespace `opencode`).

use std::sync::Arc;

use async_trait::async_trait;
use oc_schema::ToolContent;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::tool::{DefinitionContext, ErrorCause, Tool, ToolContext, ToolDefinition, ToolError, ToolOptions, ToolResult, decode, meta};

pub const LIST_DESCRIPTION: &str = "List documents, records, and other data exposed by MCP servers. Use this when the user refers to something that is not a local file, such as a URI with a custom scheme, then load a match with read_mcp_resource. Each entry names the server to read it from. Templates are resources addressed by a parameter such as a record ID; fill in the uriTemplate placeholders before reading.";
pub const READ_DESCRIPTION: &str = "Read one MCP resource by server and URI. Not for local files. Always return the full contents rather than slicing or filtering them; oversized output is truncated automatically and the full content is saved to a file you can read. Images and PDFs are shown to you directly.";

pub fn tools() -> Vec<Arc<dyn Tool>> {
    vec![Arc::new(ListMcpResources), Arc::new(ReadMcpResource)]
}

pub struct ListMcpResources;
pub struct ReadMcpResource;

#[derive(Deserialize)]
struct ListInput {
    server: Option<String>,
}

#[derive(Deserialize)]
struct ReadInput {
    server: String,
    uri: String,
}

#[async_trait]
impl Tool for ListMcpResources {
    fn name(&self) -> &str {
        "list_mcp_resources"
    }

    fn options(&self) -> ToolOptions {
        ToolOptions { idempotent: true, ..ToolOptions::codemode("opencode") }
    }

    fn definition(&self, _ctx: &DefinitionContext) -> ToolDefinition {
        super::definition("opencode_list_mcp_resources", LIST_DESCRIPTION, include_str!("../../schemas/opencode_list_mcp_resources.json"))
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let input: ListInput = decode(input)?;
        let fail = |m: String| ToolError::with_cause(m.clone(), ErrorCause::Error(m));
        let servers = match &input.server {
            Some(s) => vec![s.clone()],
            None => ctx.host.mcp_servers().await.map_err(fail)?,
        };
        let request = ctx.permission("opencode_list_mcp_resources", servers.clone(), Some(servers), Some(meta(vec![])));
        if let Err(error) = ctx.host.ask_permission(request).await {
            return Err(match error {
                crate::host::PermissionError::Corrected { feedback } => ToolError::with_cause("", ErrorCause::PermissionRejected(feedback)),
                crate::host::PermissionError::Blocked { message } => ToolError::with_cause(message.clone(), ErrorCause::PermissionRejected(message)),
                other => other.into_tool_error(""),
            });
        }
        let output = match &input.server {
            None => ctx.host.mcp_resource_catalog().await,
            Some(server) => ctx.host.mcp_resources(server).await,
        }
        .map_err(fail)?;
        // MCP App views (`ui://`) are UI for the client to render, not content for the model (2.5.1).
        Ok(ToolResult { output: Some(without_app_views(output)), content: Vec::new(), metadata: None })
    }
}

/// Blob parts of a media type the read tool accepts, matched and emitted by their bare type (`Mime.essence`,
/// 2.4.6, #69008 essence part): parameters would fail request lowering on every later turn.
fn resource_blob_files(contents: &[Value]) -> Vec<ToolContent> {
    contents
        .iter()
        .filter_map(|part| {
            let mime = part.get("mimeType").and_then(Value::as_str)?;
            let blob = part.get("blob").and_then(Value::as_str)?;
            if part.get("type").and_then(Value::as_str) != Some("blob") {
                return None;
            }
            let mime = crate::mime::essence(mime);
            if !crate::tools::read::MEDIA_MIMES.contains(&mime.as_str()) {
                return None;
            }
            Some(ToolContent::File { uri: format!("data:{mime};base64,{blob}"), mime, name: None })
        })
        .collect()
}

/// Drop every part's `_meta` (`contents.map(({_meta: _, ...part}) => part)`, 2.5.1): it is for MCP App hosts,
/// such as a view's CSP, not for the model.
fn without_meta(mut output: Value) -> Value {
    if let Some(contents) = output.get_mut("contents").and_then(Value::as_array_mut) {
        for part in contents.iter_mut() {
            if let Value::Object(map) = part {
                map.remove("_meta");
            }
        }
    }
    output
}

/// Drop MCP App views (`ui://` resources and templates, 2.5.1) from a catalog: UI for the client to render,
/// not content for the model.
fn without_app_views(mut output: Value) -> Value {
    if let Some(resources) = output.get_mut("resources").and_then(Value::as_array_mut) {
        resources.retain(|resource| !resource.get("uri").and_then(Value::as_str).is_some_and(|uri| uri.starts_with("ui://")));
    }
    if let Some(templates) = output.get_mut("templates").and_then(Value::as_array_mut) {
        templates.retain(|template| {
            !template.get("uriTemplate").and_then(Value::as_str).is_some_and(|uri| uri.starts_with("ui://"))
        });
    }
    output
}

#[async_trait]
impl Tool for ReadMcpResource {
    fn name(&self) -> &str {
        "read_mcp_resource"
    }

    fn options(&self) -> ToolOptions {
        ToolOptions { idempotent: true, ..ToolOptions::codemode("opencode") }
    }

    fn definition(&self, _ctx: &DefinitionContext) -> ToolDefinition {
        super::definition("opencode_read_mcp_resource", READ_DESCRIPTION, include_str!("../../schemas/opencode_read_mcp_resource.json"))
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let input: ReadInput = decode(input)?;
        let resource = format!("{}:{}", input.server, input.uri);
        let fail = |m: String| ToolError::with_cause(format!("Unable to read MCP resource {resource}: {m}"), ErrorCause::Error(m));
        let request = ctx.permission(
            "opencode_read_mcp_resource",
            vec![resource.clone()],
            Some(vec![format!("{}:*", input.server)]),
            Some(meta(vec![("server", json!(input.server)), ("uri", json!(input.uri))])),
        );
        if let Err(error) = ctx.host.ask_permission(request).await {
            let message = match &error {
                crate::host::PermissionError::Corrected { feedback } => feedback.clone(),
                crate::host::PermissionError::Blocked { message } => message.clone(),
                crate::host::PermissionError::Other { message } => message.clone(),
                _ => String::new(),
            };
            return Err(error.into_tool_error(format!("Unable to read MCP resource {resource}: {message}")));
        }
        let Some(output) = ctx.host.mcp_read_resource(&input.server, &input.uri).await.map_err(fail)? else {
            return Err(ToolError::new(format!("MCP server \"{}\" is not connected or does not expose resources", input.server)));
        };
        // A part's `_meta` is for MCP App hosts (such as a view's CSP), not for the model (2.5.1).
        let output = without_meta(output);
        let content: Vec<ToolContent> = output
            .get("contents")
            .and_then(Value::as_array)
            .map(|parts| resource_blob_files(parts))
            .unwrap_or_default();
        Ok(ToolResult { output: Some(output), content, metadata: None })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{resource_blob_files, without_app_views, without_meta};
    use oc_schema::ToolContent;

    // mcp-resource.ts (2.4.6, #69008 essence part): blob parts are matched and emitted by their bare type.
    #[test]
    fn blob_files_use_the_bare_type() {
        let contents = json!([
            {"type": "blob", "mimeType": "application/pdf;name=Report.PDF", "blob": "JVBERg=="},
            {"type": "blob", "mimeType": "IMAGE/PNG", "blob": "AA"},
            {"type": "blob", "mimeType": "text/plain", "blob": "AA"},
            {"type": "text", "mimeType": "image/png", "text": "hi"},
            {"type": "blob", "blob": "AA"},
        ]);
        assert_eq!(
            resource_blob_files(contents.as_array().unwrap()),
            vec![
                ToolContent::File { uri: "data:application/pdf;base64,JVBERg==".into(), mime: "application/pdf".into(), name: None },
                ToolContent::File { uri: "data:image/png;base64,AA".into(), mime: "image/png".into(), name: None },
            ]
        );
    }

    // 2.5.1 (#68890): a part's `_meta` is for MCP App hosts, not for the model.
    #[test]
    fn meta_is_stripped_from_every_part() {
        let output = json!({
            "server": "s", "uri": "ui://view",
            "contents": [
                {"type": "text", "uri": "ui://view", "text": "hi", "_meta": {"ui": {"csp": {}}}},
                {"type": "blob", "uri": "x", "blob": "AA"},
                "plain",
            ],
        });
        assert_eq!(
            without_meta(output),
            json!({
                "server": "s", "uri": "ui://view",
                "contents": [
                    {"type": "text", "uri": "ui://view", "text": "hi"},
                    {"type": "blob", "uri": "x", "blob": "AA"},
                    "plain",
                ],
            })
        );
        // Anything else passes through untouched.
        assert_eq!(without_meta(json!({"contents": "nope"})), json!({"contents": "nope"}));
        assert_eq!(without_meta(json!(null)), json!(null));
    }

    // 2.5.1 (#68890): `ui://` resources and templates are UI for the client, hidden from the model.
    #[test]
    fn app_views_are_hidden_from_the_catalog() {
        let output = json!({
            "resources": [
                {"server": "s", "name": "view", "uri": "ui://view"},
                {"server": "s", "name": "doc", "uri": "docs://readme"},
                {"server": "s", "name": "bare"},
            ],
            "templates": [
                {"server": "s", "name": "apptpl", "uriTemplate": "ui://tpl/{id}"},
                {"server": "s", "name": "record", "uriTemplate": "records://{id}"},
            ],
        });
        assert_eq!(
            without_app_views(output),
            json!({
                "resources": [
                    {"server": "s", "name": "doc", "uri": "docs://readme"},
                    {"server": "s", "name": "bare"},
                ],
                "templates": [{"server": "s", "name": "record", "uriTemplate": "records://{id}"}],
            })
        );
        assert_eq!(without_app_views(json!({"resources": "nope"})), json!({"resources": "nope"}));
    }
}
