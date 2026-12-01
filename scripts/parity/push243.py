"""2.4.3 push notifications for the mobile apps (on in a release build): the nine `/api/experimental/push` routes,
the phones, bells and pause they keep in the `kv` table, the key agreement checked against the stored secret, and
the `experimental.push.updated` events.

None of these scenarios lets either binary send a notification: no turn runs, no permission or question is asked and
no session fails while a phone is registered, and nothing was ever sent, so a delete or an archive has nothing to
clear. (Both run behind the harness's dead proxy too.)"""
import base64
import glob
import hashlib
import hmac
import json
import os
import sqlite3
import time

from parity.registry import scenario

BASE = "/api/experimental/push"
ID = "12345678-1234-1234-1234-123456789abc"
OTHER = "00000000-0000-4000-8000-000000000001"
RELAY = "https://opencode-notify-relay.anomalyco.workers.dev"
DEV_RELAY = "https://notify.dev.opencode.ai"
# 2100-01-01: far enough that nothing expires during a run.
LATER = 4102444800000
CONTEXT = b"OpenCode mobile notifications v2"

# P-256 points with known private keys: the generator (1) and twice it (2), uncompressed, base64.
G1 = "BGsX0fLhLEJH+Lzm5WOkQPJ3A32BLeszoPShOUXYmMKWT+NC4v4af5uO5+tKfA+eFivOM1drMV7Oy7ZAaDe/UfU="
G2 = "BHzyexiNA09+ilI4AwS1GsPAiWnid/IbNaYLSPxHZpl4B3dVENuO0EApPZrGn3Qw27p9reY86YIpngS3nSJ4c9E="


def hkdf(shared, salt):
    prk = hmac.new(salt, shared, hashlib.sha256).digest()
    return hmac.new(prk, CONTEXT + b"\x01", hashlib.sha256).digest()


def register(public_key=G1, callback=None, **extra):
    body = {"callbackURL": callback or f"{RELAY}/v2/notify/sealed-ref", "expiresAt": LATER, "publicKey": public_key,
            "platform": "android", "name": "Pixel"}
    body.update(extra)
    return body


def call(ctx, label, method, path, body=None, record=True):
    return ctx.call(label, method, BASE + path, body, record=record)


def kv_rows(ctx):
    """The `push:*` rows of the `kv` table, the keys and secret shown by their decoded length."""
    rows = {}
    for path in sorted(glob.glob(os.path.join(ctx.state, "data", "opencode", "*.db"))):
        conn = sqlite3.connect(path)
        try:
            for key, value in conn.execute("SELECT key, value FROM kv WHERE key LIKE 'push:%' ORDER BY key"):
                value = json.loads(value)
                if isinstance(value, dict):
                    for field in ("phoneKey", "serverKey", "secret"):
                        if field in value:
                            value[field] = f"<{len(base64.b64decode(value[field]))} bytes>"
                rows[key] = value
        finally:
            conn.close()
    return rows


def stored(ctx, device):
    for path in sorted(glob.glob(os.path.join(ctx.state, "data", "opencode", "*.db"))):
        conn = sqlite3.connect(path)
        try:
            row = conn.execute("SELECT value FROM kv WHERE key = ?", (f"push:device:{device}",)).fetchone()
            if row:
                return json.loads(row[0])
        finally:
            conn.close()
    return None


def agreement(ctx, label, server_key, device):
    """With the generator as the phone's key, the ECDH secret is the x coordinate of the server's key: the stored
    secret must be its HKDF. Records the server key's shape and whether the stored row agrees."""
    raw = base64.b64decode(server_key)
    row = stored(ctx, device) or {}
    ctx.rec(label, {
        "length": len(raw),
        "uncompressed": raw[:1] == b"\x04",
        "canonical": base64.b64encode(raw).decode() == server_key,
        "stored": row.get("serverKey") == server_key,
        "secret": row.get("secret") == base64.b64encode(hkdf(raw[1:33], device.encode())).decode(),
    })


@scenario("push243")
def push243_devices(ctx):
    """Registering, renewing and replacing a phone (the server key kept for the same phone key, a new agreement for a
    new one), the stored secret checked against the agreement, updates, a phone's and the shared bells, the server-wide
    pause, every refusal (callback URLs off the relays, bad keys, past times, unknown phones, bad IDs and levels, bells
    on a subagent), removal, and the `kv` rows."""
    ctx.set_script([])
    ctx.make_project()
    ctx.start()
    call(ctx, "get.empty", "GET", "")
    status, first = call(ctx, "register", "PUT", f"/device/{ID}", register(formats=[1]), record=False)
    ctx.rec("register.status", status)
    agreement(ctx, "register.agreement", first["data"]["publicKey"], ID)
    call(ctx, "get.registered", "GET", "")
    _, renewed = call(ctx, "renew", "PUT", f"/device/{ID}",
                      register(name="Pixel 9", platform="ios", settings={"default": "attention"},
                               callback=f"{DEV_RELAY}/v2/notify/renewed_-ref"), record=False)
    ctx.rec("renew.same-server-key", renewed["data"]["publicKey"] == first["data"]["publicKey"])
    call(ctx, "get.renewed", "GET", "")
    call(ctx, "update.pause", "PATCH", f"/device/{ID}", {"paused": True})
    call(ctx, "update.level", "PATCH", f"/device/{ID}", {"settings": {"default": "none"}})
    call(ctx, "update.nothing", "PATCH", f"/device/{ID}", {})
    session = ctx.create_session(title="Parent")
    child = ctx.data("session.child", "POST", "/api/session", {"parentID": session, "title": "Child"})["id"]
    call(ctx, "bell.device", "PUT", f"/device/{ID}/session/{session}", {"level": "attention", "until": LATER})
    call(ctx, "bell.device.unknown-session", "PUT", f"/device/{ID}/session/ses_unknown", {"level": "all"})
    call(ctx, "bell.shared", "PUT", f"/session/{session}", {"level": "none"})
    call(ctx, "bell.shared.again", "PUT", f"/session/{session}", {"level": "all", "until": LATER})
    call(ctx, "settings.pause", "PUT", "/settings", {"paused": True, "until": LATER})
    call(ctx, "get.configured", "GET", "")
    ctx.rec("kv.configured", kv_rows(ctx))
    # A new phone key: a new agreement, the pause, level and bells kept.
    _, replaced = call(ctx, "replace", "PUT", f"/device/{ID}", register(G2), record=False)
    ctx.rec("replace.new-server-key", replaced["data"]["publicKey"] != first["data"]["publicKey"])
    call(ctx, "get.replaced", "GET", "")
    _, other = call(ctx, "register.other", "PUT", f"/device/{OTHER}", register(callback=f"{RELAY}/v2/notify/other"),
                    record=False)
    agreement(ctx, "register.other.agreement", other["data"]["publicKey"], OTHER)

    for label, url in [
        ("http", "http://opencode-notify-relay.anomalyco.workers.dev/v2/notify/x"),
        ("other-host", "https://relay.example.com/v2/notify/x"),
        ("v1", f"{RELAY}/v1/notify/x"),
        ("query", f"{RELAY}/v2/notify/x?debug=1"),
        ("dot", f"{RELAY}/v2/notify/x."),
        ("credentials", "https://user:pass@opencode-notify-relay.anomalyco.workers.dev/v2/notify/x"),
        ("uppercase", "HTTPS://opencode-notify-relay.anomalyco.workers.dev/v2/notify/x"),
        ("default-port", "https://opencode-notify-relay.anomalyco.workers.dev:443/v2/notify/x"),
        ("port", "https://opencode-notify-relay.anomalyco.workers.dev:8443/v2/notify/x"),
        ("no-token", f"{RELAY}/v2/notify/"),
        ("fragment", f"{RELAY}/v2/notify/x#frag"),
        ("slash", f"{RELAY}/v2/notify/x/y"),
        ("not-a-url", "relay"),
    ]:
        call(ctx, f"refused.url.{label}", "PUT", f"/device/{OTHER}", register(callback=url))
    for label, url in [("bare-query", f"{RELAY}/v2/notify/x?"), ("bare-fragment", f"{RELAY}/v2/notify/x#")]:
        call(ctx, f"accepted.url.{label}", "PUT", f"/device/{OTHER}", register(callback=url), record=False)
        ctx.rec(f"accepted.url.{label}", ctx.data(f"get.{label}", "GET", BASE, record=False)["devices"][1]["name"])
    for label, key in [
        ("not-on-curve", base64.b64encode(bytes([4] * 65)).decode()),
        ("unpadded", G1.rstrip("=")),
        ("urlsafe", G1.replace("+", "-").replace("/", "_")),
        ("compressed", base64.b64encode(b"\x02" + base64.b64decode(G1)[1:33]).decode()),
        ("short", "BAAA"),
        ("empty", ""),
    ]:
        call(ctx, f"refused.key.{label}", "PUT", f"/device/{OTHER}", register(key))
    call(ctx, "refused.expired", "PUT", f"/device/{OTHER}", register(expiresAt=1000))
    call(ctx, "refused.negative", "PUT", f"/device/{OTHER}", register(expiresAt=-1))
    call(ctx, "refused.platform", "PUT", f"/device/{OTHER}", register(platform="web"))
    call(ctx, "refused.no-name", "PUT", f"/device/{OTHER}", {k: v for k, v in register().items() if k != "name"})
    call(ctx, "refused.id", "PUT", "/device/NOT-A-UUID", register())
    call(ctx, "refused.id.upper", "PUT", f"/device/{ID.upper()}", register())
    unknown = "00000000-0000-4000-8000-00000000dead"
    call(ctx, "unknown.update", "PATCH", f"/device/{unknown}", {"paused": True})
    call(ctx, "unknown.bell", "PUT", f"/device/{unknown}/session/{session}", {"level": "none"})
    call(ctx, "unknown.bell.remove", "DELETE", f"/device/{unknown}/session/{session}")
    call(ctx, "unknown.remove", "DELETE", f"/device/{unknown}")
    call(ctx, "refused.level", "PUT", f"/session/{session}", {"level": "loud"})
    call(ctx, "refused.until", "PUT", f"/session/{session}", {"level": "none", "until": 1000})
    call(ctx, "refused.device-until", "PUT", f"/device/{ID}/session/{session}", {"level": "none", "until": 1000})
    call(ctx, "refused.pause-until", "PUT", "/settings", {"paused": True, "until": 1000})
    call(ctx, "resume.past-until", "PUT", "/settings", {"paused": False, "until": 1000})
    call(ctx, "refused.session-id", "PUT", "/session/not-a-session", {"level": "none"})
    call(ctx, "refused.subagent.device", "PUT", f"/device/{ID}/session/{child}", {"level": "none"})
    call(ctx, "refused.subagent.shared", "PUT", f"/session/{child}", {"level": "none"})
    call(ctx, "remove.subagent.shared", "DELETE", f"/session/{child}")
    call(ctx, "refused.patch", "PATCH", f"/device/{ID}", {"paused": "yes"})

    call(ctx, "bell.device.remove", "DELETE", f"/device/{ID}/session/{session}")
    call(ctx, "bell.device.remove.again", "DELETE", f"/device/{ID}/session/{session}")
    call(ctx, "bell.shared.remove", "DELETE", f"/session/{session}")
    call(ctx, "bell.shared.remove.again", "DELETE", f"/session/{session}")
    call(ctx, "settings.resume", "PUT", "/settings", {"paused": False})
    call(ctx, "remove", "DELETE", f"/device/{ID}")
    call(ctx, "remove.again", "DELETE", f"/device/{ID}")
    call(ctx, "get.end", "GET", "")
    ctx.rec("kv.end", kv_rows(ctx))


@scenario("push243")
def push243_events_and_sessions(ctx):
    """`experimental.push.updated` on every change and none for a change that changes nothing; a deleted session's
    bells dropped (shared and per phone) while an archived session's stay; phones, bells and the pause kept across a
    restart; a phone whose callback URL expires dropped from the list and the table."""
    ctx.set_script([])
    ctx.make_project()
    ctx.start()
    keep = ctx.create_session(title="Kept")
    gone = ctx.create_session(title="Deleted")
    archived = ctx.create_session(title="Archived")
    start = len(ctx.server.events)
    call(ctx, "register", "PUT", f"/device/{ID}", register(), record=False)
    for session in (keep, gone, archived):
        call(ctx, "bell.device", "PUT", f"/device/{ID}/session/{session}", {"level": "none"}, record=False)
        call(ctx, "bell.shared", "PUT", f"/session/{session}", {"level": "attention"}, record=False)
    call(ctx, "remove.unknown", "DELETE", f"/device/{OTHER}")
    call(ctx, "bell.shared.remove.unknown", "DELETE", "/session/ses_never")
    call(ctx, "settings", "PUT", "/settings", {"paused": False})
    ctx.call("session.delete", "DELETE", f"/api/session/{gone}")
    ctx.call("session.archive", "PATCH", f"/api/session/{archived}", {"archived": True})
    time.sleep(1.0)
    updates = [e for e in ctx.server.events[start:] if e.get("type") == "experimental.push.updated"]
    ctx.rec("updated", {"count": len(updates), "events": [{k: e.get(k) for k in ("type", "data", "location")} for e in updates]})
    call(ctx, "get.after-delete", "GET", "")
    ctx.rec("kv.after-delete", kv_rows(ctx))

    ctx.stop()
    ctx.start()
    call(ctx, "get.after-restart", "GET", "")
    soon = int(time.time() * 1000) + 1500
    call(ctx, "register.short", "PUT", f"/device/{OTHER}", register(callback=f"{RELAY}/v2/notify/short", expiresAt=soon),
         record=False)
    ctx.rec("short.listed", [d["id"] for d in ctx.data("get.short", "GET", BASE, record=False)["devices"]])
    time.sleep(max(0.0, (soon - time.time() * 1000) / 1000) + 0.5)
    ctx.rec("short.expired", [d["id"] for d in ctx.data("get.expired", "GET", BASE, record=False)["devices"]])
    ctx.rec("kv.end", sorted(kv_rows(ctx)))
