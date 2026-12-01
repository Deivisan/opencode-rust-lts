"""2.4.3 experimental spaces (on in a release build): the five `/api/experimental/space/*` routes (write, sync,
subscribe, unsubscribe, reset), revisions and tombstones, cursors and the epoch, the 1 MiB write cap, and the
`experimental.space.updated|deleted|resync` events each subscribed event stream gets on its own, never through the
bus. Every stream is read through its own `/api/event` connection, so its `server.connected` stream ID addresses it."""
import glob
import json
import os
import sqlite3
import threading
import time
import urllib.request

from parity.registry import scenario

BASE = "/api/experimental/space"


class EventStream:
    """One `/api/event` connection (`?types=...`): its stream ID and the events it got, as `{type, data}`."""

    def __init__(self, ctx, query="?types=session.created"):
        req = urllib.request.Request(ctx.server.url + "/api/event" + query)
        req.add_header("authorization", ctx.server.auth)
        self.resp = urllib.request.urlopen(req, timeout=60)
        self.events = []
        self.cond = threading.Condition()
        threading.Thread(target=self._read, daemon=True).start()
        connected = self.wait(1)
        self.id = connected[0]["data"]["stream"] if connected else None

    def _read(self):
        try:
            for raw in self.resp:
                line = raw.decode("utf-8", "replace").rstrip("\n")
                if not line.startswith("data:"):
                    continue
                event = json.loads(line[5:].strip())
                with self.cond:
                    self.events.append({"type": event.get("type"), "data": event.get("data")})
                    self.cond.notify_all()
        except Exception:
            pass

    def wait(self, count, timeout=10):
        deadline = time.time() + timeout
        with self.cond:
            while len(self.events) < count and time.time() < deadline:
                self.cond.wait(0.1)
            return list(self.events[:count])

    def after_connected(self, count, timeout=10):
        """The `count` events after `server.connected` (fewer if they do not come in time)."""
        return self.wait(count + 1, timeout)[1:]

    def close(self):
        try:
            self.resp.close()
        except Exception:
            pass


def post(ctx, label, path, body, record=True):
    status, data = ctx.call(label, "POST", f"{BASE}/{path}", body, record=record)
    return status, data


def db_rows(ctx):
    """The `space` table, epoch included (values over 64 characters shortened)."""
    rows = []
    for path in sorted(glob.glob(os.path.join(ctx.state, "data", "opencode", "*.db"))):
        conn = sqlite3.connect(path)
        try:
            for space, key, value, revision in conn.execute("SELECT space, key, value, revision FROM space ORDER BY space, key"):
                if isinstance(value, str) and len(value) > 64:
                    value = f"<{len(value)} chars>"
                rows.append([space, key, value, revision])
        finally:
            conn.close()
    return rows


@scenario("space243")
def space243_write_sync(ctx):
    """write and sync: revisions per space, heads in first-appearance order, deletes as tombstones (a delete of an
    unset key takes no revision), snapshots, deltas from a cursor, unusable cursors, paged snapshots of 510 keys with
    `next`, the 1 MiB cap and the request checks; the epoch row the server made at start."""
    ctx.set_script([])
    ctx.make_project()
    ctx.start()
    ctx.rec("db.start", db_rows(ctx))
    post(ctx, "write.two-spaces", "write", {"changes": [
        {"space": "app", "key": "draft/1", "value": '{"text":"hi","n":[1,null]}'},
        {"space": "other", "key": "draft/1", "value": "elsewhere"},
    ]})
    _, synced = post(ctx, "sync.snapshots", "sync", {"spaces": [{"space": "app"}, {"space": "other"}, {"space": "empty"}]})
    epoch = synced["pages"][0]["epoch"]
    post(ctx, "write.batch", "write", {"changes": [
        {"space": "app", "key": "draft/2", "value": "3"},
        {"space": "app", "key": "draft/2", "value": "4"},
        {"space": "idle", "key": "never", "value": None},
        {"space": "app", "key": "draft/3", "value": "x"},
        {"space": "app", "key": "draft/3", "value": None},
        {"space": "app", "key": "draft/3", "value": None},
        {"space": "app", "key": "draft/1", "value": None},
    ]})
    post(ctx, "write.nothing", "write", {"changes": [{"space": "app", "key": "missing", "value": None}]})
    for label, cursor in [("delta.1", f"{epoch}.1"), ("delta.head", f"{epoch}.6"), ("ahead", f"{epoch}.99"),
                          ("other-epoch", "another-database.1"), ("unparsed", f"{epoch}.x"),
                          ("too-many-parts", f"{epoch}.1.2.3"), ("continuation", f"{epoch}.0.6"),
                          ("continuation-past-head", f"{epoch}.3.2")]:
        post(ctx, f"sync.{label}", "sync", {"spaces": [{"space": "app", "cursor": cursor}]})
    # 510 keys: a snapshot in pages of 500, writes between them, then a delta.
    post(ctx, "write.big", "write", {"changes": [{"space": "big", "key": f"k{i}", "value": str(i)} for i in range(510)]},
         record=False)
    _, first = post(ctx, "sync.big.1", "sync", {"spaces": [{"space": "big"}]}, record=False)
    page = first["pages"][0]
    ctx.rec("sync.big.1", {k: (len(v) if k == "entries" else v) for k, v in page.items()})
    post(ctx, "write.big.between", "write", {"changes": [{"space": "big", "key": "k0", "value": None},
                                                          {"space": "big", "key": "k505", "value": "new"}]})
    _, second = post(ctx, "sync.big.2", "sync", {"spaces": [{"space": "big", "cursor": page["next"]}]})
    post(ctx, "sync.big.3", "sync", {"spaces": [{"space": "big", "cursor": second["pages"][0]["next"]}]})
    # Several spaces share 500 rows: the ones after it get no page.
    _, shared = post(ctx, "sync.shared", "sync", {"spaces": [{"space": "app"}, {"space": "big"}, {"space": "other"}]},
                     record=False)
    ctx.rec("sync.shared", [{k: (len(v) if k == "entries" else v) for k, v in p.items()} for p in shared["pages"]])

    # The cap counts the UTF-8 bytes of a write's values together, keys aren't counted.
    mib = 1024 * 1024
    for label, changes in [
        ("cap.exact", [{"space": "limit", "key": "c", "value": "x" * mib}]),
        ("cap.multibyte", [{"space": "limit", "key": "c", "value": "x" * (mib - 2)}, {"space": "limit", "key": "d", "value": "é"}]),
        ("cap.over", [{"space": "limit", "key": "c", "value": "x" * (mib - 1)}, {"space": "other-limit", "key": "d", "value": "é"}]),
        ("cap.over-split", [{"space": "limit", "key": "e", "value": "x" * (mib // 2)},
                            {"space": "other-limit", "key": "e", "value": "x" * (mib // 2 + 1)}]),
    ]:
        status, data = post(ctx, label, "write", {"changes": changes}, record=False)
        ctx.rec(label, {"status": status, "body": data})
    post(ctx, "write.max", "write", {"changes": [{"space": "many", "key": "c", "value": str(i)} for i in range(1024)]})
    for label, body in [
        ("empty", {"changes": []}),
        ("too-many", {"changes": [{"space": "many", "key": "c", "value": "1"}] * 1025}),
        ("bad-name", {"changes": [{"space": "a b", "key": "k", "value": "1"}]}),
        ("long-name", {"changes": [{"space": "n" * 129, "key": "k", "value": "1"}]}),
        ("empty-key", {"changes": [{"space": "a", "key": "", "value": "1"}]}),
        ("long-key", {"changes": [{"space": "a", "key": "k" * 1025, "value": "1"}]}),
        ("no-key", {"changes": [{"space": "a", "value": "1"}]}),
        ("number", {"changes": [{"space": "a", "key": "k", "value": 1}]}),
        ("no-value", {"changes": [{"space": "a", "key": "k"}]}),
        ("no-space", {"changes": [{"key": "k", "value": "1"}]}),
        ("no-changes", {}),
    ]:
        post(ctx, f"write.invalid.{label}", "write", body)
    status, _, data = ctx.server.request("POST", f"{BASE}/write", raw_body=b"not json",
                                         headers={"x-opencode-directory": ctx.project})
    ctx.rec("write.invalid.json", {"status": status, "body": data})
    for label, body in [
        ("empty", {"spaces": []}),
        ("too-many", {"spaces": [{"space": f"s{i}"} for i in range(101)]}),
        ("repeated", {"spaces": [{"space": "app"}, {"space": "app", "cursor": "x"}]}),
        ("bad-name", {"spaces": [{"space": "a/b"}]}),
        ("number-cursor", {"spaces": [{"space": "a", "cursor": 1}]}),
    ]:
        post(ctx, f"sync.invalid.{label}", "sync", body)
    _, hundred = post(ctx, "sync.hundred", "sync", {"spaces": [{"space": f"s{i}"} for i in range(100)]}, record=False)
    ctx.rec("sync.hundred", len(hundred["pages"]))
    ctx.rec("db.end", db_rows(ctx))


@scenario("space243")
def space243_streams(ctx):
    """subscribe and unsubscribe: a stream's catch-up from its cursor then live changes of its spaces only, whatever
    its `types`; a stream that follows nothing sees none; replacing a subscription; unsubscribing; a closed or unknown
    stream; repeated spaces; resync for unusable cursors and a catch-up past the 500-row batch."""
    ctx.set_script([])
    ctx.make_project()
    ctx.start()
    plain = EventStream(ctx)
    reader = EventStream(ctx)
    other = EventStream(ctx, "")
    ctx.rec("stream.ids", {"distinct": len({plain.id, reader.id, other.id}) == 3, "length": len(reader.id or "")})
    _, written = post(ctx, "write.1", "write", {"changes": [{"space": "app", "key": "draft/1", "value": "1"}]})
    epoch = written["spaces"][0]["cursor"].rsplit(".", 1)[0]
    post(ctx, "write.2", "write", {"changes": [{"space": "app", "key": "draft/2", "value": "2"}]})
    post(ctx, "subscribe.reader", "subscribe", {"stream": reader.id, "spaces": [{"space": "app", "cursor": f"{epoch}.1"}]})
    ctx.rec("reader.catch-up", reader.after_connected(1))
    post(ctx, "write.other-space", "write", {"changes": [{"space": "elsewhere", "key": "k", "value": "unseen"}]})
    post(ctx, "write.3", "write", {"changes": [{"space": "app", "key": "draft/1", "value": None}]})
    ctx.create_session()
    ctx.rec("reader.live", reader.after_connected(3))
    ctx.rec("plain.events", plain.after_connected(1))
    # The harness's own stream (no `types`) and a third one: subscribed to two spaces, one of them twice.
    post(ctx, "subscribe.other", "subscribe", {"stream": other.id, "spaces": [
        {"space": "app", "cursor": f"{epoch}.2"}, {"space": "elsewhere", "cursor": f"{epoch}.0"}]})
    post(ctx, "subscribe.other.again", "subscribe", {"stream": other.id, "spaces": [{"space": "app", "cursor": f"{epoch}.2"}]})
    post(ctx, "unsubscribe.other", "unsubscribe", {"stream": other.id, "spaces": ["elsewhere", "never"]})
    post(ctx, "write.4", "write", {"changes": [{"space": "app", "key": "draft/4", "value": "4"},
                                               {"space": "elsewhere", "key": "k", "value": "after"}]})
    time.sleep(0.5)
    ctx.rec("other.space-events", [e for e in other.events if (e["type"] or "").startswith("experimental.space")])
    ctx.rec("reader.after", reader.after_connected(4)[3:])

    # Unusable cursors, and a catch-up that does not fit the batch, get resync; live changes still follow.
    post(ctx, "write.fill", "write", {"changes": [{"space": "big", "key": f"k{i}", "value": str(i)} for i in range(501)]},
         record=False)
    resyncs = EventStream(ctx)
    post(ctx, "subscribe.resync", "subscribe", {"stream": resyncs.id, "spaces": [
        {"space": "elsewhere", "cursor": "another-database.0"},
        {"space": "app", "cursor": f"{epoch}.99"},
        {"space": "small", "cursor": f"{epoch}.0.5"},
        {"space": "garbled", "cursor": "x"},
        {"space": "big", "cursor": f"{epoch}.0"},
        {"space": "after", "cursor": f"{epoch}.0"},
    ]})
    post(ctx, "write.after", "write", {"changes": [{"space": "after", "key": "k", "value": "live"}]})
    ctx.rec("resync.events", resyncs.after_connected(7))

    # Errors: an unknown stream, repeated spaces (checked first), too many or no spaces.
    cursor = f"{epoch}.0"
    post(ctx, "subscribe.unknown", "subscribe", {"stream": "not-a-stream", "spaces": [{"space": "app", "cursor": cursor}]})
    post(ctx, "unsubscribe.unknown", "unsubscribe", {"stream": "not-a-stream", "spaces": ["app"]})
    post(ctx, "subscribe.repeated", "subscribe", {"stream": "not-a-stream", "spaces": [
        {"space": "app", "cursor": cursor}, {"space": "app", "cursor": cursor}]})
    post(ctx, "unsubscribe.repeated", "unsubscribe", {"stream": reader.id, "spaces": ["a", "a"]})
    post(ctx, "subscribe.empty", "subscribe", {"stream": reader.id, "spaces": []})
    post(ctx, "subscribe.too-many", "subscribe", {"stream": reader.id, "spaces": [
        {"space": f"s{i}", "cursor": cursor} for i in range(101)]})
    post(ctx, "subscribe.no-cursor", "subscribe", {"stream": reader.id, "spaces": [{"space": "app"}]})
    post(ctx, "unsubscribe.bad-name", "unsubscribe", {"stream": reader.id, "spaces": ["a/b"]})
    post(ctx, "subscribe.hundred", "subscribe", {"stream": reader.id, "spaces": [
        {"space": f"s{i}", "cursor": cursor} for i in range(100)]})
    post(ctx, "unsubscribe.hundred", "unsubscribe", {"stream": reader.id, "spaces": [f"s{i}" for i in range(100)]})

    # A closed stream can no longer be subscribed (asked until it is reported closed, for at most 5 s).
    closed = reader.id
    reader.close()
    deadline = time.time() + 5
    while True:
        status, data = post(ctx, "subscribe.closed", "subscribe",
                            {"stream": closed, "spaces": [{"space": "app", "cursor": cursor}]}, record=False)
        if status != 204 or time.time() > deadline:
            break
        time.sleep(0.1)
    ctx.rec("subscribe.closed", {"status": status, "body": data})
    for stream in (plain, other, resyncs):
        stream.close()


@scenario("space243")
def space243_restart_and_reset(ctx):
    """The epoch and revisions survive a restart, a stream after it catches up from a cursor saved before it, and a
    reset makes every saved cursor unusable."""
    ctx.set_script([])
    ctx.make_project()
    ctx.start()
    post(ctx, "write.before", "write", {"changes": [{"space": "app", "key": "k", "value": "a"},
                                                    {"space": "app", "key": "k", "value": "b"},
                                                    {"space": "app", "key": "gone", "value": "x"}]})
    _, synced = post(ctx, "sync.before", "sync", {"spaces": [{"space": "app"}]})
    epoch = synced["pages"][0]["epoch"]
    post(ctx, "write.tombstone", "write", {"changes": [{"space": "app", "key": "gone", "value": None}]})
    ctx.stop()
    ctx.start()
    _, after = post(ctx, "sync.after-restart", "sync", {"spaces": [{"space": "app", "cursor": f"{epoch}.1"}]})
    ctx.rec("epoch.kept", after["pages"][0]["epoch"] == epoch)
    post(ctx, "write.after-restart", "write", {"changes": [{"space": "app", "key": "j", "value": "c"}]})
    stream = EventStream(ctx)
    post(ctx, "subscribe.saved", "subscribe", {"stream": stream.id, "spaces": [{"space": "app", "cursor": f"{epoch}.3"}]})
    ctx.rec("events", stream.after_connected(2))
    status, data = ctx.call("reset.unauthorized", "POST", f"{BASE}/reset", auth=False, record=False)
    ctx.rec("reset.unauthorized", {"status": status, "body": data})
    ctx.call("reset", "POST", f"{BASE}/reset")
    ctx.call("reset.with-body", "POST", f"{BASE}/reset", {"x": 1})
    _, reset = post(ctx, "sync.after-reset", "sync", {"spaces": [{"space": "app", "cursor": f"{epoch}.4"}]})
    ctx.rec("epoch.replaced", reset["pages"][0]["epoch"] != epoch)
    post(ctx, "subscribe.after-reset", "subscribe", {"stream": stream.id, "spaces": [{"space": "app", "cursor": f"{epoch}.4"}]})
    ctx.rec("events.after-reset", stream.after_connected(3)[2:])
    ctx.rec("db", db_rows(ctx))
    stream.close()
