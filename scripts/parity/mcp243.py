"""2.4.3's MCP changes (#66636, #66588, #66931): a config that can't be used is `failed` with the reason and offers no
sign-in (an empty `redirect_uri` counts as unset); an MCP prompt's missing required argument fails with a usage line,
optional ones left out are not sent, embedded text resources are kept and a failed prompt names itself; an `auto` probe
answered with a 5xx tries the legacy handshake; a legacy server's 404 carrying JSON-RPC method-not-found keeps its
session; a request the server refuses for authorization ends the connection in `needs_auth`.

The stdio server is `fake_mcp.py --prompts`; the HTTP one is a legacy Streamable HTTP fake defined here."""
import json
import os
import sys
import threading
import time
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from parity.registry import scenario

HERE = os.path.dirname(os.path.abspath(__file__))
STDIO = os.path.join(HERE, "fake_mcp.py")


class FakeLegacy:
    """A legacy Streamable HTTP MCP server with a session, a tool, a prompt and resources. `discover` answers the
    2026-07-28 probe with that HTTP status; `templates_404` answers template listing with a 404 carrying JSON-RPC
    method-not-found; `refuse` answers everything with a 401."""

    def __init__(self):
        fake = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *args):
                pass

            def send(self, status, body=None, headers=None):
                data = b"" if body is None else (body if isinstance(body, bytes) else json.dumps(body).encode())
                self.send_response(status)
                if body is not None and not isinstance(body, bytes):
                    self.send_header("content-type", "application/json")
                for k, v in (headers or {}).items():
                    self.send_header(k, v)
                self.send_header("content-length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            def do_GET(self):
                return self.send(405 if self.path.split("?")[0] == "/mcp" else 404)

            def do_DELETE(self):
                with fake.lock:
                    fake.deleted += 1
                return self.send(200, b"")

            def do_POST(self):
                raw = self.rfile.read(int(self.headers.get("content-length") or 0))
                msg = json.loads(raw or b"{}")
                method, mid = msg.get("method"), msg.get("id")
                with fake.lock:
                    fake.methods.append(method)
                    if fake.refuse:
                        return self.send(401, b"unauthorized")
                    if method == "server/discover" and fake.discover:
                        return self.send(fake.discover, b"Missing handler")
                    if method == "initialize":
                        fake.sessions += 1
                        result = {"protocolVersion": msg["params"]["protocolVersion"],
                                  "capabilities": {"tools": {}, "prompts": {}, "resources": {}},
                                  "serverInfo": {"name": "fake-legacy", "version": "1.0.0"}}
                        return self.send(200, {"jsonrpc": "2.0", "id": mid, "result": result},
                                         {"mcp-session-id": f"sess-{fake.sessions}"})
                    if self.headers.get("mcp-session-id") != f"sess-{fake.sessions}":
                        return self.send(404, b"Session not found")
                    templates_404 = fake.templates_404
                if mid is None:
                    return self.send(202)
                ok = lambda result: self.send(200, {"jsonrpc": "2.0", "id": mid, "result": result})  # noqa: E731
                if method == "tools/list":
                    return ok({"tools": [{"name": "echo", "inputSchema": {"type": "object"}}]})
                if method == "prompts/list":
                    return ok({"prompts": [{"name": "greet", "arguments": [{"name": "who", "required": True}]}]})
                if method == "prompts/get":
                    who = (msg.get("params", {}).get("arguments") or {}).get("who")
                    return ok({"messages": [{"role": "user", "content": {"type": "text", "text": f"Greet {who}"}}]})
                if method == "resources/list":
                    return ok({"resources": [{"uri": "docs://readme", "name": "readme"}]})
                if method == "resources/templates/list" and templates_404:
                    return self.send(404, {"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": "Method not found"}})
                if method == "resources/templates/list":
                    return ok({"resourceTemplates": []})
                return self.send(200, {"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": "Method not found"}})

        self.lock = threading.Lock()
        self.httpd = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.base = f"http://127.0.0.1:{self.httpd.server_address[1]}"
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()
        self.reset()

    def reset(self):
        with self.lock:
            self.discover, self.templates_404, self.refuse = None, False, False
            self.methods, self.sessions, self.deleted = [], 0, 0

    @property
    def url(self):
        return f"{self.base}/mcp"


_FAKE = None


def fake():
    global _FAKE
    if _FAKE is None:
        _FAKE = FakeLegacy()
    _FAKE.reset()
    return _FAKE


def _servers(ctx):
    _, _, data = ctx.server.request("GET", f"/api/mcp?directory={urllib.parse.quote(ctx.project)}",
                                    headers={"x-opencode-directory": ctx.project})
    return {s["name"]: s for s in (data or {}).get("data", [])} if isinstance(data, dict) else {}


def _settled(ctx, timeout=30):
    deadline = time.time() + timeout
    servers = {}
    while time.time() < deadline:
        servers = _servers(ctx)
        if servers and all(s["status"]["status"] != "pending" for s in servers.values()):
            return servers
        time.sleep(0.2)
    return servers


def _summary(servers):
    return {name: {"status": s["status"], "signsIn": "integrationID" in s} for name, s in sorted(servers.items())}


@scenario("mcp243", timeout=120)
def mcp243_invalid_configs(ctx):
    """Configs that can't be used as written: an empty command, an invalid URL, an invalid `redirect_uri` or
    `auth_server_metadata_url`. Each is `failed` with the reason and has no sign-in, while an empty `redirect_uri`
    counts as unset; the sign-in integrations list only the usable remote servers."""
    remote = fake()
    servers = {
        "empty": {"type": "local", "command": []},
        "badurl": {"type": "remote", "url": "not a url"},
        "badredirect": {"type": "remote", "url": remote.url, "oauth": {"redirect_uri": "not a url"}},
        "badmetadata": {"type": "remote", "url": remote.url, "oauth": {"auth_server_metadata_url": "not a url"}},
        "unset": {"type": "remote", "url": remote.url, "oauth": {"redirect_uri": ""}},
    }
    ctx.set_script([])
    ctx.make_project(config_extra={"mcp": {"servers": servers}})
    ctx.start()
    ctx.create_session()
    ctx.rec("servers", _summary(_settled(ctx)))
    _, data = ctx.call("integration.list", "GET", f"/api/integration?directory={urllib.parse.quote(ctx.project)}",
                       record=False)
    rows = (data or {}).get("data", []) if isinstance(data, dict) else []
    ctx.rec("integrations", sorted(r.get("name") for r in rows if str(r.get("id", "")).startswith("mcp_")))


def _user_texts(ctx):
    """The last user message of each model request, without the tools (other batches' Code Mode catalog)."""
    out = []
    for r in ctx.mock.main_requests():
        body = r["body"]
        users = [m for m in body.get("messages", []) if m.get("role") == "user"] if isinstance(body, dict) else []
        out.append(users[-1]["content"] if users else None)
    return out


@scenario("mcp243", timeout=120)
def mcp243_prompt_arguments(ctx):
    """An MCP prompt as a command: a missing required argument fails with a usage line and asks the server nothing,
    an optional one left out is not sent, the embedded text resource is part of the prompt (the blob is not), and a
    prompt the server refuses names itself."""
    ctx.set_script([{"text": "done"}])
    ctx.make_project(config_extra={"mcp": {"servers": {"docs": {
        "type": "local", "command": [sys.executable, STDIO, "--prompts"], "timeout": {"startup": 10000}}}}})
    ctx.start()
    sid = ctx.create_session()
    ctx.rec("servers", _summary(_settled(ctx)))
    ctx.call("command.missing", "POST", f"/api/session/{sid}/command", {"name": "docs:explain", "text": ""})
    ctx.call("command.rejected", "POST", f"/api/session/{sid}/command", {"name": "docs:explain", "text": "rejected"})
    ctx.call("command", "POST", f"/api/session/{sid}/command", {"name": "docs:explain", "text": "files"})
    ctx.wait_idle(sid)
    ctx.rec("prompts", _user_texts(ctx))


@scenario("mcp243", timeout=120)
def mcp243_legacy_http_quirks(ctx):
    """A legacy HTTP server that answers the `auto` probe with a 500 connects over the legacy handshake; its 404 with
    JSON-RPC method-not-found for template listing keeps the session; once it refuses every request with a 401, a
    prompt fails and the server needs a sign-in."""
    remote = fake()
    with remote.lock:
        remote.discover, remote.templates_404 = 500, True
    ctx.set_script([])
    ctx.make_project(config_extra={"mcp": {"servers": {"fixture": {"type": "remote", "url": remote.url}}}})
    ctx.start()
    sid = ctx.create_session()
    ctx.rec("servers", _summary(_settled(ctx)))
    ctx.call("resources", "GET", f"/api/mcp/resource?directory={urllib.parse.quote(ctx.project)}")
    with remote.lock:
        ctx.rec("sessions", remote.sessions)
        remote.refuse = True
    ctx.call("command.refused", "POST", f"/api/session/{sid}/command", {"name": "fixture:greet", "text": "world"})
    ctx.rec("servers.after", _summary(_settled(ctx)))
    with remote.lock:
        seen = [m for m in remote.methods if m]
    # The resource catalog lists resources and templates at once, in either order.
    listing = ("resources/list", "resources/templates/list")
    ctx.rec("methods", [m for m in seen if m not in listing])
    ctx.rec("resource.methods", sorted(m for m in seen if m in listing))
