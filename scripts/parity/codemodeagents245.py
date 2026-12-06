"""opencode 2.4.5 `codemode_agents` (opt-in only, by `experimental.codemode_agents` or `OPENCODE_FLAGS`): Code Mode
scripts get `agent()`, `agent.start()` and `llm()`. An `agent()` child is a session marked `metadata.codemodeAgent`
that answers a schema through `structured_output` (each correction naming what was wrong) and is closed when it ends;
a worker's asks run in call order and a closed worker refuses prompts with a 409; `llm()` is one call with only the
forced `respond` tool and no history, asked again with what was wrong; and the script's end closes its workers and
stops the agents it never waited for.

The parent's and the children's requests race each other, so each session's requests are recorded on their own, in
order. Every main-session turn is matched by text, so a child can never take one."""
import json

from parity.codemode230 import execute
from parity.registry import scenario

FLAG = {"experimental": {"codemode_agents": True}, "permission": {"subagent": "allow"}}

# The main session's last turn, answered once the script returned (its output carries the marker).
DONE = {"match": "SCRIPT-DONE", "text": "Done."}


def run(ctx, code, turns, call="call_script"):
    ctx.set_script([DONE, {"match": "run the script", "tools": [execute(code, call)]}, *turns])
    ctx.make_project(config_extra=FLAG)
    ctx.start()
    sid = ctx.create_session()
    ctx.prompt(sid, "run the script", timeout=120)
    messages = ctx.data("messages", "GET", f"/api/session/{sid}/message", record=False)
    ctx.rec("execute", [part.get("state", {}).get("content") for m in messages if m.get("type") == "assistant"
                        for part in m.get("content", []) if part.get("type") == "tool" and part.get("id") == call])
    return sid


def children(ctx, sid):
    ids = []
    for e in ctx.events():
        d = e.get("data") or {}
        if e.get("type") == "session.created" and d.get("parentID") == sid:
            ids.append(d["sessionID"])
    return ids


def requests_of(ctx, sid):
    """A session's requests, in order: the conversation, the tool names and `structured_output`'s schema."""
    out = []
    for r in ctx.mock.main_requests():
        headers = {k.lower(): v for k, v in r["headers"].items()}
        if headers.get("x-opencode-session-id") != sid:
            continue
        body = r["body"]
        tools = body.get("tools", []) or []
        out.append({
            "messages": [m for m in body.get("messages", []) if m.get("role") != "system"],
            "tools": sorted(t.get("function", {}).get("name", "?") for t in tools),
            "structured_output": [t["function"].get("parameters") for t in tools
                                  if t.get("function", {}).get("name") == "structured_output"],
            "tool_choice": body.get("tool_choice"),
        })
    return out


def record_child(ctx, label, child):
    session = ctx.data(f"{label}.session", "GET", f"/api/session/{child}", record=False)
    ctx.rec(f"{label}.marker", (session or {}).get("metadata", {}).get("codemodeAgent"))
    ctx.rec(f"{label}.title", (session or {}).get("title"))
    messages = ctx.data(f"{label}.messages", "GET", f"/api/session/{child}/message", record=False)
    ctx.rec(f"{label}.messages", [
        {"type": m.get("type"), "text": m.get("text"),
         "tools": [{"name": p.get("name"), "status": p.get("state", {}).get("status"),
                    "input": p.get("state", {}).get("input"), "error": p.get("state", {}).get("error")}
                   for p in m.get("content", []) or [] if p.get("type") == "tool"]}
        for m in messages or []])
    ctx.rec(f"{label}.requests", requests_of(ctx, child))


SHAPE = "\n".join([
    "const out = [typeof agent, typeof agent.start, typeof llm, typeof agents, agent.length, agent.start.length,",
    "  llm.length, Object.keys(agent)]",
    "for (const f of [() => agent(\"\"), () => agent(\"x\", { shema: {} }), () => agent(\"x\", { retries: 1.5 }),",
    "  () => agent.start({ label: 3 }), () => llm(\"x\", { retries: 4, system: 1 }), () => agent(\"x\", { schema: 5 }),",
    "  () => agent(\"x\", { schema: { type: \"object\", if: {} } }), () => agent(\"x\", null)]) {",
    "  try { await f(); out.push(\"ok\") } catch (e) { out.push(e.name + \": \" + e.message) }",
    "}",
    "return JSON.stringify([\"SCRIPT-DONE\", out])",
])


@scenario("cma245")
def cma245_shape(ctx):
    """the globals' shape (types, lengths, `agent.start` as `agent`'s only key) and the argument errors a script
    catches: an empty prompt, an excess option, non-integer and out-of-range retries, wrong option types, a schema
    that isn't an object, one this runtime can't validate against, and `null` options."""
    sid = run(ctx, SHAPE, [])
    ctx.rec("children", len(children(ctx, sid)))


SCHEMA = "\n".join([
    "const r = await agent(\"TASK-A: count the notes\", {",
    "  schema: { type: \"object\", properties: { n: { type: \"number\" } }, required: [\"n\"] }, label: \"Counter\" })",
    "return JSON.stringify([\"SCRIPT-DONE\", r])",
])


@scenario("cma245")
def cma245_agent_schema(ctx):
    """agent() with a schema: the child is shown its schema as `structured_output`'s input, its first answer misses
    it and the correction names the problem, the second is the result and ends its turn; the child is then marked
    closed and refuses a prompt with a 409."""
    sid = run(ctx, SCHEMA, [
        {"match": "TASK-A: count the notes", "tools": [{"name": "structured_output", "id": "so1", "args": {"n": "x"}}]},
        {"match": "does not match the required schema", "tools": [{"name": "structured_output", "id": "so2", "args": {"n": 5}}]},
    ])
    kids = children(ctx, sid)
    ctx.rec("children", len(kids))
    if kids:
        record_child(ctx, "child", kids[0])
        ctx.call("child.prompt", "POST", f"/api/session/{kids[0]}/prompt", {"text": "more"})


WORKER = "\n".join([
    "const w = await agent.start({ label: \"Helper\" })",
    "const keys = Object.keys(w)",
    "const [a, b] = await Promise.all([w.ask(\"ASK-1: first\"), w.ask(\"ASK-2: second\", { schema: { type: \"string\" } })])",
    "const jobs = await w.jobs()",
    "await w.close()",
    "const errors = []",
    "for (const f of [() => w.ask(\"again\"), () => w.jobs(), () => w.stop()]) {",
    "  try { await f(); errors.push(\"ok\") } catch (e) { errors.push(e.message.replace(w.id, \"<id>\")) }",
    "}",
    "await w.close()",
    "return JSON.stringify([\"SCRIPT-DONE\", keys, a, b, jobs, errors])",
])


@scenario("cma245")
def cma245_worker(ctx):
    """a worker: two asks answered in call order (the second with a wrapped string schema), `jobs()`, `close()`, and
    a closed handle refusing `ask`, `jobs` and `stop` while a second `close()` is fine; the worker stays readable,
    marked closed."""
    sid = run(ctx, WORKER, [
        {"match": "ASK-1: first", "text": "First answer."},
        {"match": "ASK-2: second", "tools": [{"name": "structured_output", "id": "so3", "args": {"value": "second"}}]},
    ])
    kids = children(ctx, sid)
    ctx.rec("children", len(kids))
    if kids:
        record_child(ctx, "worker", kids[0])
        ctx.call("worker.prompt", "POST", f"/api/session/{kids[0]}/prompt", {"text": "more"})


LLM = "\n".join([
    "const r = await llm(\"CLASSIFY: the weather is fine\", {",
    "  schema: { type: \"object\", properties: { k: { type: \"string\" } }, required: [\"k\"] }, system: \"Be brief.\" })",
    "const plain = await llm(\"SUMMARIZE: one line\")",
    "return JSON.stringify([\"SCRIPT-DONE\", r, plain])",
])


@scenario("cma245")
def cma245_llm(ctx):
    """llm(): one request with only the forced `respond` tool, the system text and the prompt (no history or
    instructions); an answer that misses the schema is asked again with what was wrong; a call without a schema
    returns the text."""
    sid = run(ctx, LLM, [
        {"match": "CLASSIFY: the weather", "tools": [{"name": "respond", "id": "r1", "args": {"k": 1}}]},
        {"match": "Your previous answer did not match", "tools": [{"name": "respond", "id": "r2", "args": {"k": "ok"}}]},
        {"match": "SUMMARIZE: one line", "text": "A short summary."},
    ])
    calls = []
    for r in ctx.mock.main_requests():
        body = r["body"]
        text = json.dumps(body)
        if "CLASSIFY" not in text and "SUMMARIZE" not in text or "run the script" in text:
            continue
        calls.append({"messages": body.get("messages"), "tools": body.get("tools"),
                      "tool_choice": body.get("tool_choice"), "sessionMatches": r["headers"].get("x-opencode-session-id") == sid})
    ctx.rec("llm.requests", calls)


END = "\n".join([
    "agent(\"NEVER-A: not awaited\")",
    "llm(\"NEVER-L: not awaited\")",
    "return JSON.stringify([\"SCRIPT-DONE\", \"left\"])",
])


@scenario("cma245")
def cma245_script_end(ctx):
    """calls the script never awaits before it returns start nothing: no child session and no request."""
    sid = run(ctx, END, [])
    ctx.rec("children", len(children(ctx, sid)))
    ctx.rec("asked", sorted({m for r in ctx.mock.main_requests() for m in ("NEVER-A", "NEVER-L")
                             if m in json.dumps(r["body"]) and "run the script" not in json.dumps(r["body"])}))


RUNNING = "\n".join([
    "const w = await agent.start({ label: \"W\" })",
    "const v = await agent.start({ label: \"V\" })",
    "w.ask(\"HANG-W: wait forever\")",
    "agent(\"HANG-A: wait forever\", { label: \"A\" })",
    "await v.ask(\"AFTER-HANG: answer late\")",
    "return JSON.stringify([\"SCRIPT-DONE\", \"left\"])",
])


@scenario("cma245", timeout=240)
def cma245_script_end_running(ctx):
    """the script returns while a worker's ask and an agent() call still wait on the model: both workers are closed
    and the agent stopped with the script, all marked closed and idle (the late answer gives the hanging calls time
    to reach the model)."""
    sid = run(ctx, RUNNING, [
        {"match": "HANG-W: wait forever", "hang": True},
        {"match": "HANG-A: wait forever", "hang": True},
        {"match": "AFTER-HANG: answer late", "delay": 3, "text": "Late."},
    ])
    kids = children(ctx, sid)
    ctx.rec("children", len(kids))
    rows = []
    for kid in kids:
        session = ctx.data("child.session", "GET", f"/api/session/{kid}", record=False) or {}
        marker = dict(session.get("metadata", {}).get("codemodeAgent") or {})
        marker.pop("childID", None)
        rows.append({"title": session.get("title"), "marker": marker})
    ctx.rec("children.rows", sorted(rows, key=json.dumps))
    # Which calls reached a model before the script's end stopped them.
    asked = set()
    for r in ctx.mock.main_requests():
        headers = {k.lower(): v for k, v in r["headers"].items()}
        if headers.get("x-opencode-session-id") == sid:
            continue
        text = json.dumps(r["body"])
        asked.update(m for m in ("HANG-W", "HANG-A", "AFTER-HANG") if m in text)
    ctx.rec("asked", sorted(asked))
