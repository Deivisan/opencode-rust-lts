//! The built-in tools under `experimental.full_codemode` (2.3.1): `shell`, `read`, `edit`, `write`,
//! `patch` and `websearch` move into Code Mode, where programs call them as `tools.<name>`, and `grep`, `glob` and
//! `webfetch` are hidden (programs use their own code and the `fetch` global). Each plugin registers its tool with
//! the Code Mode options, so the change is made here, over the registered tool (#64284, #64335, #64364, #64368,
//! #64372, #64386, #64475, #64497).

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use crate::tool::{DefinitionContext, Tool, ToolContext, ToolDefinition, ToolError, ToolOptions, ToolResult};

/// The tools `modelTools` hides while full Code Mode applies (`fullCodeModeHidden`): programs search and fetch
/// through shell and their `fetch` global, so these tools only add noise.
pub const HIDDEN: &[&str] = &["glob", "grep", "webfetch"];

/// `read`'s description in Code Mode (2.4.3, #65732, #66927), which attaches media to the `execute` result instead of
/// numbering lines.
pub const READ_DESCRIPTION: &str = "Read a file or directory: text, images, and PDFs. An image or PDF is attached to the execute result even if the program doesn't return it. A call returns one page, at most 2000 lines or 50 KB, and `next` is where the following page starts. Use `Bun.file` to read files without these limits.";

/// `edit`'s description in Code Mode (`options.codemode.description`, 2.4.1).
pub const EDIT_DESCRIPTION: &str = "Edit a file by replacing `oldString` with `newString` (must differ). Preserve exact indentation without line-number prefixes. Use `\\n` for line breaks; existing LF/CRLF endings are preserved unless `oldString` and `newString` differ only in `\\r`. `oldString` must match once unless `replaceAll` is true; add context to disambiguate.";

/// `write`'s description in Code Mode (2.4.1).
pub const WRITE_DESCRIPTION: &str = "Create a new file or overwrite an existing file on the local filesystem, creating missing parent directories automatically. Prefer `edit` for partial changes to existing files.";

/// `patch`'s description in Code Mode (2.4.1).
pub const PATCH_DESCRIPTION: &str = "Apply multi-file edits inside `*** Begin Patch` ... `*** End Patch`. Start each operation with `*** Add File: <path>` (every content line prefixed with `+`), `*** Delete File: <path>`, or `*** Update File: <path>` (optional `*** Move to: <path>`, then `@@ [context]` hunks with space/`-`/`+` line prefixes).";

/// The Code Mode registration of a built-in tool, or `None` for a tool that stays direct. `shell` is the compatible
/// shell's name, which both the direct and the Code Mode description of `shell` name.
pub fn variant(tool: &Arc<dyn Tool>, shell: Option<&str>) -> Option<Arc<dyn Tool>> {
    // Registered by another plugin under a built-in's name: left alone.
    if tool.options().namespace.is_some() {
        return None;
    }
    // Every one is pinned, so the catalog always lists it; `read` and `websearch` are safe to repeat (2.4.5).
    let idempotent = match tool.name() {
        "shell" | "edit" | "write" | "patch" => false,
        "read" | "websearch" => true,
        _ => return None,
    };
    Some(Arc::new(CodeModeTool { inner: tool.clone(), idempotent, shell: shell.map(String::from) }))
}

struct CodeModeTool {
    inner: Arc<dyn Tool>,
    idempotent: bool,
    shell: Option<String>,
}

#[async_trait]
impl Tool for CodeModeTool {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn options(&self) -> ToolOptions {
        ToolOptions { codemode: true, pinned: true, idempotent: self.idempotent, ..self.inner.options() }
    }

    /// The direct definition: an agent that can't run `execute` keeps the tool direct, as registered.
    fn definition(&self, ctx: &DefinitionContext) -> ToolDefinition {
        self.inner.definition(ctx)
    }

    /// `options.codemode`'s description and input, which Code Mode lists and checks calls against.
    fn codemode_definition(&self) -> Option<ToolDefinition> {
        let direct = || self.inner.definition(&DefinitionContext::default());
        let described = |description: &str| ToolDefinition { description: description.into(), ..direct() };
        match self.inner.name() {
            "shell" => Some(super::shell::code_mode_definition(self.shell.as_deref())),
            "read" => Some(described(READ_DESCRIPTION)),
            "edit" => Some(described(EDIT_DESCRIPTION)),
            "write" => Some(described(WRITE_DESCRIPTION)),
            "patch" => Some(described(PATCH_DESCRIPTION)),
            _ => None,
        }
    }

    fn advertised(&self, ctx: &DefinitionContext) -> bool {
        self.inner.advertised(ctx)
    }

    fn prepare_input(&self, input: Value) -> Value {
        self.inner.prepare_input(input)
    }

    async fn execute(&self, mut input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        if ctx.codemode
            && self.inner.name() == "shell"
            && let Some(object) = input.as_object_mut()
        {
            // Code Mode input has no timeout or background parameter: decoding drops the keys, so the command runs in
            // the foreground until it exits (2.4.5).
            object.shift_remove("background");
            object.shift_remove("timeout");
        }
        self.inner.execute(input, ctx).await
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn shell_definition_has_no_timeout_or_background() {
        let definition = super::super::shell::code_mode_definition(Some("bash"));
        let properties = definition.input_schema["properties"].as_object().unwrap();
        assert_eq!(properties.keys().collect::<Vec<_>>(), ["command", "workdir"]);
        assert!(!definition.description.contains("Background commands return immediately"));
        assert!(definition.description.contains("using bash."));
        assert!(definition.description.ends_with(
            "Commands run until they exit. The current session ID is available in the OPENCODE_SESSION_ID environment variable."
        ));
        let output = definition.output_schema.unwrap();
        assert!(output["properties"]["shellID"]["description"].as_str().unwrap().contains("A result without shellID is final"));
    }
}
