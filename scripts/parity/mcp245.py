"""2.4.5's MCP resilience (#62756 and its follow-ups, on by default): a server that drops keeps offering the tools it
last listed and reconnects on the next call; the tools a server listed are saved and offered at the next start even
while the server is down; a legacy server that forgot the session and answers 400 "No valid session ID provided" is
reconnected (#67897); a 401 to the version probe of a server without OAuth needs a sign-in (#67895).

The stdio server is `fake_mcp_resilient.py`; the HTTP one is a legacy Streamable HTTP fake defined here. Servers are
`codemode: false`, so their tools appear by name in the model requests."""
import json
import os
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from parity.mcp243 import _servers, _settled
from parity.registry import scenario

HERE = os.path.dirname(os.path.abspath(__file__))
STDIO = os.path.join(HERE, "fake_mcp_resilient.py")


def _local(control):
    return {"type": "local", "command": [sys.executable, STDIO, f"--control={control}"], "protocol": "legacy",
            "codemode": False, "timeout": {"startup": 10000}}


def _control(ctx):
    """The stdio server's control folder (inside the state folder, which `make_project` empties: create it after)."""
    return os.path.join(ctx.state, "mcp")


def _spawns(control):
    try:
        with open(os.path.join(control, "spawns")) as f:
            return len(f.read().splitlines())
    except OSError:
        return 0


def _statuses(ctx):
    return {name: s["status"] for name, s in sorted(_servers(ctx).items())}


def _until(ctx, check, timeout=20):
    deadline = time.time() + timeout
    while time.time() < deadline:
        if check(_statuses(ctx)):
            return True
        time.sleep(0.2)
    return False


def _tool_outputs(ctx, sid):
    """Each tool part's tool and state (without its times)."""
    _, data = ctx.call("messages", "GET", f"/api/session/{sid}/message", record=False)
    out = []
    for message in (data or {}).get("data", []) if isinstance(data, dict) else []:
        for part in message.get("content") or []:
            if part.get("type") != "tool":
                continue
            state = {k: v for k, v in (part.get("state") or {}).items() if k != "time"}
            out.append({"tool": part.get("tool") or part.get("name"), "state": state})
    return out


def _tools(ctx):
    """The tool names of each model request."""
    out = []
    for r in ctx.mock.main_requests():
        body = r["body"]
        out.append(sorted(t.get("function", {}).get("name", "?") for t in body.get("tools", []) or [])
                   if isinstance(body, dict) else body)
    return out


def _fixture_tools(ctx):
    return [[name for name in tools if name.startswith("fixture_")] for tools in _tools(ctx)]


@scenario("mcp245", timeout=150)
def mcp245_drop(ctx):
    """A stdio server that exits during a tool call: the call fails, the server is `failed` with the exit and the
    stderr tail, the next model request still offers its tools, and the next call reconnects it (a second spawn)."""
    control = _control(ctx)
    ctx.set_script([
        {"tools": [{"name": "fixture_crash", "id": "call_1", "args": {}}]},
        {"text": "It crashed."},
        {"tools": [{"name": "fixture_echo", "id": "call_2", "args": {}}]},
        {"text": "Echoed."},
    ])
    ctx.make_project(config_extra={"mcp": {"servers": {"fixture": _local(control)}}, "permission": {"*": "allow"}})
    os.makedirs(control, exist_ok=True)
    ctx.start()
    sid = ctx.create_session()
    ctx.rec("servers", _statuses_settled(ctx))
    ctx.prompt(sid, "crash it", timeout=60)
    _until(ctx, lambda s: s.get("fixture", {}).get("status") == "failed")
    ctx.rec("servers.dropped", _statuses(ctx))
    ctx.rec("spawns.dropped", _spawns(control))
    ctx.prompt(sid, "echo", timeout=60)
    ctx.rec("servers.after", _statuses(ctx))
    ctx.rec("spawns.after", _spawns(control))
    ctx.rec("tools", _tool_outputs(ctx, sid))
    ctx.rec("llm.tools", _fixture_tools(ctx))


def _statuses_settled(ctx):
    return {name: s["status"] for name, s in sorted(_settled(ctx).items())}


@scenario("mcp245", timeout=180)
def mcp245_saved_tools(ctx):
    """The tools a server listed are saved: after a restart with the server broken, it is `failed` yet the model
    request still offers its tools and instructions, and a call to one tries to reconnect and says it lost its
    connection."""
    control = _control(ctx)
    ctx.set_script([
        {"text": "Hello."},
        {"tools": [{"name": "fixture_echo", "id": "call_1", "args": {}}]},
        {"text": "Could not echo."},
    ])
    ctx.make_project(config_extra={"mcp": {"servers": {"fixture": _local(control)}}, "permission": {"*": "allow"}})
    os.makedirs(control, exist_ok=True)
    ctx.start()
    ctx.create_session()
    ctx.rec("servers.first", _statuses_settled(ctx))
    time.sleep(0.5)
    ctx.stop()
    with open(os.path.join(control, "broken"), "w") as f:
        f.write("offline")
    ctx.start()
    ctx._booted = False
    sid = ctx.create_session()
    ctx.rec("servers.restarted", _statuses_settled(ctx))
    ctx.prompt(sid, "hello", timeout=60)
    # Past the first reconnect backoff (1 s), so the call tries once more.
    time.sleep(1.5)
    ctx.prompt(sid, "echo", timeout=60)
    ctx.rec("servers.after", _statuses(ctx))
    ctx.rec("spawns", _spawns(control))
    ctx.rec("tools", _tool_outputs(ctx, sid))
    ctx.rec("llm.tools", _fixture_tools(ctx))
    systems = []
    for r in ctx.mock.main_requests():
        body = r["body"] if isinstance(r["body"], dict) else {}
        text = json.dumps([m for m in body.get("messages", []) if m.get("role") == "system"])
        systems.append("Use the fixture." in text)
    ctx.rec("llm.instructions", systems)


class FakeForgetful:
    """A legacy Streamable HTTP MCP server that refuses a session it doesn't know with a JSON-RPC 400 "Bad Request: No
    valid session ID provided" (as the TypeScript SDK's examples do); `renew` forgets the live one. `/locked` answers
    everything with a 401."""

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
                return self.send(405)

            def do_DELETE(self):
                return self.send(200, b"")

            def do_POST(self):
                raw = self.rfile.read(int(self.headers.get("content-length") or 0))
                msg = json.loads(raw or b"{}")
                method, mid = msg.get("method"), msg.get("id")
                path = self.path.split("?")[0]
                with fake.lock:
                    if path == "/locked":
                        return self.send(401, b"unauthorized")
                    if method == "initialize":
                        fake.sessions += 1
                        result = {"protocolVersion": msg["params"]["protocolVersion"], "capabilities": {"tools": {}},
                                  "serverInfo": {"name": "fake-legacy", "version": "1.0.0"}}
                        return self.send(200, {"jsonrpc": "2.0", "id": mid, "result": result},
                                         {"mcp-session-id": f"sess-{fake.sessions}"})
                    if self.headers.get("mcp-session-id") != f"sess-{fake.sessions}" and method != "server/discover":
                        return self.send(400, {"jsonrpc": "2.0", "id": mid, "error": {
                            "code": -32000, "message": "Bad Request: No valid session ID provided"}})
                if mid is None:
                    return self.send(202)
                ok = lambda result: self.send(200, {"jsonrpc": "2.0", "id": mid, "result": result})  # noqa: E731
                if method == "tools/list":
                    return ok({"tools": [{"name": "echo", "inputSchema": {"type": "object"}}]})
                if method == "tools/call":
                    with fake.lock:
                        fake.calls += 1
                    return ok({"content": [{"type": "text", "text": "echo"}]})
                return self.send(200, {"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": "Method not found"}})

        self.lock = threading.Lock()
        self.httpd = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.base = f"http://127.0.0.1:{self.httpd.server_address[1]}"
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()
        self.reset()

    def reset(self):
        with self.lock:
            self.sessions, self.calls = 0, 0

    def renew(self):
        """Forgets the old session; the next `initialize` is served normally again."""
        with self.lock:
            self.sessions += 1000


_FAKE = None


def fake():
    global _FAKE
    if _FAKE is None:
        _FAKE = FakeForgetful()
    _FAKE.reset()
    return _FAKE


@scenario("mcp245", timeout=150)
def mcp245_restart(ctx):
    """A legacy HTTP server restarted under a live session answers the old session with a 400 "No valid session ID
    provided": the tool call reconnects and succeeds on a new session. Beside it, a server without OAuth that answers
    the version probe with a 401 needs a sign-in."""
    remote = fake()
    servers = {
        "fixture": {"type": "remote", "url": f"{remote.base}/mcp", "oauth": False, "codemode": False},
        "locked": {"type": "remote", "url": f"{remote.base}/locked", "oauth": False, "codemode": False},
    }
    ctx.set_script([
        {"tools": [{"name": "fixture_echo", "id": "call_1", "args": {}}]},
        {"text": "Echoed."},
    ])
    ctx.make_project(config_extra={"mcp": {"servers": servers}, "permission": {"*": "allow"}})
    ctx.start()
    sid = ctx.create_session()
    ctx.rec("servers", _statuses_settled(ctx))
    with remote.lock:
        ctx.rec("sessions.before", remote.sessions)
    remote.renew()
    ctx.prompt(sid, "echo", timeout=60)
    ctx.rec("servers.after", _statuses(ctx))
    with remote.lock:
        ctx.rec("sessions.after", remote.sessions - 1000)
        ctx.rec("calls", remote.calls)
    ctx.rec("tools", _tool_outputs(ctx, sid))
