//! Freeform tools as OpenAI custom tools, shared by Responses and Chat Completions (`protocols/openai-freeform.ts`):
//! <https://platform.openai.com/docs/guides/function-calling#custom-tools>. Calls keep the normal `{ field: raw }`
//! input everywhere else; only the wire carries raw text.

use super::shared::flatten_tools;
use super::tool_stream::{PendingTool, StreamKey, ToolStream};
use crate::json::{encode, js_string, normalize_numbers, num, Object};
use crate::types::{Freeform, FreeformFormat, LLMEvent, LLMRequest, ProviderMetadata, ToolDefinition};
use indexmap::IndexMap;
use serde_json::{json, Value};

/// A tool that goes out as a custom tool.
#[derive(Debug, Clone, PartialEq)]
pub struct Custom {
    /// The tool's required string parameter, which the raw text fills.
    pub field: String,
    pub format: Freeform,
    /// The tool's other parameters, set on a first line.
    pub options: Option<CustomOptions>,
}

/// How a custom tool with other parameters takes them.
#[derive(Debug, Clone, PartialEq)]
pub struct CustomOptions {
    pub fields: Vec<OptionField>,
    /// How to write the line, added to the custom tool's description.
    pub description: String,
    /// The grammar for the line and the raw text, when the model takes Lark.
    pub grammar: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OptionField {
    pub name: String,
    pub schema: Object,
    pub required: bool,
}

/// The other parameters go on a first line as a JSON object, `// @options: {"timeout": 5000}`, then the field's text.
/// It is a JavaScript comment, so the line reads naturally before code.
pub const PREFIX: &str = "// @options:";

/// How a tool goes out: a custom tool when it declares `freeform` in a format the model accepts (`formats`; none when
/// unset), with its required string parameter. Other parameters need a grammar for their values, and a raw text body
/// when the model can't take Lark; otherwise the tool stays a JSON tool.
pub fn resolve(tool: &ToolDefinition, formats: &[FreeformFormat]) -> Option<Custom> {
    let format = tool.freeform.as_ref()?;
    let field = ToolDefinition::freeform_field(&tool.input_schema, Some(format))?;
    if tool.native.is_some() || !formats.contains(&format.format()) {
        return None;
    }
    let lark = formats.contains(&FreeformFormat::Lark);
    let required: Vec<&str> =
        tool.input_schema.get("required").and_then(Value::as_array).map(|r| r.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    let fields: Vec<OptionField> = tool
        .input_schema
        .get("properties")
        .and_then(Value::as_object)
        .map(|properties| {
            properties
                .iter()
                .filter(|(name, _)| **name != field)
                .map(|(name, schema)| OptionField {
                    name: name.clone(),
                    schema: schema.as_object().cloned().unwrap_or_default(),
                    required: required.contains(&name.as_str()),
                })
                .collect()
        })
        .unwrap_or_default();
    if fields.is_empty() {
        return Some(Custom { field, format: format.clone(), options: None });
    }
    let rules: Vec<String> = fields.iter().filter_map(|item| value_rule(&item.schema)).collect();
    if rules.len() != fields.len() || (!lark && !matches!(format, Freeform::Text { .. })) {
        return None;
    }
    let description = describe(&field, &fields);
    let grammar = lark.then(|| line_grammar(&fields, &rules, format));
    Some(Custom { field, format: format.clone(), options: Some(CustomOptions { fields, description, grammar }) })
}

/// Keys in any order, with spaces after `{`, `:` and `,` and before `}`. The tool's own schema checks the values it
/// gets, as it does for a JSON call. Without required parameters a call may leave the line out, so plain raw text
/// can't start with the prefix. A tool's own grammar becomes the body, its `start` renamed to `fb_start`.
fn line_grammar(fields: &[OptionField], rules: &[String], format: &Freeform) -> String {
    let text = matches!(format, Freeform::Text { .. });
    let body = if text { "ff_body" } else { "fb_start" };
    let plain = if text { "ff_plain" } else { body };
    let optional = if fields.iter().any(|item| item.required) { String::new() } else { format!(" | {plain}") };
    let pairs: Vec<String> = fields
        .iter()
        .zip(rules)
        .map(|(item, rule)| format!(r#"{} " "* ":" " "* {rule}"#, lark_string(&encode(&json!(item.name)))))
        .collect();
    let mut lines = vec![
        format!("start: ff_line {body}{optional}"),
        format!(r#"ff_line: {} " "* "{{" " "* ff_pair (" "* "," " "* ff_pair)* " "* "}}" "\n""#, lark_string(PREFIX)),
        format!("ff_pair: {}", pairs.join(" | ")),
    ];
    match format {
        Freeform::Text { .. } => {
            lines.push(r"ff_body: /[\s\S]+/".to_string());
            lines.push(format!("ff_plain: /{}/", not_starting_with(PREFIX)));
        }
        Freeform::Regex { pattern, .. } => lines.push(format!("fb_start: /{}/", escape_slashes(pattern))),
        Freeform::Lark { grammar, .. } => lines.push(rename_start(grammar)),
    }
    lines.join("\n")
}

/// `pattern.replace(/\\?\//g, "\\/")`: every slash, escaped or not, as `\/`.
fn escape_slashes(pattern: &str) -> String {
    static SLASH: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| regex::Regex::new(r"\\?/").unwrap());
    SLASH.replace_all(pattern, r"\/").into_owned()
}

/// `grammar.replace(/^([ \t]*)start([ \t]*:)/m, "$1fb_start$2")`: the first `start` rule becomes `fb_start`.
fn rename_start(grammar: &str) -> String {
    static START: once_cell::sync::Lazy<regex::Regex> =
        once_cell::sync::Lazy::new(|| regex::Regex::new(r"(?m)^([ \t]*)start([ \t]*:)").unwrap());
    START.replace(grammar, "${1}fb_start${2}").into_owned()
}

fn value_rule(schema: &Object) -> Option<String> {
    if let Some(Value::Array(values)) = schema.get("enum") {
        if values.is_empty() {
            return None;
        }
        let items: Vec<String> = values.iter().map(|item| lark_string(&encode(item))).collect();
        return Some(format!("({})", items.join(" | ")));
    }
    match schema.get("type").and_then(Value::as_str) {
        Some("boolean") => Some(r#"("true" | "false")"#.to_string()),
        Some("number") => Some(r"/-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?/".to_string()),
        Some("string") => Some(r#"/"(?:[^"\\\x00-\x1f]|\\["\\\/bfnrt]|\\u[0-9a-fA-F]{4})*"/"#.to_string()),
        Some("integer") => {
            let lowest = minimum(schema);
            Some(
                if lowest >= 1.0 {
                    "/[1-9][0-9]*/"
                } else if lowest >= 0.0 {
                    "/0|[1-9][0-9]*/"
                } else {
                    "/-?(?:0|[1-9][0-9]*)/"
                }
                .to_string(),
            )
        }
        _ => None,
    }
}

fn minimum(schema: &Object) -> f64 {
    let at_least = schema.get("minimum").and_then(Value::as_f64).unwrap_or(f64::NEG_INFINITY);
    let above = schema.get("exclusiveMinimum").and_then(Value::as_f64).map(|v| v + 1.0).unwrap_or(f64::NEG_INFINITY);
    at_least.max(above)
}

fn describe(field: &str, fields: &[OptionField]) -> String {
    let required: Vec<&OptionField> = fields.iter().filter(|item| item.required).collect();
    let example: Vec<&OptionField> = if required.is_empty() {
        vec![fields.iter().find(|item| item.schema.get("type").and_then(Value::as_str) == Some("boolean")).unwrap_or(&fields[0])]
    } else {
        required.clone()
    };
    let mut lines = vec![if required.is_empty() {
        format!(
            "To set the parameters below, start with a `{PREFIX}` line holding a JSON object of them, then write `{field}` from the next line. Leave the line out to use the defaults."
        )
    } else {
        format!("Start with a `{PREFIX}` line holding a JSON object of the parameters below, then write `{field}` from the next line.")
    }];
    for item in fields {
        let kind = match item.schema.get("enum") {
            Some(Value::Array(values)) => format!("one of {}", values.iter().map(encode).collect::<Vec<_>>().join(", ")),
            _ => item.schema.get("type").map(js_string).unwrap_or_else(|| "undefined".into()),
        };
        let required = if item.required { ", required" } else { "" };
        let description = match item.schema.get("description") {
            Some(Value::String(text)) => format!(": {text}"),
            _ => String::new(),
        };
        lines.push(format!("- `{}` ({kind}{required}){description}", item.name));
    }
    lines.push("For example:".into());
    let pairs: Vec<String> = example.iter().map(|item| format!("{}: {}", encode(&json!(item.name)), encode(&sample(&item.schema)))).collect();
    lines.push(format!("{PREFIX} {{{}}}", pairs.join(", ")));
    lines.push(format!("<{field}>"));
    lines.join("\n")
}

fn sample(schema: &Object) -> Value {
    if let Some(Value::Array(values)) = schema.get("enum") {
        return values.first().cloned().unwrap_or(Value::Null);
    }
    match schema.get("type").and_then(Value::as_str) {
        Some("boolean") => json!(true),
        Some("string") => json!("..."),
        _ => num(minimum(schema).max(1.0)),
    }
}

/// `JSON.stringify(text)`: a Lark string literal.
fn lark_string(text: &str) -> String {
    encode(&json!(text))
}

/// A regex for text that does not start with `prefix`: it differs from the prefix at some character, or is a shorter
/// prefix of it.
fn not_starting_with(prefix: &str) -> String {
    let chars: Vec<char> = prefix.chars().collect();
    let head = |end: usize| chars[..end].iter().map(|c| escape_regex(*c)).collect::<String>();
    let differs: Vec<String> = chars.iter().enumerate().map(|(index, c)| format!("{}[^{}]", head(index), escape_class(*c))).collect();
    let mut parts = vec![format!(r"(?:{})[\s\S]*", differs.join("|"))];
    parts.extend((1..chars.len()).map(head));
    parts.join("|")
}

fn escape_regex(c: char) -> String {
    if "\\^$.*+?()[]{}|/".contains(c) { format!("\\{c}") } else { c.to_string() }
}

fn escape_class(c: char) -> String {
    if "\\]^-/".contains(c) { format!("\\{c}") } else { c.to_string() }
}

/// Custom tools in this request, by flattened tool name.
pub fn tools(request: &LLMRequest) -> IndexMap<String, Custom> {
    flatten_tools(&request.tools)
        .iter()
        .filter_map(|tool| resolve(tool, &request.model.freeform).map(|custom| (tool.name.clone(), custom)))
        .collect()
}

/// The grammar to send (`{syntax, definition}`), or `None` for unconstrained text.
pub fn grammar(custom: &Custom) -> Option<Object> {
    let (syntax, definition) = match (&custom.options, &custom.format) {
        (Some(options), _) => ("lark", options.grammar.as_ref()?),
        (None, Freeform::Text { .. }) => return None,
        (None, Freeform::Regex { pattern, .. }) => ("regex", pattern),
        (None, Freeform::Lark { grammar, .. }) => ("lark", grammar),
    };
    let mut o = Object::new();
    o.insert("syntax".into(), json!(syntax));
    o.insert("definition".into(), json!(definition));
    Some(o)
}

/// The custom tool's description, with how to write the line when the tool has other parameters.
pub fn description(tool: &ToolDefinition, custom: &Custom) -> String {
    match &custom.options {
        Some(options) => format!("{}\n\n{}", tool.description, options.description),
        None => tool.description.clone(),
    }
}

/// Raw text replayed for a past call: its field after a line for the other parameters, or the whole input as JSON
/// when the field is not a string. The line the model wrote, saved as `header`, replays as is while it still says the
/// same, so the prompt cache holds; otherwise, as for a call another model made, a fresh line is written.
pub fn to_raw(custom: &Custom, input: &Value, header: Option<&Value>) -> String {
    let (Some(object), Some(Value::String(value))) = (input.as_object(), input.get(&custom.field)) else {
        return if input.is_null() { encode(&Value::Object(Object::new())) } else { encode(input) };
    };
    let fields = custom.options.as_ref().map(|o| o.fields.as_slice()).unwrap_or(&[]);
    let options = encode(&Value::Object(pick(fields, object)));
    if options == "{}" {
        return value.clone();
    }
    let header = header.and_then(Value::as_str);
    let same = header.and_then(decode_line).is_some_and(|saved| encode(&Value::Object(pick(fields, &saved))) == options);
    match header {
        Some(line) if same => format!("{line}\n{value}"),
        _ => format!("{PREFIX} {options}\n{value}"),
    }
}

fn pick(fields: &[OptionField], input: &Object) -> Object {
    fields.iter().filter_map(|item| input.get(&item.name).map(|value| (item.name.clone(), value.clone()))).collect()
}

/// A raw call read back: its JSON arguments, with the line it started with.
#[derive(Debug, Clone, PartialEq)]
pub struct Parsed {
    pub input: String,
    pub header: Option<String>,
}

/// JSON arguments for a raw call, with its line as `header`. A call to an undeclared custom tool fills `input`. A line
/// that isn't a JSON object stays raw text, which fails as malformed JSON; the tool's schema checks the rest.
pub fn parse(custom: Option<&Custom>, raw: &str) -> Parsed {
    let plain = || {
        let mut o = Object::new();
        o.insert(field(custom).into(), json!(raw));
        Parsed { input: encode(&Value::Object(o)), header: None }
    };
    let Some(custom) = custom.filter(|c| c.options.is_some()) else { return plain() };
    let Some(end) = raw.find('\n').filter(|_| raw.starts_with(PREFIX)) else { return plain() };
    let header = &raw[..end];
    let Some(mut options) = decode_line(header) else { return Parsed { input: raw.to_string(), header: None } };
    options.insert(custom.field.clone(), json!(raw[end + 1..]));
    Parsed { input: encode(&Value::Object(options)), header: Some(header.to_string()) }
}

/// The JSON object a line holds, numbers as JavaScript reads them.
fn decode_line(header: &str) -> Option<Object> {
    let value: Value = serde_json::from_str(header.get(PREFIX.len()..)?).ok()?;
    match normalize_numbers(value) {
        Value::Object(o) => Some(o),
        _ => None,
    }
}

fn field(custom: Option<&Custom>) -> &str {
    custom.map(|c| c.field.as_str()).unwrap_or("input")
}

// Streamed raw text is re-encoded as JSON-argument fragments, so the tool-input events match a JSON tool's.

/// The opening fragment, `{"field":"`, followed by the escaped first text.
pub fn stream_start(custom: Option<&Custom>, raw: &str) -> String {
    format!("{{{}:\"{}", encode(&json!(field(custom))), stream_delta(raw))
}

/// One raw chunk as the inside of a JSON string.
pub fn stream_delta(raw: &str) -> String {
    let encoded = encode(&json!(raw));
    encoded[1..encoded.len() - 1].to_string()
}

const STREAM_END: &str = "\"}";

/// Close the JSON fragment of each open custom call, and set its input from the raw text. With a `final` raw input
/// that the streamed fragments don't decode to, the final one sets the input and the streamed one stays unclosed. A
/// line the model wrote goes in the call's provider metadata as `header`, so it replays exactly.
pub fn close(
    tools: &mut ToolStream,
    keys: &[StreamKey],
    custom: &IndexMap<String, Custom>,
    metadata_key: &str,
    final_input: Option<&str>,
    events: &mut Vec<LLMEvent>,
) {
    for key in keys {
        let Some(pending) = tools.get(key) else { continue };
        let definition = custom.get(&pending.name);
        let streamed = serde_json::from_str::<Value>(&format!("{}{STREAM_END}", pending.input))
            .ok()
            .and_then(|value| value.get(field(definition)).cloned());
        if let Some(raw) = final_input.filter(|raw| streamed.as_ref().and_then(Value::as_str) != Some(*raw)) {
            let settled = settle(pending.clone(), definition, metadata_key, raw);
            tools.start(key.clone(), settled);
            continue;
        }
        let Some(appended) = tools.append(key.clone(), STREAM_END, events) else { continue };
        if let Some(Value::String(raw)) = streamed {
            tools.start(key.clone(), settle(appended, definition, metadata_key, &raw));
        }
    }
}

fn settle(mut tool: PendingTool, custom: Option<&Custom>, metadata_key: &str, raw: &str) -> PendingTool {
    let parsed = parse(custom, raw);
    tool.input = parsed.input;
    if let Some(header) = parsed.header {
        let mut metadata: ProviderMetadata = tool.provider_metadata.take().unwrap_or_default();
        let entry = metadata.entry(metadata_key.to_string()).or_insert_with(|| Value::Object(Object::new()));
        if !entry.is_object() {
            *entry = Value::Object(Object::new());
        }
        entry.as_object_mut().unwrap().insert("header".into(), json!(header));
        tool.provider_metadata = Some(metadata);
    }
    tool
}

/// Provider metadata marking a call that arrived as a custom tool call.
pub fn metadata(item_id: &str, custom: bool) -> Value {
    if custom { json!({"itemId": item_id, "custom": true}) } else { json!({"itemId": item_id}) }
}

/// Whether a replayed call keeps its item id: only when it goes out as the type it arrived as, since OpenAI item ids
/// name their type (`fc_`, `ctc_`). The `call_id` always survives.
pub fn keeps_item_id(provider_metadata: Option<&ProviderMetadata>, key: &str, custom: bool) -> bool {
    let arrived_custom = provider_metadata.and_then(|pm| pm.get(key)).and_then(|m| m.get("custom")) == Some(&Value::Bool(true));
    arrived_custom == custom
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocols::tool_stream::PendingTool;

    const ALL: [FreeformFormat; 3] = [FreeformFormat::Text, FreeformFormat::Lark, FreeformFormat::Regex];

    fn custom() -> Custom {
        Custom { field: "code".into(), format: Freeform::text(), options: None }
    }

    fn customs(custom: Custom) -> IndexMap<String, Custom> {
        IndexMap::from([("run".to_string(), custom)])
    }

    fn input_schema() -> Value {
        json!({"type": "object", "properties": {"code": {"type": "string"}}, "required": ["code"], "additionalProperties": false})
    }

    fn tool(f: impl FnOnce(&mut ToolDefinition)) -> ToolDefinition {
        let mut t = ToolDefinition::new("run", "Run code", input_schema()).with_freeform(Some(Freeform::text()));
        f(&mut t);
        t
    }

    const RAW: [&str; 3] = ["say \"hi\"\n\tdone\\", "naïve 😀 \u{2028}", "\u{0000} }{ ]"];

    /// openai-freeform.test.ts "resolves a freeform tool to its string field".
    #[test]
    fn resolves_a_freeform_tool_to_its_string_field() {
        assert_eq!(resolve(&tool(|_| {}), &ALL), Some(custom()));
        assert_eq!(resolve(&tool(|t| t.freeform = None), &ALL), None);
        assert_eq!(resolve(&tool(|t| t.native = Some(json!({"openai": {}}).as_object().cloned().unwrap())), &ALL), None);
        assert_eq!(resolve(&tool(|t| t.input_schema["properties"] = json!({"code": {"type": "number"}})), &ALL), None);
        assert_eq!(resolve(&tool(|t| t.input_schema["required"] = json!([])), &ALL), None);
        // Naming the only field changes nothing.
        assert_eq!(
            resolve(&tool(|t| t.freeform = Some(Freeform::text().with_field("code"))), &ALL),
            Some(Custom { field: "code".into(), format: Freeform::text().with_field("code"), options: None })
        );
    }

    /// openai-freeform.test.ts "only sends a format the model accepts, and none when the model doesn't say".
    #[test]
    fn only_sends_a_format_the_model_accepts() {
        assert_eq!(resolve(&tool(|_| {}), &[FreeformFormat::Text, FreeformFormat::Lark]), Some(custom()));
        assert_eq!(resolve(&tool(|_| {}), &[]), None);
        assert_eq!(resolve(&tool(|_| {}), &[FreeformFormat::Regex]), None);
    }

    /// openai-freeform.test.ts "converts between raw text and the JSON input".
    #[test]
    fn converts_between_raw_text_and_the_json_input() {
        for raw in RAW {
            let parsed: Value = serde_json::from_str(&parse(Some(&custom()), raw).input).unwrap();
            assert_eq!(parsed, json!({"code": raw}));
            assert_eq!(to_raw(&custom(), &json!({"code": raw}), None), raw);
        }
        assert_eq!(parse(None, "x"), Parsed { input: r#"{"input":"x"}"#.into(), header: None });
        assert_eq!(to_raw(&custom(), &json!({"code": 1}), None), r#"{"code":1}"#);
    }

    /// openai-freeform.test.ts "streams raw chunks as JSON fragments that add up to the input" (split at every
    /// character; Rust strings hold no lone surrogates).
    #[test]
    fn streams_raw_chunks_as_json_fragments_that_add_up_to_the_input() {
        for raw in RAW {
            let mut fragments = vec![stream_start(Some(&custom()), "")];
            fragments.extend(raw.chars().map(|c| stream_delta(&c.to_string())));
            let mut tools = ToolStream::new("test");
            tools.start(StreamKey::from("ctc_1"), PendingTool { input: fragments.concat(), ..PendingTool::new("call_1", "run") });
            let mut events = vec![];
            close(&mut tools, &[StreamKey::from("ctc_1")], &customs(custom()), "openai", Some(raw), &mut events);
            assert_eq!(events.len(), 1);
            assert!(matches!(&events[0], LLMEvent::ToolInputDelta { text, .. } if text == "\"}"));
            let input: Value = serde_json::from_str(&tools.get(&StreamKey::from("ctc_1")).unwrap().input).unwrap();
            assert_eq!(input, json!({"code": raw}));
        }
    }

    /// openai-freeform.test.ts "takes the final input when it disagrees with the streamed one".
    #[test]
    fn takes_the_final_input_when_it_disagrees() {
        let start = || {
            let mut tools = ToolStream::new("test");
            tools.start(StreamKey::from("ctc_1"), PendingTool { input: stream_start(Some(&custom()), "partial"), ..PendingTool::new("call_1", "run") });
            tools
        };
        let mut tools = start();
        let mut events = vec![];
        close(&mut tools, &[StreamKey::from("ctc_1"), StreamKey::from("missing")], &customs(custom()), "openai", Some("different"), &mut events);
        assert!(events.is_empty());
        let input: Value = serde_json::from_str(&tools.get(&StreamKey::from("ctc_1")).unwrap().input).unwrap();
        assert_eq!(input, json!({"code": "different"}));
        let mut tools = start();
        close(&mut tools, &[StreamKey::from("ctc_1")], &customs(custom()), "openai", None, &mut events);
        assert_eq!(events.iter().filter(|e| matches!(e, LLMEvent::ToolInputDelta { .. })).count(), 1);
    }

    /// openai-freeform.test.ts "keeps an item id only while the call type is unchanged".
    #[test]
    fn keeps_an_item_id_only_while_the_call_type_is_unchanged() {
        let pm = |value: Value| json!({"openai": value}).as_object().cloned().unwrap();
        let custom_call = pm(metadata("ctc_1", true));
        let function_call = pm(metadata("fc_1", false));
        assert!(keeps_item_id(Some(&custom_call), "openai", true));
        assert!(!keeps_item_id(Some(&custom_call), "openai", false));
        assert!(keeps_item_id(Some(&function_call), "openai", false));
        assert!(!keeps_item_id(Some(&function_call), "openai", true));
        assert!(keeps_item_id(None, "openai", false));
    }

    // ---- "OpenAI freeform tools with other parameters" (2.4.3) ----

    fn schema(properties: Value, required: &[&str]) -> Value {
        let mut all = json!({"code": {"type": "string"}});
        all.as_object_mut().unwrap().extend(properties.as_object().unwrap().clone());
        json!({"type": "object", "properties": all, "required": required})
    }

    fn execute_schema() -> Value {
        schema(
            json!({"timeout": {"type": "integer", "exclusiveMinimum": 0, "description": "How long to wait."}, "background": {"type": "boolean"}}),
            &["code"],
        )
    }

    fn format() -> Freeform {
        Freeform::text().with_field("code")
    }

    fn with_schema(input_schema: Value, freeform: Freeform) -> ToolDefinition {
        tool(|t| {
            t.input_schema = input_schema.as_object().cloned().unwrap();
            t.freeform = Some(freeform);
        })
    }

    fn options() -> Custom {
        resolve(&with_schema(execute_schema(), format()), &ALL).unwrap()
    }

    fn parsed(raw: &str, definition: &Custom) -> (Value, Option<String>) {
        let result = parse(Some(definition), raw);
        (serde_json::from_str(&result.input).unwrap(), result.header)
    }

    #[test]
    fn sends_an_order_free_grammar_and_a_description_built_from_the_schema() {
        let options = options();
        assert_eq!(
            options.options.as_ref().unwrap().grammar.as_deref(),
            Some(
                [
                    "start: ff_line ff_body | ff_plain",
                    r#"ff_line: "// @options:" " "* "{" " "* ff_pair (" "* "," " "* ff_pair)* " "* "}" "\n""#,
                    r#"ff_pair: "\"timeout\"" " "* ":" " "* /[1-9][0-9]*/ | "\"background\"" " "* ":" " "* ("true" | "false")"#,
                    r"ff_body: /[\s\S]+/",
                    r"ff_plain: /(?:[^\/]|\/[^\/]|\/\/[^ ]|\/\/ [^@]|\/\/ @[^o]|\/\/ @o[^p]|\/\/ @op[^t]|\/\/ @opt[^i]|\/\/ @opti[^o]|\/\/ @optio[^n]|\/\/ @option[^s]|\/\/ @options[^:])[\s\S]*|\/|\/\/|\/\/ |\/\/ @|\/\/ @o|\/\/ @op|\/\/ @opt|\/\/ @opti|\/\/ @optio|\/\/ @option|\/\/ @options/",
                ]
                .join("\n")
                .as_str()
            )
        );
        assert_eq!(
            description(&tool(|_| {}), &options),
            [
                "Run code",
                "",
                "To set the parameters below, start with a `// @options:` line holding a JSON object of them, then write `code` from the next line. Leave the line out to use the defaults.",
                "- `timeout` (integer): How long to wait.",
                "- `background` (boolean)",
                "For example:",
                r#"// @options: {"background": true}"#,
                "<code>",
            ]
            .join("\n")
        );
    }

    #[test]
    fn reads_keys_in_any_order_with_spaces_and_replays_the_line_as_written() {
        let options = options();
        let cases = [
            ("// @options: {\"timeout\":5000}\nawait build()", json!({"code": "await build()", "timeout": 5000})),
            ("// @options: { \"timeout\": 1, \"background\": true }\nx", json!({"code": "x", "timeout": 1, "background": true})),
            ("// @options:{\"background\" :false,\"timeout\":2}\r\nx", json!({"code": "x", "timeout": 2, "background": false})),
            ("await build()", json!({"code": "await build()"})),
        ];
        for (raw, input) in cases {
            let (value, header) = parsed(raw, &options);
            assert_eq!(value, input, "{raw}");
            assert_eq!(header.as_deref(), raw.starts_with("//").then(|| &raw[..raw.find('\n').unwrap()]));
            assert_eq!(to_raw(&options, &input, header.map(Value::String).as_ref()), raw);
        }
    }

    #[test]
    fn writes_a_fresh_line_when_the_input_no_longer_matches_the_saved_one() {
        let options = options();
        let header = json!(r#"// @options: { "background": true }"#);
        assert_eq!(
            to_raw(&options, &json!({"code": "x", "background": true, "timeout": 9}), Some(&header)),
            "// @options: {\"timeout\":9,\"background\":true}\nx"
        );
        assert_eq!(to_raw(&options, &json!({"code": "x", "background": true}), None), "// @options: {\"background\":true}\nx");
        assert_eq!(to_raw(&options, &json!({"code": "x"}), Some(&header)), "x");
    }

    #[test]
    fn leaves_a_line_that_is_not_a_json_object_as_raw_text() {
        let options = options();
        assert_eq!(
            parse(Some(&options), "// @options: {timeout: 1}\nx"),
            Parsed { input: "// @options: {timeout: 1}\nx".into(), header: None }
        );
        // The tool's own schema checks keys and values, as for a JSON call.
        assert_eq!(
            parsed("// @options: {\"timeout\":\"5\"}\nx", &options),
            (json!({"code": "x", "timeout": "5"}), Some(r#"// @options: {"timeout":"5"}"#.to_string()))
        );
        // A line with nothing after it is plain text, not a call with empty code.
        assert_eq!(
            parsed(r#"// @options: {"background":true}"#, &options),
            (json!({"code": r#"// @options: {"background":true}"#}), None)
        );
    }

    #[test]
    fn takes_number_string_and_enum_values() {
        let definition = resolve(
            &with_schema(
                schema(json!({"ratio": {"type": "number"}, "cwd": {"type": "string"}, "mode": {"type": "string", "enum": ["fast", "safe"]}}), &["code"]),
                format(),
            ),
            &ALL,
        )
        .unwrap();
        let grammar = definition.options.as_ref().unwrap().grammar.clone().unwrap();
        assert!(grammar.contains(r#""\"ratio\"" " "* ":" " "* /-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?/"#));
        assert!(grammar.contains(r#""\"cwd\"" " "* ":" " "* /"(?:[^"\\\x00-\x1f]|\\["\\\/bfnrt]|\\u[0-9a-fA-F]{4})*"/"#));
        assert!(grammar.contains(r#""\"mode\"" " "* ":" " "* ("\"fast\"" | "\"safe\"")"#));
        let raw = "// @options: {\"mode\": \"safe\", \"ratio\": 1.5e2, \"cwd\": \"C:\\\\src\"}\nls";
        assert_eq!(parsed(raw, &definition).0, json!({"code": "ls", "mode": "safe", "ratio": 150, "cwd": "C:\\src"}));
    }

    #[test]
    fn requires_the_line_when_a_parameter_is_required() {
        let definition = resolve(&with_schema(schema(json!({"path": {"type": "string"}}), &["code", "path"]), format()), &ALL).unwrap();
        assert_eq!(definition.options.as_ref().unwrap().grammar.as_deref().unwrap().lines().next(), Some("start: ff_line ff_body"));
        assert_eq!(parsed("// @options: {\"path\": \"a.ts\"}\nx", &definition).0, json!({"code": "x", "path": "a.ts"}));
    }

    #[test]
    fn composes_a_tools_own_grammar_as_the_body() {
        let grammar = ["start: patch LF", r#"patch: "*** " /(.+)/"#, "%import common.LF"].join("\n");
        let definition = resolve(&with_schema(execute_schema(), Freeform::lark(grammar).with_field("code")), &ALL).unwrap();
        let sent = definition.options.as_ref().unwrap().grammar.clone().unwrap();
        let lines: Vec<&str> = sent.lines().collect();
        assert_eq!(lines[0], "start: ff_line fb_start | fb_start");
        assert_eq!(&lines[lines.len() - 3..], ["fb_start: patch LF", r#"patch: "*** " /(.+)/"#, "%import common.LF"]);
    }

    #[test]
    fn parses_the_line_without_a_grammar_for_a_model_that_only_takes_text() {
        let definition = resolve(&with_schema(execute_schema(), format()), &[FreeformFormat::Text]).unwrap();
        assert_eq!(grammar(&definition), None);
        assert_eq!(definition.options.as_ref().unwrap().description, options().options.unwrap().description);
        assert_eq!(parsed("// @options: {\"background\": true}\nx", &definition).0, json!({"code": "x", "background": true}));
        // Without Lark, only a raw text body can share the wire with the line.
        assert_eq!(
            resolve(&with_schema(execute_schema(), Freeform::regex("x").with_field("code")), &[FreeformFormat::Text, FreeformFormat::Regex]),
            None
        );
    }

    #[test]
    fn stays_a_json_tool_when_a_parameter_cannot_go_on_the_line() {
        for property in [json!({"type": "object"}), json!({"type": ["string", "null"]}), json!({"enum": []})] {
            assert_eq!(resolve(&with_schema(schema(json!({"env": property}), &["code"]), format()), &ALL), None);
        }
        assert_eq!(resolve(&with_schema(execute_schema(), Freeform::text().with_field("script")), &ALL), None);
    }

    #[test]
    fn closes_a_streamed_call_with_the_parsed_input_and_its_line_in_the_metadata() {
        let options = options();
        let raw = "// @options: {\"background\": true}\nx";
        let mut tools = ToolStream::new("test");
        tools.start(
            StreamKey::Index(0),
            PendingTool {
                input: stream_start(Some(&options), raw),
                provider_metadata: Some(json!({"openai": {"itemId": "ctc_1", "custom": true}}).as_object().cloned().unwrap()),
                ..PendingTool::new("call_1", "run")
            },
        );
        let mut events = vec![];
        close(&mut tools, &[StreamKey::Index(0)], &customs(options), "openai", None, &mut events);
        assert!(matches!(&events[..], [LLMEvent::ToolInputDelta { text, .. }] if text == "\"}"));
        let closed = tools.get(&StreamKey::Index(0)).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&closed.input).unwrap(), json!({"code": "x", "background": true}));
        assert_eq!(
            closed.provider_metadata.clone().map(Value::Object),
            Some(json!({"openai": {"itemId": "ctc_1", "custom": true, "header": "// @options: {\"background\": true}"}}))
        );
    }
}
