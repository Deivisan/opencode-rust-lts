"""opencode 2.4.5 session correctness (batch S2): message reads with the text streamed so far, the default model
following the newest top-level session, and a deleted or moved session settling its forms and permission requests
(an idle move applied directly)."""
import os
import time

from parity.registry import scenario
from parity.sessions import boot


def _config(port, *ids):
    """The mock provider with `ids` and no configured model."""
    return {"providers": {"mock": {
        "name": "Mock", "package": "@opencode/ai/providers/openai-compatible",
        "settings": {"baseURL": f"http://127.0.0.1:{port}/v1", "apiKey": "test"},
        "models": {i: {"name": i.upper(), "limit": {"context": 100000, "output": 4096}} for i in ids}}}}


@scenario("session245", hold_for_title=0)
def s245_live_text(ctx):
    """A message read mid-stream carries the text streamed so far in the open text part, from the list and the
    single-message route; after the turn it reads the committed text."""
    boot(ctx, [{"text": ["Hel", "lo", " there"], "stall": 4}])
    sid = ctx.create_session(title="Live")
    mark = len(ctx.server.events)
    ctx.prompt(sid, "stream", wait=False)
    ctx.wait_for("session.text.delta", start=mark, timeout=30)
    time.sleep(1.0)

    def assistant(label):
        _, page = ctx.call(label, "GET", f"/api/session/{sid}/message", record=False)
        found = [m for m in (page or {}).get("data", []) if m.get("type") == "assistant"]
        ctx.rec(label, [{"content": m.get("content"), "completed": "completed" in m.get("time", {})} for m in found])
        return found

    found = assistant("messages.mid-stream")
    if found:
        _, one = ctx.call("message.mid-stream", "GET", f"/api/session/{sid}/message/{found[0]['id']}", record=False)
        ctx.rec("message.mid-stream", ((one or {}).get("data") or {}).get("content"))
    ctx.wait_idle(sid, start=mark)
    assistant("messages.after")


@scenario("session245", hold_for_title=0)
def s245_default_model(ctx):
    """Without a configured model the default is the model of the newest unarchived top-level session that has one
    (a subagent's is skipped, an archived one is not counted); a session without a model of its own stays on the model
    its last step ran on."""
    ctx.set_script([{"text": "One."}, {"text": "Two."}, {"text": "Three."}])
    ctx.make_project(config=_config(ctx.mock.port, "m1", "m2", "m3"))
    ctx.start()

    def default(label):
        data = ctx.data(label, "GET", "/api/model/default", record=False)
        ctx.rec(label, (data or {}).get("id") if isinstance(data, dict) else data)

    # Upstream fills its catalog from asynchronously activated plugins; read the default once it settled.
    ctx.booted()
    ctx.settle("/api/model/default")
    default("default.initial")
    first = ctx.create_session("create.m2", title="On m2", model={"providerID": "mock", "id": "m2"})
    default("default.after-m2")
    ctx.create_session("create.child.m1", parentID=first, model={"providerID": "mock", "id": "m1"})
    default("default.after-child")
    plain = ctx.create_session("create.plain", title="No model")
    ctx.call("plain", "GET", f"/api/session/{plain}")
    ctx.prompt(plain, "first")
    newer = ctx.create_session("create.m3", title="On m3", model={"providerID": "mock", "id": "m3"})
    default("default.after-m3")
    ctx.prompt(plain, "second")
    ctx.call("archive", "PATCH", f"/api/session/{newer}", {"archived": True})
    default("default.after-archive")
    ctx.rec("models", [((r["body"] or {}).get("model") if isinstance(r["body"], dict) else None)
                       for r in ctx.mock.main_requests()])


@scenario("session245", hold_for_title=0)
def s245_settle_interactions(ctx):
    """Deleting a session cancels its pending forms and rejects its pending permission requests; so does moving it to
    another directory, which an idle session applies at once (no inbox handoff); a move within its own directory keeps
    them."""
    boot(ctx)
    away = os.path.join(ctx.project, "away")
    os.makedirs(away, exist_ok=True)
    field = {"key": "answer", "type": "string", "label": "Answer"}
    mark = len(ctx.server.events)
    for how in ("delete", "move", "stay"):
        sid = ctx.create_session(f"create.{how}", title=how,
                                 permissions=[{"action": "deploy", "resource": "*", "effect": "ask"}])
        ctx.call(f"form.{how}", "POST", f"/api/session/{sid}/form", {"title": "Answer first", "fields": [field]})
        ctx.call(f"permission.{how}", "POST", f"/api/session/{sid}/permission", {"action": "deploy", "resources": ["prod"]})
        if how == "delete":
            ctx.call("delete", "DELETE", f"/api/session/{sid}")
        else:
            ctx.call(f"move.{how}", "POST", f"/api/session/{sid}/move", {"directory": away if how == "move" else ctx.project})
            ctx.call(f"session.{how}", "GET", f"/api/session/{sid}")
            ctx.call(f"inbox.{how}", "GET", f"/api/session/{sid}/inbox")
        time.sleep(0.5)
        ctx.call(f"forms.{how}", "GET", f"/api/session/{sid}/form")
        ctx.call(f"permissions.{how}", "GET", f"/api/session/{sid}/permission")
    time.sleep(0.5)
    ctx.rec("settled", [{"type": e["type"], "data": e.get("data")} for e in ctx.server.events[mark:]
                        if e.get("type") in ("form.cancelled", "permission.replied")])
