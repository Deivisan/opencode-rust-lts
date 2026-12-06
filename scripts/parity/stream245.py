"""opencode 2.4.5 browser stream tunnel (opt-in, `experimental.browser_stream_tunnel`): `tunnel.ticket` issues a
single-use ticket bound to the attachment, the WebSocket route `/api/experimental/browser/tunnel` takes it in
`x-opencode-browser-ticket` (with the session, connection and protocol headers), and the socket carries the binary
stream protocol (OPEN/OPENED/DATA/WINDOW_UPDATE/FIN/RESET/PING/PONG/GOAWAY) whose targets go through the egress
policy.

Every target is a loopback server the scenario starts, or an address the policy refuses before it connects: the
server's own port, a protected local port, the metadata address, a private address without a grant, 0.0.0.0. No
host name is ever resolved."""
import struct
import time
import urllib.parse

from parity.browser import CLOSED_PORT, Desktop, _echo_server
from parity.registry import scenario
from parity.wsclient import Closed, Refused, WebSocket

FLAG = {"experimental": {"browser_stream_tunnel": True}}
CONTROL = "rpc.experimental.browser.control"
PATH = "/api/experimental/browser/tunnel"

OPEN, OPENED, DATA, WINDOW_UPDATE, FIN, RESET, PING, PONG, GOAWAY = range(1, 10)
NAMES = {1: "OPEN", 2: "OPENED", 3: "DATA", 4: "WINDOW_UPDATE", 5: "FIN", 6: "RESET", 7: "PING", 8: "PONG",
         9: "GOAWAY"}


def frame(kind, stream, payload=b""):
    return struct.pack(">BBII", 1, kind, stream, len(payload)) + payload


def open_frame(stream, host, port, window=512 * 1024):
    return frame(OPEN, stream, struct.pack(">HI", port, window) + host.encode())


def decode(data):
    _, kind, stream, length = struct.unpack(">BBII", data[:10])
    payload = data[10:10 + length]
    out = {"type": NAMES.get(kind, kind), "stream": stream}
    if kind == OPENED:
        out["window"] = struct.unpack(">I", payload)[0]
    elif kind in (RESET, GOAWAY):
        out["code"] = struct.unpack(">H", payload[:2])[0]
        out["reason"] = payload[2:].decode(errors="replace")
    elif kind == DATA:
        out["data"] = payload.decode(errors="replace")
    elif kind == WINDOW_UPDATE:
        out["delta"] = struct.unpack(">I", payload)[0]
    elif kind in (PING, PONG):
        out["token"] = payload.hex()
    return out


def frames(ws, until, limit=20):
    """Frames up to the first one `until` accepts (or the socket's close)."""
    seen = []
    try:
        for _ in range(limit):
            message = ws.recv()
            if isinstance(message, str):
                seen.append({"text": message})
                continue
            f = decode(message)
            seen.append(f)
            if until(f):
                break
    except Closed as e:
        seen.append({"closed": [e.code, e.reason]})
    return seen


def closing(ws, limit=20):
    """Frames until the server closes the socket."""
    return frames(ws, lambda f: False, limit)


class Tunnel:
    def __init__(self, ctx, desktop):
        self.ctx = ctx
        self.d = desktop

    def ticket(self, protocol=1):
        return self.d.call("tunnel.ticket", self.d.attachment(protocol=protocol))

    def headers(self, ticket, **override):
        h = {"x-opencode-browser-session": self.d.sid, "x-opencode-browser-connection": self.d.connection,
             "x-opencode-browser-protocol": "1", "x-opencode-browser-ticket": ticket,
             "authorization": self.ctx.server.auth}
        h.update(override)
        return {k: v for k, v in h.items() if v is not None}

    def url(self, directory=None, extra=""):
        query = urllib.parse.urlencode({"location[directory]": directory or self.ctx.project})
        return self.ctx.server.url.replace("http://", "ws://") + PATH + "?" + query + extra

    def connect(self, ticket, directory=None, extra="", **override):
        return WebSocket(self.url(directory, extra), headers=self.headers(ticket, **override), timeout=15)

    def refusal(self, ticket, directory=None, extra="", **override):
        try:
            ws = self.connect(ticket, directory, extra, **override)
        except Refused as e:
            # Upstream frames an empty refusal as chunked (a lone `0` chunk), ocd with `content-length: 0`; the
            # client keeps whatever arrived with the headers, so only the body's content is compared.
            return {"status": e.status, "body": "" if e.body == "0\r\n\r\n" else e.body}
        ws.close()
        ws.shutdown()
        return {"status": 101}


def grant(d, host, port, ports=None):
    """`tunnel.grant`: decided by the policy alone, nothing connects."""
    extra = {"ports": ports} if ports is not None else {}
    return d.call("tunnel.grant", d.attachment(target={"host": host, "port": port}, **extra))


def _control(ctx, connection, start=0):
    event = ctx.wait_for(CONTROL, timeout=5, start=start, pred=lambda e: (e.get("data") or {}).get("connectionID")
                         == connection and (e.get("data") or {}).get("type") == "attached")
    return (event or {}).get("data")


def _issued(status, data):
    out = (data or {}).get("output") or {}
    ticket = out.get("ticket")
    shape = dict(out, ticket=(len(ticket), ticket.replace("-", "").replace("_", "").isalnum())) if ticket else out
    return {"status": status, "output": shape} if out else {"status": status, "body": data}


@scenario("stream245", timeout=120)
def stream245_off(ctx):
    """without the flag: the attached event names no capabilities, `tunnel.ticket` and `tunnel.grant` are refused and
    the route refuses an upgrade."""
    ctx.make_project()
    ctx.start()
    sid = ctx.create_session(title="Stream off")
    d = Desktop(ctx, sid, connection="conn-off").start()
    t = Tunnel(ctx, d)
    try:
        ctx.rec("attached", _control(ctx, "conn-off"))
        ctx.rec("ticket", t.ticket())
        ctx.rec("grant", grant(d, "10.0.0.5", 8080))
        ctx.rec("upgrade", t.refusal("not-a-ticket"))
    finally:
        d.stop()


@scenario("stream245", timeout=180)
def stream245_ticket(ctx):
    """with the flag: the attached event's capabilities, a ticket's shape, a ticket for another connection,
    `tunnel.grant`'s decisions, the route's refusals (a ticket in the query, an empty or unknown one, the wrong
    session, connection or protocol, an untrusted origin), an upgrade on the ticket alone (no credentials), and one
    upgrade per ticket. The socket stays open until the end: closing the last one detaches the session."""
    ctx.make_project(config_extra=FLAG)
    ctx.start()
    sid = ctx.create_session(title="Stream ticket")
    d = Desktop(ctx, sid, connection="conn-ticket").start()
    t = Tunnel(ctx, d)
    ws = None
    try:
        ctx.rec("attached", _control(ctx, "conn-ticket"))
        status, data = t.ticket()
        ctx.rec("ticket", _issued(status, data))
        ticket = data["output"]["ticket"]
        ctx.rec("ticket.protocol-2", t.ticket(protocol=2))
        ctx.rec("ticket.other-connection", d.call("tunnel.ticket", {"sessionID": sid, "connectionID": "other",
                                                                    "protocol": 1}))
        ctx.rec("grants", [
            grant(d, "169.254.169.254", 80),
            grant(d, "metadata.google.internal", 80),
            grant(d, "10.0.0.5", 22),
            grant(d, "10.0.0.5", 65535),
            grant(d, "0.0.0.0", 80),
            grant(d, "10.0.0.5", 8080),
            grant(d, "10.0.0.5", 8080, [8081, 22]),
            grant(d, "10.0.0.5", 8080, [0]),
            grant(d, "fd00:ec2::254", 80),
            grant(d, "192.168.1.10", 3000, [3001]),
        ])
        ctx.rec("refused.query", t.refusal(ticket, extra="&ticket=" + ticket))
        ctx.rec("refused.empty", t.refusal(""))
        ctx.rec("refused.unknown", t.refusal("A" * 43))
        ctx.rec("refused.session", t.refusal(ticket, **{"x-opencode-browser-session": "ses_other"}))
        ctx.rec("refused.connection", t.refusal(ticket, **{"x-opencode-browser-connection": "other"}))
        ctx.rec("refused.protocol", t.refusal(ticket, **{"x-opencode-browser-protocol": "2"}))
        ctx.rec("refused.origin", t.refusal(ticket, origin="https://evil.invalid"))
        # None of those consumed it; the ticket is the upgrade's credential, and it works once.
        ws = t.connect(ticket, authorization=None)
        ctx.rec("upgraded.ticket-only", True)
        ctx.rec("reused", t.refusal(ticket))
        ctx.rec("ticket.socket-open", _issued(*t.ticket()))
    finally:
        if ws:
            ws.close()
            ws.shutdown()
        d.stop()


@scenario("stream245", timeout=180)
def stream245_streams(ctx):
    """one socket: an OPEN to a loopback echo server (OPENED, DATA both ways, FIN), the refusals the egress policy
    gives before connecting (the server's own port, port 22, a port nothing listens on, the metadata address, a
    private address, 0.0.0.0), a PING, a frame the client may not send, then a replacement attachment closing the
    socket with GOAWAY."""
    ctx.make_project(config_extra=FLAG)
    ctx.start()
    sid = ctx.create_session(title="Stream frames")
    d = Desktop(ctx, sid, connection="conn-streams").start()
    t = Tunnel(ctx, d)
    srv = _echo_server()
    port = srv.getsockname()[1]
    own = urllib.parse.urlsplit(ctx.server.url).port
    try:
        _, data = t.ticket()
        ws = t.connect(data["output"]["ticket"])
        ws.send_binary(open_frame(1, "127.0.0.1", port))
        ctx.rec("open", frames(ws, lambda f: f["type"] == "OPENED"))
        ws.send_binary(frame(DATA, 1, b"GET /stream HTTP/1.1\r\nHost: example.test\r\n\r\n"))
        got = frames(ws, lambda f: f["type"] in ("FIN", "RESET"))
        ctx.rec("echo", [f for f in got if f["type"] != "WINDOW_UPDATE"])
        ws.send_binary(frame(FIN, 1))
        refusals = {}
        for stream, (label, host, target) in enumerate([
            ("own-port", "127.0.0.1", own),
            ("ssh", "127.0.0.1", 22),
            ("closed", "127.0.0.1", CLOSED_PORT),
            ("metadata", "169.254.169.254", 80),
            ("private", "10.0.0.1", 80),
            ("unspecified", "0.0.0.0", 80),
            ("ipv6-metadata", "fd00:ec2::254", 80),
        ], start=3):
            ws.send_binary(open_frame(stream * 2 - 3, host, target))
            got = frames(ws, lambda f: f["type"] in ("RESET", "OPENED"))
            refusals[label] = [f for f in got if f["type"] != "WINDOW_UPDATE"]
        ctx.rec("refusals", refusals)
        ws.send_binary(frame(PING, 0, bytes(range(8))))
        ctx.rec("ping", frames(ws, lambda f: f["type"] == "PONG"))
        # A second attach on the same connection replaces this one: GOAWAY, then close 4002.
        again = Desktop(ctx, sid, connection="conn-streams")
        again.start(wait=False)
        ctx.rec("replaced", closing(ws))
        ws.shutdown()
        again.attached.wait(10)
        ctx.rec("ticket.after-replace", _issued(*Tunnel(ctx, again).ticket()))
        again.stop()
    finally:
        srv.close()
        d.stop()


@scenario("stream245", timeout=180)
def stream245_violations(ctx):
    """a newer socket supersedes the older one; a text frame, and then an OPENED from the client, close the socket
    with a protocol GOAWAY, and the last socket closing detaches the session even while its `attach` request is
    pending; after the `attach` request ends, an open socket keeps the attachment until it closes."""
    ctx.make_project(config_extra=FLAG)
    ctx.start()
    sid = ctx.create_session(title="Stream violations")
    desktops = [Desktop(ctx, sid, connection="conn-violations").start()]
    try:
        t = Tunnel(ctx, desktops[-1])
        _, data = t.ticket()
        first = t.connect(data["output"]["ticket"])
        _, data = t.ticket()
        second = t.connect(data["output"]["ticket"])
        ctx.rec("superseded", closing(first))
        first.shutdown()
        second.send("hello")
        ctx.rec("text", closing(second))
        second.shutdown()
        time.sleep(0.5)
        ctx.rec("ticket.after-text", t.ticket())

        desktops.append(Desktop(ctx, sid, connection="conn-violations").start())
        t = Tunnel(ctx, desktops[-1])
        _, data = t.ticket()
        ws = t.connect(data["output"]["ticket"])
        ws.send_binary(frame(OPENED, 1, struct.pack(">I", 1024)))
        ctx.rec("opened-from-client", closing(ws))
        ws.shutdown()

        desktops.append(Desktop(ctx, sid, connection="conn-violations").start())
        d = desktops[-1]
        t = Tunnel(ctx, d)
        _, data = t.ticket()
        ws = t.connect(data["output"]["ticket"])
        d.detach()
        time.sleep(0.5)
        ctx.rec("ticket.socket-open", _issued(*t.ticket()))
        ws.close()
        try:
            ws.recv()
        except Closed as e:
            ctx.rec("closed", [e.code, e.reason])
        except OSError:
            ctx.rec("closed", "eof")
        ws.shutdown()
        time.sleep(0.5)
        ctx.rec("ticket.socket-closed", t.ticket())
    finally:
        for d in desktops:
            d.stop()


@scenario("stream245", timeout=180)
def stream245_expiry(ctx):
    """a ticket not used within its 30 seconds is refused."""
    ctx.make_project(config_extra=FLAG)
    ctx.start()
    sid = ctx.create_session(title="Stream expiry")
    d = Desktop(ctx, sid, connection="conn-expiry").start()
    t = Tunnel(ctx, d)
    try:
        status, data = t.ticket()
        ctx.rec("ticket", _issued(status, data))
        time.sleep(31)
        ctx.rec("expired", t.refusal(data["output"]["ticket"]))
    finally:
        d.stop()
