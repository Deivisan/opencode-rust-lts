//! Ports of the protocol tests opencode 2.4.5 added or changed (packages/ai/test): thinking sent back exactly as the
//! endpoint streamed it and the invalid-reasoning classification (#68182), NewAPI word-filter rejections (#67585),
//! `contextTokens` from a final fallback iteration (#67758), API names in error texts (#68123), the
//! OpenAI-compatible baseURL rule (#68174) and native Gemini Interactions system updates (#68149).

use oc_ai::error::{classify_provider_failure, FailureClassification, ProviderFailure};
use oc_ai::protocols::{anthropic_messages as am, gemini, google_interactions as gi, openai_chat as oc};
use oc_ai::response::LLMResponse;
use oc_ai::route::auth;
use oc_ai::testing::{compile_body, decode};
use oc_ai::*;
use serde_json::{json, Value};

fn sse(values: &[Value]) -> String {
    values.iter().map(|v| format!("data: {v}\n\n")).collect()
}

fn messages(value: Value) -> Vec<Message> {
    serde_json::from_value(value).expect("messages")
}

fn first_error(request: &LLMRequest, body: &str) -> AIError {
    decode(request, body.as_bytes()).into_iter().find_map(Result::err).expect("a stream error")
}

// -------------------------------------------------------------------------------------------------------------
// anthropic-messages.test.ts: "sends thinking back with the empty signature the endpoint streamed" (#68182)
// -------------------------------------------------------------------------------------------------------------

fn glm() -> LanguageModel {
    am::route()
        .provider("custom-gateway")
        .base_url(Some("https://gateway.test/v1/".into()))
        .auth(auth::none())
        .metadata_key("custom-gateway")
        .model("glm-4.6")
        .unwrap()
}

fn streamed(start: Value, signature_deltas: &[&str]) -> String {
    let mut block = json!({"type": "thinking", "thinking": ""});
    block.as_object_mut().unwrap().extend(start.as_object().unwrap().clone());
    let mut events = vec![
        json!({"type": "message_start", "message": {"usage": {"input_tokens": 5}}}),
        json!({"type": "content_block_start", "index": 0, "content_block": block}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "Reasoning."}}),
    ];
    for signature in signature_deltas {
        events.push(json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": signature}}));
    }
    events.extend([
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 2}}),
        json!({"type": "message_stop"}),
    ]);
    sse(&events)
}

#[tokio::test]
async fn sends_thinking_back_with_the_empty_signature_the_endpoint_streamed() {
    let cases = [
        (streamed(json!({"signature": ""}), &[]), ""),
        (streamed(json!({}), &[""]), ""),
        // A trailing empty delta must not wipe the real signature before it.
        (streamed(json!({"signature": ""}), &["sig_1", ""]), "sig_1"),
    ];
    for (body, signature) in cases {
        let request = LLMRequest::new(glm()).prompt("Think.");
        let events = decode(&request, body.as_bytes()).into_iter().map(|e| e.expect("event")).collect();
        let response = LLMResponse::from_events(events).expect("a response");
        assert_eq!(
            serde_json::to_value(&response.message.content).unwrap(),
            json!([{"type": "reasoning", "text": "Reasoning.", "providerMetadata": {"custom-gateway": {"signature": signature}}}]),
            "{signature:?}"
        );
        let mut replay = LLMRequest::new(glm());
        replay.messages = vec![response.message];
        assert_eq!(
            compile_body(&replay).await.unwrap()["messages"],
            json!([{"role": "assistant", "content": [{"type": "thinking", "thinking": "Reasoning.", "signature": signature}]}])
        );
    }
    // Reasoning with no signature at all is still dropped for this endpoint.
    let mut unsigned = LLMRequest::new(glm());
    unsigned.messages = messages(json!([{"role": "assistant", "content": [{"type": "reasoning", "text": "Reasoning."}]}]));
    assert_eq!(compile_body(&unsigned).await.unwrap()["messages"], json!([]));
    // `requireSignature` drops an empty one too.
    let required = glm().with_compatibility(Compatibility { require_signature: Some(true), ..Default::default() });
    let mut request = LLMRequest::new(required);
    request.messages = messages(json!([{"role": "assistant", "content": [
        {"type": "reasoning", "text": "Reasoning.", "providerMetadata": {"custom-gateway": {"signature": ""}}}
    ]}]));
    assert_eq!(compile_body(&request).await.unwrap()["messages"], json!([]));
}

// -------------------------------------------------------------------------------------------------------------
// provider-error.test.ts
// -------------------------------------------------------------------------------------------------------------

fn classify(message: &str, status: Option<u16>, body: Option<Value>) -> AIError {
    classify_provider_failure(ProviderFailure {
        message: message.into(),
        status,
        raw_body: body.map(|b| b.to_string()),
        ..Default::default()
    })
}

/// An endpoint rejecting a thinking signature is an invalid request classified `invalid-reasoning` (#68182), which
/// is how core knows to resend without empty signatures.
#[test]
fn classifies_a_rejected_thinking_signature_as_invalid_reasoning() {
    let message = "messages.1.content.0: Invalid `signature` in `thinking` block";
    let body = json!({"type": "error", "error": {"type": "invalid_request_error", "message": message}});
    let error = classify(message, Some(400), Some(body.clone()));
    assert_eq!(error.tag(), "InvalidRequest");
    assert_eq!(error.classification(), Some(FailureClassification::InvalidReasoning));
    assert_eq!(FailureClassification::InvalidReasoning.as_str(), "invalid-reasoning");
    assert!(!error.is_retryable());
    // Mid-stream (no status) too; a throttle or a server error never.
    assert_eq!(classify(message, None, None).classification(), Some(FailureClassification::InvalidReasoning));
    assert_ne!(classify(message, Some(429), Some(body.clone())).classification(), Some(FailureClassification::InvalidReasoning));
    assert_ne!(classify(message, Some(500), Some(body)).classification(), Some(FailureClassification::InvalidReasoning));
    assert_eq!(classify("Invalid signature in thinking block", Some(400), None).classification(), Some(FailureClassification::InvalidReasoning));
}

/// "classifies NewAPI word-filter rejections reported as HTTP 500" (#67585)
#[test]
fn classifies_newapi_word_filter_rejections_reported_as_http_500() {
    let message = "Internal server error. Please try again later. (request id: 2026120116251656541766aDkhDqmh)";
    let newapi = json!({
        "error": {"message": message, "type": "api_error", "param": "", "code": "sensitive_words_detected"},
        "id": 33712, "org_id": "", "role": 1
    });
    let failure = classify(message, Some(500), Some(newapi));
    assert_eq!(failure.tag(), "ContentPolicy");
    assert!(!failure.is_retryable());
}

// -------------------------------------------------------------------------------------------------------------
// anthropic-compaction.test.ts: a server-side fallback (#67758)
// -------------------------------------------------------------------------------------------------------------

/// "streaming server-side fallback merges message_start usage with message_delta iterations": the billed totals
/// stay, and `contextTokens` is the prompt of the attempt that answered, the final `fallback_message`.
#[test]
fn a_server_side_fallback_reports_the_answering_attempts_context_tokens() {
    let model = am::route().base_url(Some("https://api.anthropic.test/v1".into())).auth(auth::none()).model("claude-opus-4-6").unwrap();
    let request = LLMRequest::new(model).prompt("hello");
    let body = sse(&[
        json!({"type": "message_start", "message": {"usage": {
            "input_tokens": 100, "cache_read_input_tokens": 90_000, "cache_creation_input_tokens": 500, "output_tokens": 0
        }}}),
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {
            "input_tokens": 150, "output_tokens": 220, "cache_read_input_tokens": 180_000, "cache_creation_input_tokens": 500,
            "iterations": [
                {"type": "message", "input_tokens": 100, "cache_read_input_tokens": 90_000, "cache_creation_input_tokens": 500, "output_tokens": 20},
                {"type": "fallback_message", "input_tokens": 50, "cache_read_input_tokens": 90_000, "cache_creation_input_tokens": 0, "output_tokens": 200}
            ]
        }}),
        json!({"type": "message_stop"}),
    ]);
    let events: Vec<LLMEvent> = decode(&request, body.as_bytes()).into_iter().map(|e| e.expect("event")).collect();
    let usage = LLMResponse::from_events(events).and_then(|r| r.usage).expect("usage");
    assert_eq!(usage.input_tokens, Some(180_650));
    assert_eq!(usage.non_cached_input_tokens, Some(150));
    assert_eq!(usage.cache_read_input_tokens, Some(180_000));
    assert_eq!(usage.cache_write_input_tokens, Some(500));
    assert_eq!(usage.output_tokens, Some(220));
    assert_eq!(usage.total_tokens, Some(180_870));
    assert_eq!(usage.context_tokens, Some(90_050));
}

// -------------------------------------------------------------------------------------------------------------
// Error texts name the API, not the route (#68123)
// -------------------------------------------------------------------------------------------------------------

/// openai-chat.test.ts "fails on malformed stream events" (here with a frame that isn't JSON), anthropic-messages.test.ts,
/// gemini.test.ts "fails invalid stream events" and api.test.ts "... fails on bad settings".
#[test]
fn error_texts_name_the_api() {
    let chat = oc::route().base_url(Some("https://api.openai.test/v1".into())).auth(auth::none()).model("gpt-4o").unwrap();
    let error = first_error(&LLMRequest::new(chat).prompt("hi"), "data: {not json}\n\n");
    assert!(error.message.contains("Invalid openai/chat-completions stream event"), "{}", error.message);

    let messages = am::route().base_url(Some("https://api.anthropic.test/v1".into())).auth(auth::none()).model("claude-sonnet-4-5").unwrap();
    let error = first_error(
        &LLMRequest::new(messages).prompt("hi"),
        &sse(&[
            json!({"type": "message_start", "message": {"usage": {"input_tokens": 5}}}),
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": 42}}),
        ]),
    );
    assert_eq!(error.tag(), "InvalidProviderOutput");
    assert_eq!(error.message, "Invalid anthropic/messages stream event");

    let generate = gemini::route().base_url(Some("https://generativelanguage.test/v1beta".into())).auth(auth::none()).model("gemini-2.5-flash").unwrap();
    let error = first_error(&LLMRequest::new(generate).prompt("hi"), "data: {not json}\n\n");
    assert_eq!(error.tag(), "InvalidProviderOutput");
    assert!(error.message.contains("Invalid google/generate-content stream event"), "{}", error.message);

    let interactions = gi::route().base_url(Some("https://generativelanguage.test/v1beta".into())).auth(auth::none()).model("gemini-3.8-flash").unwrap();
    let error = first_error(&LLMRequest::new(interactions).prompt("hi"), "data: {not json}\n\n");
    assert!(error.message.contains("Invalid google/interactions stream event"), "{}", error.message);

    let missing = oc::compatible_route().provider("deepseek").auth(auth::none()).model("deepseek-chat").unwrap_err();
    assert_eq!(missing.message, "deepseek/chat-completions needs a baseURL");

    for (route, api) in [
        ("openai-chat", "chat-completions"),
        ("openai-compatible-chat", "chat-completions"),
        ("openai-responses", "responses"),
        ("anthropic-messages", "messages"),
        ("gemini", "generate-content"),
        ("google-interactions", "interactions"),
        ("bedrock-converse", "converse"),
        ("mistral-chat", "mistral-chat"),
        ("cohere-chat", "cohere-chat"),
    ] {
        assert_eq!(oc_ai::route::api_name(route), api, "{route}");
    }
}

// -------------------------------------------------------------------------------------------------------------
// provider-package.test.ts / media-entrypoints.test.ts: "openai-compatible without a baseURL" (#68174)
// -------------------------------------------------------------------------------------------------------------

/// Settings from config may omit the required baseURL. Every kind fails before sending, so the key never reaches a
/// host it wasn't meant for.
#[test]
fn openai_compatible_models_of_every_kind_require_a_base_url() {
    const MESSAGE: &str = "OpenAI-compatible providers require a baseURL";
    for settings in [json!({"apiKey": "compatible-key"}), json!({"apiKey": "compatible-key", "baseURL": ""})] {
        let settings = settings.as_object().unwrap().clone();
        let chat = oc_ai::providers::language_model("@opencode/ai/providers/openai-compatible", "chat-model", &settings).unwrap_err();
        assert_eq!(chat.message, MESSAGE);
        assert_eq!(chat.provider, "openai-compatible");
        let image = oc_ai::providers::media::image_model("@opencode/ai/providers/openai-compatible/images", "gpt-image-2", &settings)
            .expect("an image entrypoint")
            .err()
            .expect("an error");
        assert_eq!(image.message, MESSAGE);
        let decision = oc_ai::providers::media::decision_model("@opencode/ai/providers/openai-compatible/decisions", "jev", &settings)
            .expect("a decision entrypoint")
            .err()
            .expect("an error");
        assert_eq!(decision.message, MESSAGE);
    }
    let settings = json!({"apiKey": "compatible-key", "baseURL": "https://compatible.test/v1"});
    assert!(oc_ai::providers::language_model("@opencode/ai/providers/openai-compatible", "chat-model", settings.as_object().unwrap()).is_ok());
}

// -------------------------------------------------------------------------------------------------------------
// google-interactions.test.ts "system and tool updates" (#68149), the text updates core sends
// -------------------------------------------------------------------------------------------------------------

fn interactions(system_updates: bool) -> LanguageModel {
    let model = gi::route()
        .base_url(Some("https://generativelanguage.test/v1beta".into()))
        .auth(auth::none())
        .model("gemini-4-neon")
        .unwrap();
    if !system_updates {
        return model;
    }
    model.with_compatibility(Compatibility { supports_system_updates: Some(true), ..Default::default() })
}

fn ui(text: &str) -> Value {
    json!({"type": "user_input", "content": [{"type": "text", "text": text}]})
}

fn mo(text: &str) -> Value {
    json!({"type": "model_output", "content": [{"type": "text", "text": text}]})
}

fn si(texts: &[&str]) -> Value {
    json!({"type": "system_input", "content": texts.iter().map(|t| json!({"type": "text", "text": t})).collect::<Vec<_>>()})
}

fn user(text: &str) -> Value {
    json!({"role": "user", "content": [{"type": "text", "text": text}]})
}

fn assistant(text: &str) -> Value {
    json!({"role": "assistant", "content": [{"type": "text", "text": text}]})
}

fn system(text: &str) -> Value {
    json!({"role": "system", "content": [{"type": "text", "text": text}]})
}

fn call() -> Value {
    json!({"role": "assistant", "content": [{"type": "tool-call", "id": "call_1", "name": "read", "input": {"path": "a.txt"}}]})
}

fn result() -> Value {
    json!({"role": "tool", "content": [{"type": "tool-result", "id": "call_1", "name": "read", "result": {"type": "text", "value": "contents"}}]})
}

async fn input(model: LanguageModel, system: Option<&str>, history: Value) -> Value {
    let mut request = LLMRequest::new(model);
    if let Some(system) = system {
        request = request.system(system);
    }
    request.messages = messages(history);
    let body = compile_body(&request).await.unwrap();
    if let Some(system) = system {
        assert_eq!(body["system_instruction"], json!(system));
    }
    body["input"].clone()
}

/// The input's step types after the tool loop's `function_call`, whose signature details other tests cover.
fn tail_after_call(input: &Value) -> Vec<Value> {
    let steps = input.as_array().unwrap();
    let at = steps.iter().position(|s| s["type"] == "function_call").expect("a function_call");
    steps[at + 1..].to_vec()
}

#[tokio::test]
async fn sends_a_system_update_before_the_next_user_turn_as_a_system_input() {
    let body = input(interactions(true), Some("Be helpful."), json!([user("One."), assistant("Done."), system("Reply in French."), user("Two.")])).await;
    assert_eq!(body, json!([ui("One."), mo("Done."), si(&["Reply in French."]), ui("Two.")]));
    let after = input(interactions(true), Some("Be helpful."), json!([user("One."), assistant("Done."), user("Two."), system("Reply in French.")])).await;
    assert_eq!(after, body);
}

#[tokio::test]
async fn keeps_the_wrapped_user_text_without_the_capability() {
    let body = input(interactions(false), None, json!([user("One."), assistant("Done."), system("Reply in French."), user("Two.")])).await;
    assert_eq!(body, json!([ui("One."), mo("Done."), ui("<system-update>\nReply in French.\n</system-update>"), ui("Two.")]));
}

#[tokio::test]
async fn continues_a_tool_loop_after_a_placeholder_model_step() {
    let result_step = json!({"type": "function_result", "call_id": "call_1", "name": "read", "result": "contents"});
    let history = json!([user("Read a.txt."), call(), result(), system("Reply in French.")]);
    let body = input(interactions(true), None, history.clone()).await;
    assert_eq!(body[0], ui("Read a.txt."));
    let expected = vec![result_step.clone(), mo("…"), si(&["Reply in French."]), ui("Continue.")];
    assert_eq!(tail_after_call(&body), expected);

    // A replay sends the same bytes, then the answer.
    let mut replayed = history.as_array().unwrap().clone();
    replayed.push(assistant("Fini."));
    let replay = input(interactions(true), None, Value::Array(replayed)).await;
    let mut with_answer = expected.clone();
    with_answer.push(mo("Fini."));
    assert_eq!(tail_after_call(&replay), with_answer);

    // An update between a tool call and its result goes after the result.
    let between = input(interactions(true), None, json!([user("Read a.txt."), call(), system("Reply in French."), result()])).await;
    assert_eq!(tail_after_call(&between), expected);

    // The text updates of one boundary merge into one step.
    let merged = input(
        interactions(true),
        Some("Be helpful."),
        json!([user("One."), call(), result(), system("Reply in French."), system("Be brief.")]),
    )
    .await;
    assert_eq!(tail_after_call(&merged), vec![result_step.clone(), mo("…"), si(&["Reply in French.", "Be brief."]), ui("Continue.")]);

    // A continuation that starts with a result.
    let continued = input(interactions(true), None, json!([result(), system("Reply in French.")])).await;
    assert_eq!(continued, json!([result_step, mo("…"), si(&["Reply in French."]), ui("Continue.")]));
    let next = input(interactions(true), None, json!([system("Reply in French."), user("Two.")])).await;
    assert_eq!(next, json!([si(&["Reply in French."]), ui("Two.")]));
}
