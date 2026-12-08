//! `classify` (`core/src/tool/plugin/classify.ts`, 2.4.6 #68644): a fast classifier over a decision model. Core
//! registers it only while a decision model is available (`opencode.tool.classify`); the questions go through the
//! host (`Generate.decisions`). Code Mode scripts get the structured output (answers keyed by question name, each
//! answer's own `name` dropped); a direct call shows one line per answer instead.

use async_trait::async_trait;
use serde_json::{Map, Value, json};

use crate::host::ModelSummary;
use crate::tool::{DefinitionContext, Tool, ToolContext, ToolDefinition, ToolError, ToolOptions, ToolResult, meta};
use crate::util::js;
use crate::validate::{Issue, PathSegment};

pub const NAME: &str = "classify";

pub const DESCRIPTION: &str = "A fast classifier: labels content, answers yes/no and rates on a scale, with probabilities instead of text. It can't reason or write.\n\
Use it instead of judging items yourself to label, filter or rate many of them, or for a calibrated yes/no.\n\
\"predicate\": how likely a statement is true. \"choice\": one value from a fixed set. \"score\": ordered levels, lowest first.\n\
Split vague judgments into small checkable ones and combine them in code: instead of \"Is this review negative?\", ask \"The reviewer asks for a refund.\", \"The reviewer mentions a defect.\" and score their tone.\n\
Ask every question about one input in one call; run inputs in parallel.";

const SCHEMA: &str = include_str!("../../schemas/classify.json");
/// A failure that is not a `ToolFailure` of the tool's own (`Unable to classify`).
const LEAF: &str = "Unable to classify";
/// The `Part` annotation message (`classify.ts`).
const PART_MESSAGE: &str = "Expected { type: \"text\", text } or { type: \"json\", value }. To classify one object, pass it as input itself.";
/// The questions annotation message (`classify.ts`).
const QUESTION_MESSAGE: &str = "Expected a question object, e.g. { type: \"predicate\", name: \"bug\", instructions: \"The text is a bug report.\" }";

pub struct ClassifyTool;

impl ClassifyTool {
    /// `resolveModel`: the named decision model, or the session provider's, or the first available one.
    async fn resolve_model(&self, ctx: &ToolContext, input: Option<&str>) -> Result<ModelSummary, ToolError> {
        let available = ctx.host.models_list(&["decision".to_string()]).await.map_err(|m| ToolError::caused_by(LEAF, m))?;
        let Some(input) = input else {
            let session = ctx.host.session_get(&ctx.session_id).await.map_err(|m| ToolError::caused_by(LEAF, m))?;
            let provider_id = session.model.map(|m| m.provider_id);
            let model = available.iter().find(|m| Some(&m.provider_id) == provider_id.as_ref()).or(available.first());
            return model.cloned().ok_or_else(|| ToolError::new("No decision model is available."));
        };
        let Some(reference) = super::subagent::parse_model(input) else {
            return Err(ToolError::new(format!("Invalid model \"{input}\". Use \"providerID/modelID\".")));
        };
        available
            .iter()
            .find(|m| m.provider_id == reference.provider_id && m.id == reference.id)
            .cloned()
            .ok_or_else(|| {
                ToolError::new(format!(
                    "Model \"{}/{}\" is not an available decision model. Use the models tool with type: \"decision\" to see what is available.",
                    reference.provider_id, reference.id
                ))
            })
    }
}

/// Whether `value` is one decision part (`isPart`): a text part or a JSON part, nothing else carried.
fn is_part(value: &Value) -> bool {
    let Some(object) = value.as_object() else { return false };
    match object.get("type").and_then(Value::as_str) {
        Some("text") => object.get("text").is_some_and(Value::is_string) && object.keys().all(|k| k == "type" || k == "text"),
        Some("json") => object.contains_key("value") && object.keys().all(|k| k == "type" || k == "value"),
        _ => false,
    }
}

/// The `input` decode: text becomes one text part, an array is parts as given, and any other object is one part
/// when it is one, else one JSON part holding the object.
fn normalize_input(input: &Value) -> Vec<Value> {
    match input {
        Value::String(text) => vec![json!({ "type": "text", "text": text })],
        Value::Array(parts) => parts.clone(),
        Value::Object(_) if is_part(input) => vec![input.clone()],
        other => vec![json!({ "type": "json", "value": other })],
    }
}

/// The questions decode: a numeric choice value is sent as its string (`Choice`'s finite-to-string codec).
fn normalize_questions(questions: &[Value]) -> Vec<Value> {
    questions
        .iter()
        .map(|question| {
            let mut question = question.clone();
            if question.get("type").and_then(Value::as_str) == Some("choice")
                && let Some(choices) = question.get_mut("choices").and_then(Value::as_array_mut)
            {
                for choice in choices {
                    if let Some(value) = choice.get("value").filter(|v| v.is_number()) {
                        let text = js::json_number(value.as_number().unwrap());
                        choice["value"] = json!(text);
                    }
                }
            }
            question
        })
        .collect()
}

/// `String(value)` for the choice/score values a line prints.
fn js_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js::json_number(n),
        Value::Null => "null".into(),
        other => other.to_string(),
    }
}

/// `Number(value.toFixed(2))` as the template prints it.
fn p(value: f64) -> String {
    let text = format!("{value:.2}");
    text.parse::<f64>().map_or_else(|_| text.clone(), |n| js::number(n))
}

/// One line per answer, with other options only when they're close: `"area: payments 0.94 (ui 0.31)"`.
fn line(answer: &Value) -> String {
    let name = answer.get("name").and_then(Value::as_str).unwrap_or_default();
    let probability = |v: &Value| v.get("probability").and_then(Value::as_f64).unwrap_or(0.0);
    match answer.get("type").and_then(Value::as_str).unwrap_or_default() {
        "error" => {
            let reason = answer.get("reason").and_then(Value::as_str).unwrap_or_default();
            let message = answer.get("message").and_then(Value::as_str);
            match message {
                Some(message) => format!("{name}: error {reason}: {message}"),
                None => format!("{name}: error {reason}"),
            }
        }
        "predicate" => {
            let value = probability(answer);
            format!("{name}: {} {}", value >= 0.5, p(value.max(1.0 - value)))
        }
        kind => {
            let options: Vec<(String, f64)> = answer
                .get("probabilities")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|option| {
                    let label = match option.get("label") {
                        Some(label) => js_string(label),
                        None => option.get("value").map(js_string).unwrap_or_default(),
                    };
                    (label, probability(option))
                })
                .collect();
            let confidence = answer.get("confidence").and_then(Value::as_f64).unwrap_or(0.0);
            // `reduce` keeps the first best.
            let mut top: Option<usize> = None;
            for (index, option) in options.iter().enumerate() {
                if top.is_none_or(|best| option.1 > options[best].1) {
                    top = Some(index);
                }
            }
            let (top_label, top_probability) = match top {
                Some(index) => (options[index].0.clone(), options[index].1),
                None => {
                    let label = match kind {
                        "choice" => answer.get("choice").map(js_string).unwrap_or_default(),
                        _ => answer.get("score").map(js_string).unwrap_or_default(),
                    };
                    (label, confidence)
                }
            };
            let mut close: Vec<&(String, f64)> = options
                .iter()
                .enumerate()
                .filter(|(index, option)| Some(*index) != top && option.1 >= 0.1)
                .map(|(_, option)| option)
                .collect();
            close.sort_by(|a, b| b.1.total_cmp(&a.1));
            let close: Vec<String> = close.iter().map(|option| format!("{} {}", option.0, p(option.1))).collect();
            if close.is_empty() {
                format!("{name}: {top_label} {}", p(top_probability))
            } else {
                format!("{name}: {top_label} {} ({})", p(top_probability), close.join(", "))
            }
        }
    }
}

/// Whether `issue`'s path is `head` then `index` or under it.
fn under(issue: &Issue, head: &str, index: usize) -> bool {
    matches!(&issue.path[..], [PathSegment::Key(k), PathSegment::Index(i), ..] if k == head && *i == index)
}

/// Replaces the issues `under` head/index with one at that path, keeping their stand, as the annotated union
/// schemas report their custom message in place of the member issues.
fn replace(issues: &mut Vec<Issue>, head: &str, index: usize, message: &str) {
    let Some(at) = issues.iter().position(|issue| under(issue, head, index)) else { return };
    issues.retain(|issue| !under(issue, head, index));
    let at = at.min(issues.len());
    issues.insert(at, Issue::new(vec![PathSegment::Key(head.into()), PathSegment::Index(index)], message.to_string()));
}

#[async_trait]
impl Tool for ClassifyTool {
    fn name(&self) -> &str {
        NAME
    }

    fn options(&self) -> ToolOptions {
        ToolOptions { codemode: true, ..ToolOptions::default() }
    }

    fn definition(&self, _ctx: &DefinitionContext) -> ToolDefinition {
        super::definition(NAME, DESCRIPTION, SCHEMA)
    }

    /// The questions and input-part unions carry upstream's custom messages (`annotate({ message })`).
    fn validate(&self, input: &Value) -> Vec<Issue> {
        let definition = self.definition(&DefinitionContext::default());
        let mut issues = crate::validate::validate(&definition.input_schema, input, crate::validate::Flavor::Effect);
        if let Some(questions) = input.get("questions").and_then(Value::as_array) {
            for (index, question) in questions.iter().enumerate() {
                let known = question
                    .get("type")
                    .and_then(Value::as_str)
                    .is_some_and(|t| matches!(t, "predicate" | "choice" | "score"));
                if !known {
                    replace(&mut issues, "questions", index, QUESTION_MESSAGE);
                    if !issues.iter().any(|issue| under(issue, "questions", index)) {
                        issues.push(Issue::new(
                            vec![PathSegment::Key("questions".into()), PathSegment::Index(index)],
                            QUESTION_MESSAGE.to_string(),
                        ));
                    }
                }
            }
        }
        if let Some(parts) = input.get("input").and_then(Value::as_array) {
            for (index, part) in parts.iter().enumerate() {
                if !is_part(part) {
                    replace(&mut issues, "input", index, PART_MESSAGE);
                    if !issues.iter().any(|issue| under(issue, "input", index)) {
                        issues.push(Issue::new(vec![PathSegment::Key("input".into()), PathSegment::Index(index)], PART_MESSAGE.to_string()));
                    }
                }
            }
        }
        issues
    }

    async fn execute(&self, raw: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let parts = normalize_input(raw.get("input").unwrap_or(&Value::Null));
        let questions = raw.get("questions").and_then(Value::as_array).map_or_else(Vec::new, |q| normalize_questions(q));
        let model = self.resolve_model(&ctx, raw.get("model").and_then(Value::as_str)).await?;
        let reference = format!("{}/{}", model.provider_id, model.id);
        let request = json!({
            "model": { "providerID": model.provider_id, "id": model.id },
            "input": parts,
            "questions": questions,
        });
        let result = ctx.host.generate_decisions(request).await.map_err(|m| ToolError::caused_by(LEAF, m))?;
        let answers = result.get("answers").and_then(Value::as_array).cloned().unwrap_or_default();
        // Answers are keyed by question name, so each drops its own.
        let mut output = Map::new();
        for answer in &answers {
            let Some(mut answer) = answer.as_object().cloned() else { continue };
            let name = answer.remove("name").and_then(|n| n.as_str().map(String::from)).unwrap_or_default();
            output.insert(name, Value::Object(answer));
        }
        let mut pairs = vec![("model", json!(reference))];
        // `cost` is spread only when defined; `tokens` only when present (`result.tokens ? …`).
        let cost = result.get("cost").filter(|v| !v.is_null()).cloned();
        let tokens = result.get("tokens").filter(|v| !v.is_null()).cloned();
        if let Some(cost) = cost {
            pairs.push(("cost", cost));
        }
        if let Some(tokens) = tokens {
            pairs.push(("tokens", tokens));
        }
        Ok(ToolResult::text(answers.iter().map(line).collect::<Vec<_>>().join("\n"))
            .with_output(Value::Object(output))
            .with_metadata(meta(pairs)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{ModelSummary, PermissionError, PermissionRequest, SessionSummary, ToolHost};
    use parking_lot::Mutex;
    use std::sync::Arc;

    /// Answers like upstream's fixture: predicate 0.9, choice the first choice at probability 1.
    fn fixture_answers(request: &Value) -> Value {
        let answers: Vec<Value> = request["questions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|question| {
                let name = question["name"].as_str().unwrap_or_default();
                match question["type"].as_str().unwrap_or_default() {
                    "choice" => {
                        let value = question["choices"][0]["value"].clone();
                        json!({"type": "choice", "name": name, "choice": value, "probabilities": [{"value": value, "probability": 1}], "confidence": 1})
                    }
                    "score" => json!({"type": "score", "name": name, "score": 2, "probabilities": [{"value": 2, "label": "fine", "probability": 1}], "confidence": 1}),
                    _ => json!({"type": "predicate", "name": name, "probability": 0.9}),
                }
            })
            .collect();
        json!({ "answers": answers })
    }

    #[derive(Default)]
    struct Fake {
        models: Mutex<Vec<ModelSummary>>,
        session_provider: Mutex<Option<String>>,
        requests: Mutex<Vec<Value>>,
        /// Answers to return instead of the fixture, or the failure message.
        reply: Mutex<Option<Result<Value, String>>>,
    }

    #[async_trait]
    impl ToolHost for Fake {
        async fn ask_permission(&self, _request: PermissionRequest) -> Result<(), PermissionError> {
            Ok(())
        }
        async fn models_list(&self, types: &[String]) -> Result<Vec<ModelSummary>, String> {
            assert_eq!(types, ["decision".to_string()]);
            Ok(self.models.lock().clone())
        }
        async fn session_get(&self, session_id: &str) -> Result<SessionSummary, String> {
            let model = self.session_provider.lock().clone().map(|p| oc_schema::ModelRef { id: "chat".into(), provider_id: p, variant: None });
            Ok(SessionSummary { id: session_id.into(), parent_id: None, agent: None, model, directory: String::new() })
        }
        async fn generate_decisions(&self, request: Value) -> Result<Value, String> {
            self.requests.lock().push(request.clone());
            match self.reply.lock().clone() {
                Some(reply) => reply,
                None => Ok(fixture_answers(&request)),
            }
        }
    }

    fn model(provider: &str, id: &str) -> ModelSummary {
        ModelSummary {
            provider_id: provider.into(),
            id: id.into(),
            name: id.into(),
            family: None,
            released: 0.0,
            variants: vec![],
            cost: json!([]),
            status: "active".into(),
            input: vec!["text".into()],
        }
    }

    fn ctx(fake: Arc<Fake>) -> (tempfile::TempDir, ToolContext) {
        let dir = tempfile::tempdir().unwrap();
        let mut global = oc_util::Global::resolve();
        global.tmp = dir.path().join(".tmp");
        global.home = dir.path().join(".home");
        let ctx = ToolContext {
            codemode: false,
            parent_call_id: None,
            calls: None,
            session_id: "ses_test".into(),
            message_id: "msg_test".into(),
            call_id: "call_1".into(),
            agent: "build".into(),
            directory: std::path::PathBuf::from("/tmp"),
            worktree: std::path::PathBuf::from("/tmp"),
            project_id: "prj".into(),
            workspace_id: None,
            global: Arc::new(global),
            cancel: tokio_util::sync::CancellationToken::new(),
            stop: Default::default(),
            progress: Arc::new(|_| {}),
            config: Arc::new(crate::tool::ToolConfig::default()),
            host: fake,
        };
        (dir, ctx)
    }

    async fn run(ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
        crate::registry::execute_tool(&ClassifyTool, NAME, input, ctx.clone(), &crate::registry::NoHooks).await
    }

    // tool-video-generate.test.ts "classify" (2.4.6, #68644): registers while a decision model is available (the
    // gating half is oc-core's `base_registry`) and returns answers by name.
    #[tokio::test]
    async fn returns_answers_by_name_with_the_line_text() {
        let fake = Arc::new(Fake::default());
        *fake.models.lock() = vec![model("test", "judge")];
        *fake.session_provider.lock() = Some("test".into());
        let (_dir, ctx) = ctx(fake.clone());
        let result = run(
            &ctx,
            json!({
                "input": "Sorry about that, refunding you now.",
                "questions": [{ "type": "predicate", "name": "apology", "instructions": "The reply apologizes." }],
            }),
        )
        .await
        .unwrap();
        assert_eq!(result.output, Some(json!({"apology": {"type": "predicate", "probability": 0.9}})));
        assert_eq!(result.text_content(), "apology: true 0.9");
        assert_eq!(
            result.metadata.clone().map(|m| Value::Object(m.into_iter().collect())),
            Some(json!({ "model": "test/judge" }))
        );
        assert_eq!(
            fake.requests.lock()[0],
            json!({
                "model": { "providerID": "test", "id": "judge" },
                "input": [{ "type": "text", "text": "Sorry about that, refunding you now." }],
                "questions": [{ "type": "predicate", "name": "apology", "instructions": "The reply apologizes." }],
            })
        );

        // Loose input: one object becomes a JSON part, and numeric choices are sent and answered as strings.
        let rating = run(
            &ctx,
            json!({
                "input": { "stars": 5, "text": "Great" },
                "questions": [{ "type": "choice", "name": "rating", "instructions": "The rating.", "choices": [{ "value": 5 }, { "value": 1 }] }],
            }),
        )
        .await
        .unwrap();
        assert_eq!(
            rating.output,
            Some(json!({"rating": {"type": "choice", "choice": "5", "probabilities": [{"value": "5", "probability": 1}], "confidence": 1}}))
        );
        assert_eq!(rating.text_content(), "rating: 5 1");
        assert_eq!(fake.requests.lock()[1]["input"], json!([{ "type": "json", "value": { "stars": 5, "text": "Great" } }]));
        assert_eq!(
            fake.requests.lock()[1]["questions"][0]["choices"],
            json!([{ "value": "5" }, { "value": "1" }])
        );

        let rejected = run(&ctx, json!({ "input": "x", "questions": ["Is it a bug?"] })).await.unwrap_err();
        assert!(
            rejected.model_message().contains("questions[0]: Expected a question object, e.g. { type: \"predicate\""),
            "{}",
            rejected.model_message()
        );
    }

    async fn ask(ctx: &ToolContext, model: Option<&str>) -> Result<ToolResult, ToolError> {
        let mut input = json!({
            "input": "x",
            "questions": [{ "type": "predicate", "name": "bug", "instructions": "The text is a bug report." }],
        });
        if let Some(model) = model {
            input["model"] = json!(model);
        }
        run(ctx, input).await
    }

    #[tokio::test]
    async fn resolves_models_like_upstream_and_reports_the_exact_errors() {
        let fake = Arc::new(Fake::default());
        let (_dir, ctx) = ctx(fake.clone());
        // No decision model at all.
        assert_eq!(ask(&ctx, None).await.unwrap_err().message, "No decision model is available.");
        *fake.models.lock() = vec![model("other", "first"), model("test", "judge")];
        *fake.session_provider.lock() = Some("test".into());
        // The session provider's decision model wins over the first.
        ask(&ctx, None).await.unwrap();
        assert_eq!(fake.requests.lock().last().unwrap()["model"], json!({"providerID": "test", "id": "judge"}));
        // A named one, variant and all, resolves by provider and id.
        ask(&ctx, Some("other/first#v1")).await.unwrap();
        assert_eq!(fake.requests.lock().last().unwrap()["model"], json!({"providerID": "other", "id": "first"}));
        assert_eq!(ask(&ctx, Some("director")).await.unwrap_err().message, "Invalid model \"director\". Use \"providerID/modelID\".");
        assert_eq!(
            ask(&ctx, Some("test/nope")).await.unwrap_err().message,
            "Model \"test/nope\" is not an available decision model. Use the models tool with type: \"decision\" to see what is available."
        );
        // A backend failure is the leaf's cause, not the leaf itself.
        *fake.reply.lock() = Some(Err("provider exploded".into()));
        let failed = ask(&ctx, None).await.unwrap_err();
        assert_eq!(failed.message, LEAF);
        assert_eq!(failed.model_message(), "provider exploded");
    }

    #[test]
    fn lines_match_upstream() {
        assert_eq!(line(&json!({"type": "predicate", "name": "bug", "probability": 0.9})), "bug: true 0.9");
        assert_eq!(line(&json!({"type": "predicate", "name": "bug", "probability": 0.2})), "bug: false 0.8");
        assert_eq!(
            line(&json!({
                "type": "choice", "name": "area", "choice": "payments", "confidence": 0.94,
                "probabilities": [
                    { "value": "ui", "probability": 0.31 },
                    { "value": "payments", "probability": 0.94 },
                    { "value": "docs", "probability": 0.05 },
                ],
            })),
            "area: payments 0.94 (ui 0.31)"
        );
        assert_eq!(
            line(&json!({
                "type": "score", "name": "tone", "score": 1.5, "confidence": 0.5,
                "probabilities": [
                    { "value": 0, "label": "angry", "probability": 0.25 },
                    { "value": 1, "label": "flat", "probability": 0.5 },
                    { "value": 2, "label": "warm", "probability": 0.25 },
                ],
            })),
            "tone: flat 0.5 (angry 0.25, warm 0.25)"
        );
        // No probabilities: the choice/score itself with the confidence.
        assert_eq!(line(&json!({"type": "choice", "name": "area", "choice": true, "probabilities": [], "confidence": 1})), "area: true 1");
        assert_eq!(line(&json!({"type": "error", "name": "bug", "reason": "refused"})), "bug: error refused");
        assert_eq!(
            line(&json!({"type": "error", "name": "bug", "reason": "refused", "message": "cannot say"})),
            "bug: error refused: cannot say"
        );
    }

    #[tokio::test]
    async fn metadata_carries_cost_and_tokens_only_when_present() {
        let fake = Arc::new(Fake::default());
        *fake.models.lock() = vec![model("test", "judge")];
        *fake.reply.lock() = Some(Ok(json!({
            "answers": [{ "type": "predicate", "name": "bug", "probability": 0.9 }],
            "cost": 0.25,
            "tokens": { "input": 10, "output": 2 },
        })));
        let (_dir, ctx) = ctx(fake.clone());
        let result = run(
            &ctx,
            json!({"input": "x", "questions": [{ "type": "predicate", "name": "bug", "instructions": "Is it a bug?" }]}),
        )
        .await
        .unwrap();
        assert_eq!(
            result.metadata.clone().map(|m| Value::Object(m.into_iter().collect())),
            Some(json!({ "model": "test/judge", "cost": 0.25, "tokens": { "input": 10, "output": 2 } }))
        );
    }
}
