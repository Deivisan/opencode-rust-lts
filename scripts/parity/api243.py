"""2.4.3 API changes a release build shows: the OpenAPI document's 195 operations, the flag route,
skill files, `server.connected`'s stream ID, the default `skill *@sha256:*` rule, the built-in plugin ids, routes that
bring an archived session back, and the browser stream tunnel route with no tickets (`browser_stream_tunnel` off)."""
import http.client
import json
import os
import urllib.parse

from parity.registry import scenario

METHODS = ("get", "put", "post", "delete", "patch")


@scenario("api243")
def api243_openapi(ctx):
    """/openapi.json: the operation count and every operation id with its method and path. (A binary builds its
    document at runtime and names and deduplicates some schemas differently from the published one ocd serves, so the
    schema list is not compared.)"""
    ctx.set_script([])
    ctx.make_project()
    ctx.start()
    status, _, doc = ctx.server.request("GET", "/openapi.json")
    ops = sorted(f"{m.upper()} {p} {o['operationId']}" for p, item in doc["paths"].items()
                 for m, o in item.items() if m in METHODS)
    ctx.rec("openapi", {"status": status, "operations": len(ops)})
    ctx.rec("openapi.operations", ops)


@scenario("api243")
def api243_flag_route(ctx):
    """GET /api/experimental/flag reports the ConfigFlag.ui flags: full_codemode off by default in a release build,
    on where the location's config turns it on; the four new flags are config keys."""
    ctx.set_script([])
    ctx.make_project(config_extra={"experimental": {"codemode_agents": True, "mcp_skills": False,
                                                    "compaction_jobs": True, "browser_stream_tunnel": False}})
    ctx.start()
    ctx.booted()
    ctx.call("flag", "GET", "/api/experimental/flag")
    ctx.call("config.experimental", "GET", "/api/config")
    on = os.path.join(ctx.project, "on")
    os.makedirs(on, exist_ok=True)
    with open(os.path.join(on, "opencode.json"), "w") as f:
        json.dump({"experimental": {"full_codemode": True}}, f)
    ctx.call("flag.on", "GET", "/api/experimental/flag", headers={"x-opencode-directory": on})


@scenario("api243")
def api243_skill_file(ctx):
    """GET /api/experimental/skill/{id}/file/*: SKILL.md bodies, dot segments, unsafe and missing paths, an unknown
    skill, a path that does not decode."""
    ctx.set_script([])
    ctx.make_project(files={".opencode/skill/demo/SKILL.md": "---\nname: demo\ndescription: A demo.\n---\n\n# Demo\n\nBody.\n",
                            ".opencode/skill/demo/notes.md": "notes"})
    ctx.start()
    ctx.booted()
    ctx.settle("/api/skill")
    base = "/api/experimental/skill"
    for label, path in [
        ("opencode", f"{base}/opencode/file/SKILL.md"),
        ("demo", f"{base}/demo/file/SKILL.md"),
        ("demo.file-on-disk", f"{base}/demo/file/notes.md"),
        ("dot-segments", f"{base}/opencode/file/a/../SKILL.md"),
        ("missing", f"{base}/opencode/file/x.md"),
        ("empty", f"{base}/opencode/file/"),
        ("bare", f"{base}/opencode/file"),
        ("trailing-slash", f"{base}/opencode/file/SKILL.md/"),
        ("unsafe", f"{base}/nope/file/..%2Fx"),
        ("unknown-skill", f"{base}/nope/file/SKILL.md"),
        ("bad-escape", f"{base}/opencode/file/%E0%A4%A"),
    ]:
        ctx.call(f"skill.file.{label}", "GET", path)


def raw(ctx, label, path, headers):
    """A request through http.client, which keeps `Connection: Upgrade` (urllib replaces it with `close`)."""
    url = urllib.parse.urlparse(ctx.server.url)
    conn = http.client.HTTPConnection(url.hostname, url.port, timeout=30)
    try:
        conn.request("GET", path, headers=headers)
        resp = conn.getresponse()
        body = resp.read().decode("utf-8", "replace")
        ctx.rec(label, {"status": resp.status, "content-type": (resp.getheader("content-type") or "").split(";")[0],
                        "body": body})
    finally:
        conn.close()


@scenario("api243")
def api243_browser_tunnel(ctx):
    """GET /api/experimental/browser/tunnel without `browser_stream_tunnel`: an upgrade carrying a ticket header skips
    the credential check and is refused (no ticket exists), a plain request is a 400, a disallowed origin, a ticket in
    the query or no ticket a 403."""
    ctx.set_script([])
    ctx.make_project()
    ctx.start()
    path = "/api/experimental/browser/tunnel"
    upgrade = {"Upgrade": "websocket", "Connection": "Upgrade", "Sec-WebSocket-Version": "13",
               "Sec-WebSocket-Key": "dGhlIHNhbXBsZSBub25jZQ=="}
    ticket = {"x-opencode-browser-ticket": "t", "x-opencode-browser-session": "ses_1",
              "x-opencode-browser-connection": "c1", "x-opencode-browser-protocol": "1"}
    auth = {"Authorization": ctx.server.auth}
    for label, p, headers in [
        ("plain", path, {}),
        ("upgrade", path, upgrade),
        ("upgrade.ticket", path, {**upgrade, **ticket}),
        ("upgrade.ticket.query", f"{path}?x=1", {**upgrade, **ticket}),
        ("upgrade.ticket.trailing-slash", f"{path}/", {**upgrade, **ticket}),
        ("auth.plain", path, auth),
        ("auth.ticket.no-upgrade", path, {**auth, **ticket}),
        ("auth.upgrade", path, {**auth, **upgrade}),
        ("auth.upgrade.ticket-in-query", f"{path}?ticket=t", {**auth, **upgrade, **ticket}),
        ("auth.origin", path, {**auth, "Origin": "https://evil.example"}),
    ]:
        raw(ctx, f"tunnel.{label}", p, headers)


@scenario("api243")
def api243_connected_and_defaults(ctx):
    """server.connected carries the stream's ID; every agent asks before a versioned skill; plugin.list names the
    2.4.3 built-ins (opencode.tool.cd, opencode.tool.codemode-agents, opencode.mcp.skill)."""
    ctx.set_script([])
    ctx.make_project()
    ctx.start()
    ctx.booted()
    connected = [e for e in ctx.server.events if e.get("type") == "server.connected"]
    ctx.rec("server.connected", connected[:1])
    agents = ctx.data("agents", "GET", "/api/agent", record=False)
    ctx.rec("agent.permissions", {a["id"]: a["permissions"] for a in agents})
    plugins = ctx.data("plugins", "GET", "/api/plugin", record=False)
    ctx.rec("plugin.ids", [p["id"] for p in plugins])


@scenario("api243")
def api243_unarchive(ctx):
    """a person's prompt, command and skill bring an archived session back; synthetic input leaves it archived."""
    ctx.set_script([])
    ctx.make_project()
    ctx.start()
    sid = ctx.create_session()

    def archived(label):
        info = ctx.data(label, "GET", f"/api/session/{sid}", record=False)
        ctx.rec(label, {"archived": isinstance(info.get("time", {}).get("archived"), (int, float))})

    def archive():
        ctx.call("archive", "PATCH", f"/api/session/{sid}", {"archived": True})

    archive()
    ctx.call("synthetic", "POST", f"/api/session/{sid}/synthetic", {"text": "background notice", "resume": False})
    archived("after.synthetic")
    ctx.call("prompt", "POST", f"/api/session/{sid}/prompt", {"text": "hello", "resume": False})
    archived("after.prompt")
    archive()
    ctx.call("skill", "POST", f"/api/experimental/session/{sid}/skill", {"id": "opencode", "resume": False})
    archived("after.skill")
    archive()
    ctx.call("command.unknown", "POST", f"/api/session/{sid}/command", {"name": "nope", "text": ""})
    archived("after.command.unknown")
    ctx.call("command", "POST", f"/api/session/{sid}/command", {"name": "init", "text": "", "delivery": "queue"})
    archived("after.command")
