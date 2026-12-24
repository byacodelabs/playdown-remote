#!/usr/bin/env python3
"""Check chat sync v2 end to end: this script is a phone, talking to the
companion over its WebSocket, with tests/fake_bridge.py behind it.

    python3 tests/ws_check.py <port> <token> <fake dir> [--pair]

Proves: an attach with `have` gets the window from the first turn it lacks,
paging reaches ix 0, a message's `cid` comes back on its turn, a busy chat
answers `ui_ack ok:false why=busy`, an unknown chat `why=gone`, and a message
with a malformed `cid` is not sent. With --pair (needs tests/fake_up.sh, which
gives the companion a stdin in <fake dir>/ctl) it also pairs an app the way
the phone app does and attaches with the app's own token. Standard library
only (no websockets package).
"""
import base64, json, os, socket, struct, sys, time

PORT, TOKEN, FAKE_DIR = int(sys.argv[1]), sys.argv[2], sys.argv[3]


class Ws:
    def __init__(self, path):
        self.s = socket.create_connection(("127.0.0.1", PORT), timeout=10)
        key = base64.b64encode(os.urandom(16)).decode()
        self.s.sendall((f"GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{PORT}\r\nConnection: Upgrade\r\n"
                        f"Upgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {key}\r\n\r\n").encode())
        head = b""
        while not head.endswith(b"\r\n\r\n"):
            head += self.s.recv(1)
        assert b" 101 " in head.split(b"\r\n")[0], head

    def _read(self, n):
        out = b""
        while len(out) < n:
            chunk = self.s.recv(n - len(out))
            if not chunk:
                raise EOFError("closed")
            out += chunk
        return out

    def send(self, obj):
        data = json.dumps(obj).encode()
        mask = os.urandom(4)
        head = bytes([0x81])
        if len(data) < 126:
            head += bytes([0x80 | len(data)])
        elif len(data) < 65536:
            head += bytes([0x80 | 126]) + struct.pack(">H", len(data))
        else:
            head += bytes([0x80 | 127]) + struct.pack(">Q", len(data))
        self.s.sendall(head + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(data)))

    def recv(self, timeout):
        self.s.settimeout(timeout)
        try:
            b0, b1 = self._read(2)
        except socket.timeout:
            return None
        n = b1 & 0x7F
        if n == 126:
            n = struct.unpack(">H", self._read(2))[0]
        elif n == 127:
            n = struct.unpack(">Q", self._read(8))[0]
        data = self._read(n)
        if b0 & 0x0F != 1:
            return self.recv(timeout)
        return json.loads(data)

    def wait(self, pred, timeout=5.0, what="a frame"):
        end = time.time() + timeout
        while time.time() < end:
            ev = self.recv(max(0.05, end - time.time()))
            if ev is not None and pred(ev):
                return ev
        raise AssertionError(f"timed out waiting for {what}")

    def quiet(self, pred, secs):
        """True when nothing matching comes for `secs`."""
        end = time.time() + secs
        while time.time() < end:
            ev = self.recv(max(0.05, end - time.time()))
            if ev is not None and pred(ev):
                return False
        return True


def ok(msg):
    print("PASS", msg, flush=True)


phone = Ws(f"/ws?token={TOKEN}")
hello = phone.wait(lambda e: e.get("ev") == "hello", what="hello")
assert hello["proto"] == 3, hello
ok(f"hello proto={hello['proto']}")

# 1. A phone with an empty store: the whole window, every turn with ix and h.
phone.send({"op": "ui_attach", "id": "c1", "v": 2, "have": []})
ui = phone.wait(lambda e: e.get("ev") == "ui" and e.get("id") == "c1", what="ui c1")
n, win = ui["n"], ui["win"]
ixs = [t["ix"] for t in ui["turns"]]
assert n == 230 and len(win) == 50 and ixs == list(range(180, 230)), (n, len(win), ixs[:3])
assert all("h" in t for t in ui["turns"]) and ui["meta"]["sid"]
ok(f"v2 attach, empty have: n={n}, {len(ui['turns'])} turns ix {ixs[0]}..{ixs[-1]}, win={len(win)}")

# 2. Attach again holding all but two turns, and one with a stale hash:
#    the window comes back from the first of those on (ix 200), with `from`
#    saying where, so an older phone on the same companion stays right.
have = [p for p in win if p[0] not in (200, 229)]
have = [[ix, "stale" if ix == 210 else h] for ix, h in have]
phone.send({"op": "ui_attach", "id": "c1", "v": 2, "have": have})
ui = phone.wait(lambda e: e.get("ev") == "ui" and e.get("id") == "c1", what="ui diff")
got = [t["ix"] for t in ui["turns"]]
assert got == list(range(200, 230)) and ui["from"] == 20 and ui["offset"] == 180, (got[:3], ui["from"])
ok(f"v2 attach diff: have {len(have)} pairs -> got ix {got[0]}..{got[-1]} (from={ui['from']})")
# Holding all of it: no turns, still n and win.
phone.send({"op": "ui_attach", "id": "c1", "v": 2, "have": win})
ui0 = phone.wait(lambda e: e.get("ev") == "ui" and e.get("id") == "c1", what="ui nothing new")
assert ui0["turns"] == [] and ui0["n"] == 230 and len(ui0["win"]) == 50, ui0["turns"][:1]
ok("v2 attach holding everything: no turns, n and win only")

# 3. Paging to the top: 50 at a time, then an empty page at ix 0.
store = {t["ix"]: t["h"] for t in ui["turns"]}
store.update({ix: h for ix, h in win})
lowest, pages = min(store), 0
while True:
    phone.send({"op": "ui_page", "id": "c1", "before": lowest, "n": 50, "have": []})
    page = phone.wait(lambda e: e.get("ev") == "ui_page" and e.get("id") == "c1" and e.get("before") == lowest, what="ui_page")
    assert page["n"] == 230 and page["from"] == max(0, lowest - 50), page.get("from")
    if not page["turns"]:
        assert lowest == 0
        break
    pages += 1
    for t in page["turns"]:
        store[t["ix"]] = t["h"]
    lowest = min(t["ix"] for t in page["turns"])
assert sorted(store) == list(range(230)), len(store)
ok(f"paging: {pages} pages, store holds ix 0..229, before=0 -> empty page")

# 4. A message with a cid: its turn comes back carrying it, then the reply.
cid = f"cid-{int(time.time() * 1000)}"
phone.send({"op": "ui_send", "id": "c1", "text": "hello from the check", "cid": cid})
t0 = time.time()
mine = lambda e: e.get("ev") == "ui" and e.get("id") == "c1" and any(t.get("cid") == cid for t in e["turns"])
ui = phone.wait(mine, what="the turn with our cid")
echo_ms = int((time.time() - t0) * 1000)
turn = next(t for t in ui["turns"] if t.get("cid") == cid)
assert turn["u"] == "hello from the check" and turn["ix"] == 230 and ui["n"] == 231
done = phone.wait(lambda e: mine(e) and any(t.get("cid") == cid and t["d"] for t in e["turns"]), what="the reply")
reply = next(t for t in done["turns"] if t.get("cid") == cid)
ok(f"cid echo: turn ix {turn['ix']} with cid after {echo_ms} ms, reply rows={len(reply['rows'])}")

# 5. The same cid again (a retry after a lost connection): never sent twice.
phone.send({"op": "ui_send", "id": "c1", "text": "hello from the check", "cid": cid})
assert phone.quiet(lambda e: e.get("ev") == "ui" and e.get("id") == "c1" and e.get("n", 0) > 231, 1.5)
ok("repeated cid ignored: no new turn")

# 6. Busy: the message is refused with a reason.
open(os.path.join(FAKE_DIR, "cmd"), "w").write("busy on")
time.sleep(1.0)
cid2 = cid + "-busy"
phone.send({"op": "ui_send", "id": "c1", "text": "while busy", "cid": cid2})
nack = phone.wait(lambda e: e.get("ev") == "ui_ack" and e.get("cid") == cid2, what="ui_ack busy")
assert nack == {"ev": "ui_ack", "id": "c1", "cid": cid2, "ok": False, "why": "busy"}, nack
open(os.path.join(FAKE_DIR, "cmd"), "w").write("busy off")
time.sleep(1.0)
ok(f"busy ack: {json.dumps(nack)}")

# 6b. A chat that does not exist: answered "gone". A malformed cid: not sent.
phone.send({"op": "ui_send", "id": "nope", "text": "hi", "cid": cid + "-gone"})
gone = phone.wait(lambda e: e.get("ev") == "ui_ack" and e.get("cid") == cid + "-gone", what="ui_ack gone")
assert gone["why"] == "gone" and gone["ok"] is False, gone
phone.send({"op": "ui_send", "id": "c1", "text": "bad id", "cid": "has space"})
assert phone.quiet(lambda e: e.get("ev") == "ui" and e.get("id") == "c1" and e.get("n", 0) > 231, 1.5)
ok("gone ack, and a malformed cid is not sent")

# 7. The streaming chat: new turns keep coming, each with n and win.
phone.send({"op": "ui_attach", "id": "c2", "v": 2, "have": []})
first = phone.wait(lambda e: e.get("ev") == "ui" and e.get("id") == "c2", what="ui c2")
grew = phone.wait(lambda e: e.get("ev") == "ui" and e.get("id") == "c2" and e["n"] > first["n"], timeout=12, what="a streamed turn")
ok(f"streaming chat: n {first['n']} -> {grew['n']}, win={len(grew['win'])}")

if "--pair" in sys.argv:
    import threading, urllib.request
    ctl, out = os.path.join(FAKE_DIR, "ctl"), os.path.join(FAKE_DIR, "out.jsonl")

    def supervisor(pred, timeout=10):
        end = time.time() + timeout
        while time.time() < end:
            for line in open(out):
                ev = json.loads(line)
                if pred(ev):
                    return ev
            time.sleep(0.2)
        raise AssertionError("no such line from the companion")

    open(ctl, "a").write(json.dumps({"cmd": "pair", "open": True}) + "\n")
    code = supervisor(lambda e: e.get("event") == "pairing" and e.get("open"))["app"]["code"]
    answer = {}

    def ask():
        body = json.dumps({"code": code, "deviceName": "ws_check", "platform": "test", "nonce": os.urandom(16).hex()}).encode()
        req = urllib.request.Request(f"http://127.0.0.1:{PORT}/pair", body, {"content-type": "application/json"})
        answer.update(json.loads(urllib.request.urlopen(req, timeout=30).read()))
    asking = threading.Thread(target=ask)
    asking.start()
    pid = supervisor(lambda e: e.get("event") == "request" and e.get("name") == "ws_check" and "confirm" in e)["pid"]
    open(ctl, "a").write(json.dumps({"cmd": "decide", "pid": pid, "approve": True, "access": "full"}) + "\n")
    asking.join(30)
    app = Ws(f"/ws?dt={answer['token']}")
    assert app.wait(lambda e: e.get("ev") == "hello")["device"] == "ws_check"
    app.send({"op": "ui_attach", "id": "c1", "v": 2, "have": []})
    ui = app.wait(lambda e: e.get("ev") == "ui" and e.get("id") == "c1", what="ui c1 for the app")
    ok(f"paired app (token kept in {FAKE_DIR}/devices.json): attach gave {len(ui['turns'])} turns, n={ui['n']}")
print("ALL PASS", flush=True)
