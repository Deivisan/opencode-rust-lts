"""opencode 2.4.5 provider changes seen at the mock: models.dev's `recommended_api` choosing a Gemini model's route
(Interactions for Gemini 3.5 Flash, generateContent for 2.5 Flash), error texts naming the API (`google/interactions`),
thinking streamed with an empty signature replayed until the route rejects it (#68182), NewAPI word-filter
rejections as content policy, and OpenAI-compatible models without a base URL."""
from parity.loop import run_prompt
from parity.registry import scenario
from parity.wire241 import interactions


def _google(port):
    return {"providers": {"google": {"settings": {"baseURL": f"http://127.0.0.1:{port}/v1beta", "apiKey": "test"}}}}


def _interactions_answer(text):
    return [
        {"event_type": "step.start", "index": 0, "step": {"type": "model_output"}},
        {"event_type": "step.delta", "index": 0, "delta": {"type": "text", "text": text}},
        {"event_type": "step.stop", "index": 0},
        {"event_type": "interaction.completed", "interaction": {
            "id": "int-1", "status": "completed",
            "usage": {"total_input_tokens": 10, "total_output_tokens": 3, "total_tokens": 13}}},
    ]


def _generate_content_answer(text):
    return [{"candidates": [{"content": {"role": "model", "parts": [{"text": text}]}, "finishReason": "STOP"}],
             "usageMetadata": {"promptTokenCount": 10, "candidatesTokenCount": 3, "totalTokenCount": 13}}]


@scenario("providers245", hold_for_title=0)
def providers245_gemini_recommended_api(ctx):
    """The catalog's Google provider with its base URL at the mock: `gemini-3.5-flash` (models.dev
    `recommended_api: interactions`) goes to Interactions, `gemini-2.5-flash` (`generate-content`) to
    streamGenerateContent. Each answers once; the paths and bodies are recorded."""
    ctx.set_script([
        {"match": "user_input", "raw": _interactions_answer("Interactions answer.")},
        {"match": "contents", "raw": _generate_content_answer("Generate content answer.")},
    ])
    ctx.make_project(config_extra={"model": "google/gemini-3.5-flash", **_google(ctx.mock.port)})
    ctx.start()
    for model in ("gemini-3.5-flash", "gemini-2.5-flash"):
        sid = ctx.create_session(title=model, model={"providerID": "google", "id": model})
        ctx.prompt(sid, "hello")
        ctx.call(f"messages.{model}", "GET", f"/api/session/{sid}/message")
    ctx.stop()
    ctx.record_llm(full=True)


@scenario("providers245", hold_for_title=0)
def providers245_interactions_error_names_the_api(ctx):
    """A Google Interactions stream whose event isn't valid JSON: the session error names the API
    (`google/interactions`, was `google/google-interactions`)."""
    run_prompt(ctx, [{"match": "user_input", "raw": ["{not json}"]}], config_extra=interactions(ctx.mock.port))


@scenario("providers245", hold_for_title=0)
def providers245_thinking_signature(ctx):
    """An Anthropic-compatible gateway streams thinking with an empty signature. The next request replays that
    thinking with `signature: ""`; the gateway rejects it (400, invalid signature), the step is resent without the
    thinking, and the request after that leaves it out too (the route now requires signatures)."""
    def thinking(text):
        return [
            {"type": "message_start", "message": {"id": "msg", "usage": {"input_tokens": 5}}},
            {"type": "content_block_start", "index": 0,
             "content_block": {"type": "thinking", "thinking": "", "signature": ""}},
            {"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "Think"}},
            {"type": "content_block_stop", "index": 0},
            {"type": "content_block_start", "index": 1, "content_block": {"type": "text", "text": ""}},
            {"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": text}},
            {"type": "content_block_stop", "index": 1},
            {"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 2}},
            {"type": "message_stop"},
        ]
    rejected = "messages.1.content.0: Invalid `signature` in `thinking` block"
    ctx.set_script([
        {"raw": thinking("First answer.")},
        {"status": 400, "body": {"type": "error", "error": {"type": "invalid_request_error", "message": rejected}}},
        {"text": "Second answer."},
        {"text": "Third answer."},
    ])
    ctx.make_project(config={"model": "gateway/glm-4.6", "small_model": "gateway/glm-4.6", "providers": {"gateway": {
        "name": "Gateway", "package": "@opencode/ai/providers/anthropic",
        "settings": {"baseURL": f"http://127.0.0.1:{ctx.mock.port}/v1", "apiKey": "test"},
        "models": {"glm-4.6": {"name": "GLM", "limit": {"context": 100000, "output": 4096}}}}}})
    ctx.start()
    sid = ctx.create_session()
    for text in ("First", "Second", "Third"):
        ctx.prompt(sid, text)
    ctx.call("messages", "GET", f"/api/session/{sid}/message")
    ctx.stop()
    ctx.record_llm()


@scenario("providers245")
def providers245_sensitive_words(ctx):
    """A NewAPI gateway's word filter rejects the prompt as HTTP 500 with `sensitive_words_detected`: a content
    policy error, not a retried server error."""
    run_prompt(ctx, [{"status": 500, "body": {"error": {
        "message": "sensitive words detected", "type": "new_api_error", "code": "sensitive_words_detected"}}}],
        config_extra={"providers": {"mock": {
            "name": "Mock", "package": "@opencode/ai/providers/openai-compatible",
            "settings": {"baseURL": f"http://127.0.0.1:{ctx.mock.port}/v1", "apiKey": "test"},
            "models": {"m1": {"name": "Mock One", "limit": {"context": 100000, "output": 4096}}}}}})


@scenario("providers245")
def providers245_compatible_needs_a_base_url(ctx):
    """An OpenAI-compatible provider with no base URL: the step fails before any request, saying the model needs
    one."""
    run_prompt(ctx, [], config_extra={"model": "nobase/m1", "providers": {"nobase": {
        "name": "No Base", "package": "@opencode/ai/providers/openai-compatible", "settings": {"apiKey": "test"},
        "models": {"m1": {"name": "No Base One", "limit": {"context": 100000, "output": 4096}}}}}})
