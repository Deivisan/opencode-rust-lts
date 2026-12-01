"""opencode 2.4.3 provider changes seen at the mock: a plugin tool whose raw body is one field among others (freeform
`field`, the `// @options:` line), the system prompts picked by model ID (the GPT-6.2 prompt, no Kimi prompt, the
Meta prompt appended), and the models.dev catalog v4 model types listed by type."""
import hashlib
import json
import os
import time

from parity.freeform230 import finish, record_requests, responses_config
from parity.plugins import BUN, plugin_files
from parity.registry import scenario

LINE = '// @options: { "background": true, "timeout": 5 }'


@scenario("providers243")
def providers243_freeform_options(ctx):
    """A plugin tool declared `freeform: {type: "text", field: "script"}` beside `timeout` and `background`: on a model
    that takes text and Lark it goes out as a custom tool with the line's grammar and a description of the line; the
    mock calls it with a `// @options:` line (streamed in pieces), the call runs with the parsed input, the stored part
    keeps the line as `header`, and the next request replays the call exactly as written. A line that isn't a JSON
    object fails as malformed input. On a text-only model the tool goes out without a grammar."""
    ctx.env_extra["OCD_BUN_PATH"] = BUN
    raw = f"{LINE}\nprint('hi')"
    ctx.set_script([
        {"tools": [{"custom": True, "name": "run_script", "input": raw, "id": "call_opts",
                    "chunks": [raw[:20], raw[20:len(LINE) + 1], raw[len(LINE) + 1:]]}]},
        {"tools": [{"custom": True, "name": "run_script", "input": "// @options: {background: true}\nx",
                    "id": "call_bad"}]},
        {"text": "Done."},
        {"text": "Text only."},
    ])
    cfg = responses_config(ctx, {"freeform": ["text", "lark"]})
    cfg["providers"]["mockff"]["models"]["gpt-5.4-text"] = {
        "name": "GPT Text", "limit": {"context": 200000, "output": 8192}, "capabilities": {"freeform": ["text"]}}
    cfg["plugins"] = ["./plugins/freeform-options-plugin"]
    ctx.make_project(files=plugin_files("freeform-options-plugin"), config=cfg)
    ctx.start()
    sid = ctx.create_session(title="Options")
    ctx.prompt(sid, "run it")
    text = ctx.create_session(title="Text", model={"providerID": "mockff", "id": "gpt-5.4-text"})
    ctx.prompt(text, "hello")
    finish(ctx, sid)
    ctx.stop()
    record_requests(ctx)


def system_text(body):
    if not isinstance(body, dict):
        return None
    if isinstance(body.get("instructions"), str):
        return body["instructions"]
    parts = [m.get("content") for m in body.get("messages", []) if m.get("role") == "system"]
    return parts[0] if parts and isinstance(parts[0], str) else json.dumps(parts)


@scenario("providers243", hold_for_title=0)
def providers243_prompts(ctx):
    """The base system prompt by model ID: `gpt-6.2-sol`, `openai-gpt-62-sol` and `gpt-latest` take the GPT-6.2
    prompt, `gpt-6.1-sol` the GPT prompt, `kimi-k2` the default one (2.4.3 dropped the Kimi prompt), and a `muse-`
    model the default one with the Meta prompt appended. Each request's first system part: its start, end, length
    and digest."""
    ids = ["gpt-6.2-sol", "openai-gpt-62-sol", "gpt-latest", "gpt-6.1-sol", "kimi-k2", "muse-spark-1.1"]
    ctx.set_script([{"text": "OK."} for _ in ids])
    models = {i: {"name": i, "limit": {"context": 200000, "output": 8192}} for i in ids}
    ctx.make_project(config={"model": f"mockp/{ids[0]}", "providers": {"mockp": {
        "name": "Mock Prompts", "package": "@opencode/ai/providers/openai-compatible",
        "settings": {"baseURL": f"http://127.0.0.1:{ctx.mock.port}/v1", "apiKey": "test"},
        "models": models}}})
    ctx.start()
    for i in ids:
        sid = ctx.create_session(title=i, model={"providerID": "mockp", "id": i})
        ctx.prompt(sid, "hello")
    ctx.stop()
    out = []
    for r in ctx.mock.main_requests():
        text = system_text(r["body"]) or ""
        # The base prompt and the model-family prompt end where the model's identity starts; the rest (instructions,
        # skills, tool guidance) is recorded as sections, so a change elsewhere shows on its own line.
        base, _, rest = text.partition("# Your Model")
        out.append({"model": (r["body"] or {}).get("model"), "base.chars": len(base), "base.start": base[:120],
                    "base.end": base[-200:], "base.sha": hashlib.sha256(base.encode()).hexdigest()[:16],
                    "rest": [f"{len(p)}:{hashlib.sha256(p.encode()).hexdigest()[:12]}:{p[:60]}"
                             for p in ("# Your Model" + rest).split("\n\n")] if rest else []})
    ctx.rec("system", out)


@scenario("providers243", hold_for_title=0, timeout=120)
def providers243_model_types(ctx):
    """The bundled 2.4.3 models.dev catalog (v4) keeps embedding, transcription and realtime models: each listed only
    by its type (`/api/model?types=…`), with its package and URL, and none of them among the chat models."""
    ctx.set_script([])
    ctx.make_project()
    ctx.start()
    ctx.booted()

    def models(query=""):
        deadline = time.time() + 20
        while True:
            _, _, data = ctx.server.request("GET", f"/api/model{query}", headers={"x-opencode-directory": ctx.project})
            rows = [m for m in (data or {}).get("data", []) if m.get("providerID") in ("openai", "opencode", "mistral")]
            if rows or time.time() > deadline:
                return sorted(rows, key=lambda m: (m["providerID"], m["id"]))
            time.sleep(0.25)

    chat = models()
    ctx.rec("chat.non_chat", [m["id"] for m in chat if m.get("type") not in (None, "chat")])
    for kind in ("embedding", "transcription", "realtime"):
        rows = models(f"?types={kind}")
        ctx.rec(f"types.{kind}", [{k: m.get(k) for k in ("providerID", "id", "type", "package", "settings", "cost",
                                                          "capabilities")} for m in rows])
