"""opencode 2.4.5 tools, policy and push (batch S3): shell output that keeps both ends, the `experimental.tool.auto`
and `experimental.permission.save` policy actions, `POST /api/shell` cwd resolution and its 503, and phone
registration with any https callback URL.

No scenario lets either binary send a notification: the phone is registered where no turn runs. (Both run behind
the harness's dead proxy too.)"""
import re

from parity.registry import scenario

RACY = ("shell.exited", "session.usage.updated", "session.tool.progress")
SAVED = re.compile(r"full output saved to [^\]]+\]")


def _tool_results(ctx, sid):
    """The text each tool part of the session holds, with the saved output's path left out."""
    _, page = ctx.call("messages", "GET", f"/api/session/{sid}/message", record=False)
    out = []
    for message in (page or {}).get("data", []):
        for part in message.get("content") or []:
            if part.get("type") != "tool":
                continue
            state = part.get("state") or {}
            texts = [c.get("text") for c in state.get("content") or [] if c.get("type") == "text"]
            error = (state.get("error") or {}).get("message") if isinstance(state.get("error"), dict) else state.get("error")
            out.append({"status": state.get("status"), "texts": [SAVED.sub("full output saved to <file>]", t or "") for t in texts],
                        "error": error})
    return out


@scenario("tools245", hold_for_title=0)
def t245_shell_output_keeps_both_ends(ctx):
    """A command printing more lines than the limit keeps its first and last lines with a note naming the cut part and
    its size; an empty result reads `(no output, exit code N)` to the model; a single long line keeps both ends."""
    ctx.set_script([
        {"tools": [{"name": "shell", "id": "call_0", "args": {"command": "seq 1 3000"}}]},
        {"tools": [{"name": "shell", "id": "call_1", "args": {"command": "true"}}]},
        {"tools": [{"name": "shell", "id": "call_2", "args": {"command": "exit 3"}}]},
        {"tools": [{"name": "shell", "id": "call_3", "args": {"command": "head -c 120000 /dev/zero | tr '\\0' x"}}]},
        {"text": "Done."},
    ])
    ctx.make_project(config_extra={"shell": "/bin/bash", "permission": {"*": "allow"}})
    ctx.start()
    sid = ctx.create_session()
    mark = len(ctx.server.events)
    ctx.prompt(sid, "run them", wait=False)
    ctx.wait_idle(sid, start=mark)
    ctx.rec("results", _tool_results(ctx, sid))
    llm = []
    for request in ctx.mock.main_requests():
        for message in (request.get("body") or {}).get("messages") or []:
            if message.get("role") == "tool":
                content = message.get("content")
                llm.append(SAVED.sub("full output saved to <file>]", content) if isinstance(content, str) else content)
    ctx.rec("llm.tool-results", llm)


@scenario("tools245", hold_for_title=0)
def t245_policy_actions(ctx):
    """`experimental.tool.auto` denied: an allowed call asks every time, with `metadata.required` and no saving;
    `experimental.permission.save` denied: an "Allow always" saves nothing; `tool.use` denied: refused with the
    policy's message."""
    ctx.set_script([
        {"tools": [{"name": "shell", "id": "call_0", "args": {"command": "echo auto"}}]},
        {"tools": [{"name": "shell", "id": "call_1", "args": {"command": "echo saved"}}]},
        {"tools": [{"name": "shell", "id": "call_2", "args": {"command": "echo saved"}}]},
        {"tools": [{"name": "shell", "id": "call_3", "args": {"command": "rm -rf build"}}]},
        {"text": "Done."},
    ])
    ctx.make_project(config_extra={
        "shell": "/bin/bash",
        "permission": {"*": "allow", "shell": {"*": "allow", "echo saved*": "ask"}},
        "policies": [
            {"action": "experimental.tool.auto", "resource": "shell:echo auto*", "effect": "deny"},
            {"action": "experimental.permission.save", "resource": "shell:echo saved*", "effect": "deny"},
            {"action": "tool.use", "resource": "shell:rm *", "effect": "deny"},
        ],
    })
    ctx.start()
    sid = ctx.create_session()
    mark = len(ctx.server.events)
    ctx.prompt(sid, "run them", wait=False)
    answered = set()
    asked = []
    while True:
        ev = ctx.wait_for("permission.asked", start=mark, timeout=15, pred=lambda e: e["data"]["id"] not in answered)
        if ev is None:
            break
        data = ev["data"]
        answered.add(data["id"])
        asked.append({k: data.get(k) for k in ("action", "resources", "save", "metadata", "message")})
        ctx.call("permission.reply", "POST", f"/api/session/{sid}/permission/{data['id']}/reply", {"decision": "always"})
    ctx.rec("asked", asked)
    ctx.wait_idle(sid, start=mark)
    ctx.call("permission.saved", "GET", "/api/permission/saved")
    ctx.rec("results", _tool_results(ctx, sid))


@scenario("tools245", hold_for_title=0)
def t245_api_shell_cwd(ctx):
    """`POST /api/shell` resolves a relative cwd against the location; a cwd it can't start in is a 503 for the shell
    service (with `machines` off, `nope:/tmp` is a folder of the location that does not exist)."""
    ctx.make_project(files={"sub/a.txt": "a\n"})
    ctx.start()
    ctx.booted()
    status, body = ctx.call("shell.relative", "POST", "/api/shell", {"command": "true", "cwd": "sub"}, record=False)
    data = (body or {}).get("data") or {}
    ctx.rec("shell.relative", {"status": status, "cwd": data.get("cwd"), "command": data.get("command")})
    for label, cwd in (("machine-shaped", "nope:/tmp"), ("missing", "gone/away")):
        status, body = ctx.call(f"shell.{label}", "POST", "/api/shell", {"command": "true", "cwd": cwd}, record=False)
        body = body if isinstance(body, dict) else {}
        ctx.rec(f"shell.{label}", {"status": status, "tag": body.get("_tag"), "service": body.get("service")})


@scenario("tools245", hold_for_title=0)
def t245_push_register(ctx):
    """A phone registers with any https callback URL (another host, a port, a query); http, credentials and a URL
    without a scheme are 400s with 2.4.5's message."""
    ctx.make_project()
    ctx.start()
    base = "/api/experimental/push/device/12345678-1234-1234-1234-123456789abc"
    key = "BGsX0fLhLEJH+Lzm5WOkQPJ3A32BLeszoPShOUXYmMKWT+NC4v4af5uO5+tKfA+eFivOM1drMV7Oy7ZAaDe/UfU="

    def register(callback):
        return {"callbackURL": callback, "expiresAt": 4102444800000, "publicKey": key, "platform": "android",
                "name": "Pixel"}

    for label, url in (("other-host", "https://relay.example.com/v2/notify/x"),
                       ("query-and-port", "https://other.example.com:443?device=x"),
                       ("any-path", "https://relay.example.com/anything")):
        status, body = ctx.call(f"accepted.{label}", "PUT", base, register(url), record=False)
        ctx.rec(f"accepted.{label}", {"status": status, "keys": sorted((body or {}).get("data", {}).keys())
                                      if isinstance((body or {}).get("data"), dict) else None})
    for label, url in (("http", "http://relay.example.com/v2/notify/x"),
                       ("credentials", "https://user:pass@relay.example.com/v2/notify/x"),
                       ("user-only", "https://user@relay.example.com/v2/notify/x"),
                       ("no-scheme", "relay.example.com/v2/notify/x")):
        ctx.call(f"refused.{label}", "PUT", base, register(url))
    ctx.call("devices", "GET", "/api/experimental/push")
