#!/usr/bin/env python3
"""Check chat sync v2 end to end: this script is a phone, talking to the
companion over its WebSocket, with tests/fake_bridge.py behind it.

    python3 tests/ws_check.py <port> <token> <fake dir> [--pair] [--sessions] [--chat] [--terminal] [--files] [--meters]

Proves: an attach with `have` gets the window from the first turn it lacks,
paging reaches ix 0, a message's `cid` comes back on its turn, a busy chat
answers `ui_ack ok:false why=busy`, an unknown chat `why=gone`, and a message
with a malformed `cid` is not sent. With --pair (needs tests/fake_up.sh, which
gives the companion a stdin in <fake dir>/ctl) it also pairs an app the way
the phone app does and attaches with the app's own token; on a companion with
proto 4 it then checks `addrs` (in `hello` and `/info?dt=`), the `bye` frame
when the device's access changes, and that the app can forget itself
(`POST /unpair`). With --sessions (needs tests/fake_up.sh and a companion
with proto 5) it checks wave 2 of playdown-mobile: `hello.playdown` and
`hello.home`, the session extras (`pv`, `wf`, `since`, `agent`, workspace
`branch`), the fake's `status`/`pend`/`wf`/`history` commands, `ui_history`
with `ws`/`cwd`/`q`/`find`/paging, `ui_open` with `title`/`resume`, `open`
with `agent`, `rename`/`close` on chats, `list_dir` and the view-only rules,
and last that stopping the fake Playdown is told (`{"ev":"playdown","up":false}`,
no lists for a newcomer) and that it comes back (the fake is started again,
its new pid in <fake dir>/fake.pid). With --chat it checks the chat fixtures
of wave 3 (FB-6: days, costs, plan/err/off rows, bg labels, meta.bg/wfs,
pictures and ui_pic, ui_effort, bg/thumbs/pics/steps/nack commands, ui_send
file limits, `readonly` from the companion); with --terminal (proto 6) the
terminal fixtures (FB-7) and the companion's `detach` and one replay per
attach (S-C8, S-C9). With --files (wave 4: FB-8 and S-C10) it pairs a full
and a view-only app and checks the fixture project (git_status marks and
branch, list_dir, list_dir_tree skip list, stat, read errors, the `edit`
command and a stamped save's conflict, git_head_content, a picture, search
caps, create/rename/delete to .trash/import rules, fs_watch replace and
fs_unwatch, the view-only rules); with --meters (wave 5: FB-9 and S-C10)
sys_sample (null first, `meter`, `pressure`), top_processes (by, limit,
`procs`), kill_process errors and Force, agent_providers, agent_meters,
limits, agent_login and meta.ctx/t0. Standard library only (no websockets package).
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
assert hello["proto"] >= 3, hello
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

import threading, urllib.error, urllib.request
ctl, out = os.path.join(FAKE_DIR, "ctl"), os.path.join(FAKE_DIR, "out.jsonl")


def supervisor(pred, timeout=10, after=0):
    """The first line from the companion matching `pred`, past line `after`."""
    end = time.time() + timeout
    while time.time() < end:
        for line in open(out).readlines()[after:]:
            ev = json.loads(line)
            if pred(ev):
                return ev
        time.sleep(0.2)
    raise AssertionError("no such line from the companion")


def pair_app(name, access="full"):
    """Pair an app the way the phone app does; the answer to /pair."""
    after = len(open(out).readlines())
    seen = {e.get("pid") for e in map(json.loads, open(out)) if e.get("event") == "request"}
    open(ctl, "a").write(json.dumps({"cmd": "pair", "open": True}) + "\n")
    code = supervisor(lambda e: e.get("event") == "pairing" and e.get("open"), after=after)["app"]["code"]
    answer = {}

    def ask():
        body = json.dumps({"code": code, "deviceName": name, "platform": "test", "nonce": os.urandom(16).hex()}).encode()
        req = urllib.request.Request(f"http://127.0.0.1:{PORT}/pair", body, {"content-type": "application/json"})
        answer.update(json.loads(urllib.request.urlopen(req, timeout=30).read()))
    asking = threading.Thread(target=ask)
    asking.start()
    pid = supervisor(lambda e: e.get("event") == "request" and e.get("name") == name and "confirm" in e
                     and e.get("pid") not in seen)["pid"]
    open(ctl, "a").write(json.dumps({"cmd": "decide", "pid": pid, "approve": True, "access": access}) + "\n")
    asking.join(30)
    assert answer.get("token"), answer
    return answer


if "--pair" in sys.argv:
    answer = pair_app("ws_check")
    app = Ws(f"/ws?dt={answer['token']}")
    app_hello = app.wait(lambda e: e.get("ev") == "hello")
    assert app_hello["device"] == "ws_check"
    app.send({"op": "ui_attach", "id": "c1", "v": 2, "have": []})
    ui = app.wait(lambda e: e.get("ev") == "ui" and e.get("id") == "c1", what="ui c1 for the app")
    ok(f"paired app (token kept in {FAKE_DIR}/devices.json): attach gave {len(ui['turns'])} turns, n={ui['n']}")

    if app_hello["proto"] >= 4:
        token, dev = answer["token"], answer["deviceId"]
        base = f"http://127.0.0.1:{PORT}"
        get = lambda path: json.loads(urllib.request.urlopen(base + path, timeout=10).read())

        # S-C2: where to find the computer now, in the /pair answer, hello and /info?dt=.
        addrs = app_hello["addrs"]
        assert addrs and all(set(a) == {"addr", "kind"} and a["kind"] in ("lan", "tailscale", "https") for a in addrs), addrs
        assert answer["addrs"] == addrs, (answer["addrs"], addrs)
        assert get(f"/info?dt={token}")["addrs"] == addrs
        assert "addrs" not in get("/info") and "addrs" not in get("/info?dt=nope")
        ok(f"addrs in /pair, hello and /info?dt= (not in plain /info): {[a['addr'] + ' ' + a['kind'] for a in addrs]}")

        # S-C5: the access changes on the computer: told why, then back in the new mode.
        open(ctl, "a").write(json.dumps({"cmd": "access", "id": dev, "access": "view"}) + "\n")
        bye = app.wait(lambda e: e.get("ev") == "bye", what="bye after the access change")
        assert bye == {"ev": "bye", "why": "access", "access": "view"}, bye
        app = Ws(f"/ws?dt={token}")
        assert app.wait(lambda e: e.get("ev") == "hello")["view_only"] is True
        ok(f"access change: {json.dumps(bye)}, reconnect has view_only=true")

        # S-C1: the app forgets itself; its open connection is told, the token is dead.
        req = urllib.request.Request(base + "/unpair", json.dumps({"dt": token}).encode(), {"content-type": "application/json"})
        assert urllib.request.urlopen(req, timeout=10).status == 204
        bye = app.wait(lambda e: e.get("ev") == "bye", what="bye after unpair")
        assert bye == {"ev": "bye", "why": "unpaired"}, bye
        try:
            urllib.request.urlopen(f"{base}/auth?dt={token}", timeout=10)
            raise AssertionError("the token still works")
        except urllib.error.HTTPError as e:
            assert e.code == 401, e.code
        assert dev not in open(os.path.join(FAKE_DIR, "devices.json")).read()
        ok("POST /unpair: 204, bye unpaired, /auth 401, gone from devices.json")


def fake_cmd(line):
    path = os.path.join(FAKE_DIR, "cmd")
    end = time.time() + 5
    while os.path.exists(path) and time.time() < end:  # the last one not read yet
        time.sleep(0.1)
    open(path, "w").write(line)


def rows_of(ev):
    return {r["id"]: r for r in ev["sessions"]}


def sessions_where(ws, pred, timeout=5.0, what="a sessions frame"):
    return ws.wait(lambda e: e.get("ev") == "sessions" and pred(rows_of(e)), timeout, what)


def history(ws, req, timeout=5.0):
    ws.send({"op": "ui_history", **req})
    return ws.wait(lambda e: e.get("ev") == "ui_history" and e.get("q") == req.get("q"), timeout, f"ui_history {req}")


def rpc(ws, rid, cmd, args):
    ws.send({"op": "rpc", "rid": rid, "cmd": cmd, "args": args})
    return ws.wait(lambda e: e.get("ev") == "rpc_result" and e.get("rid") == rid, 5, f"rpc {cmd}")


if "--sessions" in sys.argv:
    assert hello["proto"] >= 5, f"--sessions needs a companion with proto 5, this one has {hello['proto']}"
    root = FAKE_DIR.rstrip("/")
    # A fresh connection, so the lists come right after hello.
    s1 = Ws(f"/ws?token={TOKEN}")
    h1 = s1.wait(lambda e: e.get("ev") == "hello")
    assert h1["playdown"] is True and isinstance(h1.get("home"), str) and h1["home"].startswith("/"), h1
    ok(f"hello: playdown={h1['playdown']} home={h1['home']}")
    first = s1.wait(lambda e: e.get("ev") == "sessions", what="sessions")
    spaces = s1.wait(lambda e: e.get("ev") == "workspaces", what="workspaces")
    rows = rows_of(first)
    assert all(isinstance(r.get("since"), int) for r in rows.values()), rows
    assert rows["t4"]["ws"] == "win-2" and rows["t4"].get("agent") is True and "agent" not in rows["t1"], rows["t4"]
    assert rows["c1"]["status"] == "blocked" and rows["c1"]["pv"] == {"r": "p1", "n": "Bash", "v": "Run", "d": "cargo test", "cmd": "cargo test --lib cart"}, rows["c1"]
    branches = {w["ws"]: w.get("branch") for w in spaces["workspaces"]}
    assert branches.get("main") == "main" and branches.get("win-1") == "feat/projects" and branches.get("win-2") is None, branches
    ok(f"rows: since on all, t4 agent in win-2, c1 pv={json.dumps(rows['c1']['pv'])}, branches={branches}")

    # FB-2: status <id> <st>, within a second.
    t0 = int(time.time() * 1000)
    fake_cmd("status t1 blocked")
    ev = sessions_where(s1, lambda r: r["t1"]["status"] == "blocked", 2.0, "t1 blocked")
    assert ev and rows_of(ev)["t1"]["since"] >= t0 - 1000
    fake_cmd("status t1 done")
    sessions_where(s1, lambda r: r["t1"]["status"] == "done", 2.0, "t1 done")
    fake_cmd("status t1 idle")
    sessions_where(s1, lambda r: r["t1"]["status"] == "idle", 2.0, "t1 idle")
    ok("status t1 blocked/done/idle: each in a sessions frame within 2 s, since moved")
    # The streaming chat flips working -> done by itself.
    sessions_where(s1, lambda r: r["c2"]["status"] == "working", 12, "c2 working")
    sessions_where(s1, lambda r: r["c2"]["status"] == "done", 8, "c2 done")
    ok("c2 streamer: working -> done in the lists")

    # FB-3: pend <chat> <kind>.
    fake_cmd("pend c1 question")
    pv = sessions_where(s1, lambda r: r["c1"].get("pv", {}).get("n") == "AskUserQuestion", what="pend question")
    pv = rows_of(pv)["c1"]["pv"]
    assert len(pv["q"]) == 1 and pv["q"][0]["q"] == "Ship 1.0.1 to the store?" and "cmd" not in pv, pv
    fake_cmd("pend c1 question2")
    s1.send({"op": "ui_attach", "id": "c1", "v": 2, "have": []})
    ui = s1.wait(lambda e: e.get("ev") == "ui" and e.get("id") == "c1" and e["pending"] and len(e["pending"][0].get("q", [])) == 2, what="two questions")
    assert [q["m"] for q in ui["pending"][0]["q"]] == [False, True], ui["pending"]
    fake_cmd("pend c1 plan")
    ev = sessions_where(s1, lambda r: r["c1"].get("pv", {}).get("plan") is True, what="pend plan")
    fake_cmd("pend c1 bash")
    ev = sessions_where(s1, lambda r: r["c1"].get("pv", {}).get("n") == "Bash", what="pend bash")
    req = rows_of(ev)["c1"]["pv"]["r"]
    ok(f"pend question (pv.q 1 of 1) / question2 (2 in ui, one multi-select) / plan (pv.plan) / bash (req {req})")
    s1.send({"op": "ui_allow", "id": "c1", "req": "p1"})
    assert s1.quiet(lambda e: e.get("ev") == "sessions" and rows_of(e)["c1"]["status"] != "blocked", 1.5), "a stale req changed c1"
    s1.send({"op": "ui_allow", "id": "c1", "req": req})
    sessions_where(s1, lambda r: r["c1"]["status"] == "working" and "pv" not in r["c1"], 1.5, "c1 out of Needs you")
    sessions_where(s1, lambda r: r["c1"]["status"] == "done", 4, "c1 done")
    ok(f"ui_allow stale req ignored; req {req}: c1 working within 1 s, then done")
    s1.send({"op": "ui_detach", "id": "c1"})

    fake_cmd("wf c2 on")
    ev = sessions_where(s1, lambda r: "wf" in r["c2"], what="wf on")
    wf = rows_of(ev)["c2"]["wf"]
    assert wf["nm"] == "ship-release" and (wf["cur"], wf["of"]) == (3, 7) and 62 * 60_000 <= wf["el"] < 64 * 60_000, wf
    fake_cmd("wf c2 off")
    sessions_where(s1, lambda r: "wf" not in r["c2"], what="wf off")
    ok(f"wf c2 on: {json.dumps(wf)}; off")

    # FB-4: ui_history.
    h = history(s1, {"ws": "main", "q": "h1"})
    assert h["ws"] == "main" and h["cwd"] == f"{root}/proj" and len(h["sessions"]) == 60 and h["more"] is True, (h["cwd"], len(h["sessions"]))
    assert all({"id", "t", "p", "m", "sz", "rid", "f", "c", "br"} <= set(r) for r in h["sessions"]), h["sessions"][0]
    assert h["sessions"][1]["rid"] == "c1" and h["sessions"][1]["c"] == 142, h["sessions"][1]
    h2 = history(s1, {"ws": "main", "q": "h1b", "before": h["sessions"][-1]["m"]})
    ids = [r["id"] for r in h["sessions"] + h2["sessions"]]
    assert len(h2["sessions"]) == 15 and h2["more"] is False and len(set(ids)) == 75, (len(h2["sessions"]), len(set(ids)))
    ms = [r["m"] for r in h["sessions"] + h2["sessions"]]
    assert ms == sorted(ms, reverse=True)
    ok(f"ui_history main: 60 + 15 rows (before={h['sessions'][-1]['m']}), q/ws/cwd echoed, f/c/br on rows, rid c1")
    assert len(history(s1, {"ws": "win-1", "q": "h2"})["sessions"]) == 3
    side = history(s1, {"cwd": f"{root}/code/side-project", "q": "h3"})
    assert side["ws"] is None and side["cwd"] == f"{root}/code/side-project" and len(side["sessions"]) == 4, side
    found = history(s1, {"ws": "main", "q": "h4", "find": "heap profile"})["sessions"]
    assert found and all(r["t"].startswith("Track down a memory leak") for r in found), [r["t"] for r in found]
    s1.send({"op": "ui_history", "ws": "win-9", "q": "h5"})
    assert s1.quiet(lambda e: e.get("ev") == "ui_history" and e.get("q") == "h5", 2.0)
    fake_cmd("history off")
    time.sleep(0.8)
    s1.send({"op": "ui_history", "ws": "main", "q": "h6"})
    assert s1.quiet(lambda e: e.get("ev") == "ui_history" and e.get("q") == "h6", 2.0)
    fake_cmd("history on")
    time.sleep(0.8)
    ok(f"ui_history win-1: 3, cwd side-project: 4 (ws null), find 'heap profile': {len(found)} (body only), unknown ws and 'history off': no answer")

    # FB-4: ui_open title / resume, open agent; FB-5: rename / close on chats.
    s1.send({"op": "sessions"})
    have = set(rows_of(s1.wait(lambda e: e.get("ev") == "sessions", what="sessions")))
    s1.send({"op": "ui_open", "ws": "win-1", "title": "From the check"})
    ev = sessions_where(s1, lambda r: any(i not in have and x.get("title") == "From the check" and x["ws"] == "win-1" for i, x in r.items()), 4, "the new chat")
    new_chat = next(i for i, x in rows_of(ev).items() if i not in have and x.get("kind") == "claude-ui")
    s1.send({"op": "ui_open", "resume": h["sessions"][1]["id"]})
    assert s1.quiet(lambda e: e.get("ev") == "sessions" and len(rows_of(e)) > len(have) + 1, 1.5), "resuming an open chat opened another"
    s1.send({"op": "ui_open", "ws": "main", "resume": h["sessions"][0]["id"]})
    ev = sessions_where(s1, lambda r: any(x.get("title") == h["sessions"][0]["t"] and i not in have for i, x in r.items()), 4, "the resumed chat")
    resumed = next(i for i, x in rows_of(ev).items() if x.get("title") == h["sessions"][0]["t"] and i not in have)
    assert history(s1, {"ws": "main", "q": "h7", "limit": 1})["sessions"][0]["rid"] == resumed
    ok(f"ui_open title -> {new_chat} in win-1; resume of c1's session focuses it; resume of another -> {resumed} (its rid now)")
    s1.send({"op": "open", "ws": "win-2", "agent": True})
    ev = sessions_where(s1, lambda r: any(x.get("agent") is True and x["ws"] == "win-2" and i not in have for i, x in r.items()), 4, "the agent terminal")
    agent_term = next(i for i, x in rows_of(ev).items() if x.get("agent") is True and i not in have)
    s1.send({"op": "open", "ws": "main"})
    ev = sessions_where(s1, lambda r: any(i not in have and i.startswith("t") and "agent" not in x for i, x in r.items()), 4, "the shell")
    shell = next(i for i, x in rows_of(ev).items() if i not in have and i.startswith("t") and "agent" not in x)
    ok(f"open agent:true -> {agent_term} (agent true), open -> {shell}")
    s1.send({"op": "rename", "id": new_chat, "name": "  Renamed\n chat  "})
    sessions_where(s1, lambda r: r.get(new_chat, {}).get("custom") == "Renamed chat", what="chat renamed")
    s1.send({"op": "rename", "id": new_chat, "name": ""})
    sessions_where(s1, lambda r: new_chat in r and "custom" not in r[new_chat], what="chat name back")
    for i in (new_chat, resumed, agent_term, shell):
        s1.send({"op": "close", "id": i})
    sessions_where(s1, lambda r: not {new_chat, resumed, agent_term, shell} & set(r), what="all four closed")
    ok("rename a chat (cleaned to 'Renamed chat', empty restores), close chats and terminals")

    # S-C10 + list_dir, with a full and a view-only app.
    full_ans, view_ans = pair_app("ws_check full", "full"), pair_app("ws_check view", "view")
    full, view = Ws(f"/ws?dt={full_ans['token']}"), Ws(f"/ws?dt={view_ans['token']}")
    full.wait(lambda e: e.get("ev") == "hello")
    assert view.wait(lambda e: e.get("ev") == "hello")["view_only"] is True
    res = rpc(full, 1, "list_dir", {"path": root})
    assert res["ok"], res
    names = [e["name"] for e in res["result"]]
    proj = next(e for e in res["result"] if e["name"] == "proj")
    assert proj["is_dir"] and proj["items"] >= 1 and isinstance(proj["mtime"], int) and "code" in names, res["result"][:3]
    dirs = [e["is_dir"] for e in res["result"]]
    assert dirs == sorted(dirs, reverse=True), "folders first"
    readme = next(e for e in rpc(full, 2, "list_dir", {"path": f"{root}/proj"})["result"] if e["name"] == "README.md")
    assert readme["is_dir"] is False and readme["size"] > 0 and readme["path"] == f"{root}/proj/README.md", readme
    no = rpc(view, 3, "list_dir", {"path": root})
    assert (no["ok"], no["error"]) == (False, "outside the folders open in Playdown"), no
    assert rpc(view, 4, "list_dir", {"path": f"{root}/proj"})["ok"]
    assert rpc(full, 5, "list_dir", {"path": "proj"})["error"] == "the folder must be a full path"
    ok(f"list_dir: home has {len(names)} entries (folders first), proj/README.md size {readme['size']}; view-only refused outside the open folders")
    refused = history(view, {"cwd": f"{root}/code/side-project", "q": "v1"})
    assert refused == {"ev": "ui_history", "q": "v1", "cwd": f"{root}/code/side-project", "sessions": [], "error": "this device is view-only"}, refused
    assert len(history(view, {"ws": "win-1", "q": "v2"})["sessions"]) == 3
    assert len(history(full, {"cwd": f"{root}/code/notes", "q": "v3"})["sessions"]) == 4
    ok("ui_history cwd: refused by the companion for view-only, answered for full; ws for view-only")
    for a in (full_ans, view_ans):
        req = urllib.request.Request(f"http://127.0.0.1:{PORT}/unpair", json.dumps({"dt": a["token"]}).encode(), {"content-type": "application/json"})
        assert urllib.request.urlopen(req, timeout=10).status == 204

    # S-C4: Playdown goes away and comes back.
    import signal, subprocess
    pid_file = os.path.join(FAKE_DIR, "fake.pid")
    os.kill(int(open(pid_file).read()), signal.SIGTERM)
    s1.wait(lambda e: e == {"ev": "playdown", "up": False}, 5, "playdown up:false")
    late = Ws(f"/ws?token={TOKEN}")
    lh = late.wait(lambda e: e.get("ev") == "hello")
    assert lh["playdown"] is False, lh
    assert late.quiet(lambda e: e.get("ev") in ("sessions", "workspaces"), 1.0), "a newcomer got the lists of a Playdown that is gone"
    ok("fake Playdown stopped: up:false to everyone, a newcomer has playdown=false and no lists")
    here = os.path.dirname(os.path.abspath(__file__))
    log = open(os.path.join(FAKE_DIR, "fake.log"), "a")
    proc = subprocess.Popen([sys.executable, os.path.join(here, "fake_bridge.py"), os.path.join(FAKE_DIR, "b.sock")],
                            stdout=log, stderr=log, stdin=subprocess.DEVNULL, start_new_session=True)
    open(pid_file, "w").write(f"{proc.pid}\n")
    for w in (s1, late):
        w.wait(lambda e: e == {"ev": "playdown", "up": True}, 8, "playdown up:true")
        w.wait(lambda e: e.get("ev") == "sessions", 5, "sessions again")
    ok(f"fake Playdown started again (pid {proc.pid} in fake.pid): up:true, then the lists")

def log_mark():
    """Where fake.log ends now: `log_wait` looks only past it."""
    return os.path.getsize(os.path.join(FAKE_DIR, "fake.log"))


def log_wait(mark, needle, timeout=5.0):
    end = time.time() + timeout
    while time.time() < end:
        with open(os.path.join(FAKE_DIR, "fake.log"), errors="replace") as f:
            f.seek(mark)
            for line in f:
                if needle in line:
                    return line.strip()
        time.sleep(0.1)
    raise AssertionError(f"fake.log has no line with {needle!r}")


def log_has(mark, needle):
    with open(os.path.join(FAKE_DIR, "fake.log"), errors="replace") as f:
        f.seek(mark)
        return any(needle in line for line in f)


def turn_of(ui, k):
    return next(t for t in ui["turns"] if t["k"] == k)


def rows_deep(rows):
    for r in rows or []:
        yield r
        yield from rows_deep(r.get("kids"))


if "--chat" in sys.argv:
    # FB-6, the chat fixtures of wave 3. Run on a fake that was just started.
    c = Ws(f"/ws?token={TOKEN}")
    c.wait(lambda e: e.get("ev") == "hello")
    c.send({"op": "ui_attach", "id": "c1", "v": 2, "have": []})
    ui = c.wait(lambda e: e.get("ev") == "ui" and e.get("id") == "c1", what="ui c1")
    meta = ui["meta"]
    assert ["xhigh", "Extra high"] in meta["levels"] and meta["effort"] is None and meta["ultraOk"] is True, meta["levels"]
    by_ix = {t["ix"]: t for t in ui["turns"]}
    ids = {r.get("id"): r for t in ui["turns"] for r in rows_deep(t.get("rows"))}
    assert [b["id"] for b in meta["bg"]] == ["bg-ag1", "bg-cmd1"] and all(b["id"] in ids for b in meta["bg"]), meta["bg"]
    assert all(b["el"] % 5000 == 0 and b["el"] > 0 for b in meta["bg"]), meta["bg"]
    assert meta["wfs"][0]["id"] == "wf222" and ids["wf222"]["wf"]["st"] == "running", meta["wfs"]
    plan = [r for r in by_ix[220]["rows"] if r.get("n") == "ExitPlanMode"]
    errs = [r for r in by_ix[220]["rows"] if r.get("s") == "err"]
    assert plan and plan[0]["plan"].startswith("## Plan") and len(errs) == 2, by_ix[220]["rows"]
    bg = [r for r in by_ix[221]["rows"] if r.get("bg")]
    assert {r["bg"] for r in bg} == {"running", "stopped", "no result", "failed", "done"}, [r["bg"] for r in bg]
    assert {r["s"] for r in bg} == {"run", "off", "err", "ok"} and ids["bg-ag1"]["now"] == "Reading src/cart.rs", bg
    assert ids["bg-ag1"]["kids"], ids["bg-ag1"]
    costs = [t["cost"] for t in ui["turns"] if "cost" in t]
    assert len(costs) > 30 and costs == sorted(costs) and meta["cost"] == costs[-1], costs[-3:]
    days = sorted({time.strftime("%Y-%m-%d", time.localtime(t["ts"] / 1000)) for t in ui["turns"]})
    assert len(days) >= 3, days
    last = turn_of(ui, "c1-last")
    assert last["i"] == 2 and len(last["ims"]) == 2 and all(u.startswith("data:image/png;base64,") for u in last["ims"]), last["i"]
    ok(f"c1 fixtures: levels with xhigh, meta.bg {[b['id'] for b in meta['bg']]}, wfs wf222 running, plan + 2 err rows, "
       f"bg labels {sorted({r['bg'] for r in bg})}, costs up to {costs[-1]}, days {days}, c1-last 2 pictures")

    # Pictures: n=1 is big, an unknown one is not answered, nor any with `pics off`.
    c.send({"op": "ui_pic", "id": "c1", "k": "c1-last", "n": 1})
    big = c.wait(lambda e: e.get("ev") == "ui_pic" and e.get("n") == 1, 15, "ui_pic n=1")
    raw = base64.b64decode(big["data"])
    assert big["mime"] == "image/png" and raw[:8] == b"\x89PNG\r\n\x1a\n" and len(big["data"]) > 500_000, len(big["data"])
    assert struct.unpack(">II", raw[16:24]) == (1600, 1200)
    c.send({"op": "ui_pic", "id": "c1", "k": "c1-last", "n": 0})
    small = c.wait(lambda e: e.get("ev") == "ui_pic" and e.get("n") == 0, 5, "ui_pic n=0")
    assert struct.unpack(">II", base64.b64decode(small["data"])[16:24]) == (320, 200)
    c.send({"op": "ui_pic", "id": "c1", "k": "c1-last", "n": 7})
    assert c.quiet(lambda e: e.get("ev") == "ui_pic", 1.5), "an unknown picture was answered"
    fake_cmd("pics off")
    time.sleep(0.8)
    c.send({"op": "ui_pic", "id": "c1", "k": "c1-last", "n": 0})
    assert c.quiet(lambda e: e.get("ev") == "ui_pic", 2.0), "pics off still answered"
    fake_cmd("pics on")
    fake_cmd("steps off")
    time.sleep(0.8)
    c.send({"op": "ui_steps", "id": "c1", "tool": "wf222", "agent": "a222-2"})
    assert c.quiet(lambda e: e.get("ev") == "ui_steps", 1.5), "steps off still answered"
    fake_cmd("steps on")
    time.sleep(0.8)
    c.send({"op": "ui_steps", "id": "c1", "tool": "wf222", "agent": "a222-2"})
    assert c.wait(lambda e: e.get("ev") == "ui_steps", 5, "ui_steps")["count"] == 12
    ok(f"ui_pic n=1: 1600x1200 PNG, {len(big['data'])} chars; n=0 320x200; unknown n and `pics off`: no answer; `steps off`/on")

    fake_cmd("thumbs c1")
    blank = c.wait(lambda e: e.get("ev") == "ui" and any(t["k"] == "c1-last" and t["ims"] == ["", ""] for t in e["turns"]), 5, "ims blank")
    full_again = c.wait(lambda e: e.get("ev") == "ui" and any(t["k"] == "c1-last" and all(t["ims"]) for t in e["turns"]), 5, "ims back")
    ok("thumbs c1: ims [\"\", \"\"] then the thumbnails again")

    # Effort: meta.effort changes and a divider turn shows it; ignored while busy.
    n0 = ui["n"]
    for level, label, effort in (("high", "Effort: High", "high"), ("xhigh", "Effort: Xhigh", "xhigh"), ("auto", "Effort: Auto", None)):
        c.send({"op": "ui_effort", "id": "c1", "level": level})
        ev = c.wait(lambda e: e.get("ev") == "ui" and e.get("id") == "c1" and any(t.get("div") == label for t in e["turns"]), 5, label)
        t = next(t for t in ev["turns"] if t.get("div") == label)
        assert ev["meta"]["effort"] == effort and t["u"] == f"/effort {level}" and t["c"] == "/effort", (ev["meta"]["effort"], t)
    c.send({"op": "ui_effort", "id": "c1", "level": "ultracode", "on": True})
    ev = c.wait(lambda e: e.get("ev") == "ui" and any(t.get("div") == "Ultracode on" for t in e["turns"]), 5, "ultracode on")
    assert ev["meta"]["ultra"] is True and ev["n"] == n0 + 4, ev["n"]
    cid = f"eff-{int(time.time() * 1000)}"
    c.send({"op": "ui_send", "id": "c1", "text": "keep busy", "cid": cid})
    c.wait(lambda e: e.get("ev") == "ui" and e["meta"]["busy"] and any(t.get("cid") == cid for t in e["turns"]), 5, "busy")
    mark = log_mark()
    c.send({"op": "ui_effort", "id": "c1", "level": "low"})
    log_wait(mark, "ui_effort ignored: busy")
    c.wait(lambda e: e.get("ev") == "ui" and not e["meta"]["busy"] and any(t.get("cid") == cid and t["d"] for t in e["turns"]), 5, "done")
    ok(f"ui_effort high/xhigh/auto: meta.effort and a divider turn each; ultracode on: meta.ultra; ignored while busy")

    fake_cmd("bg c1 off")
    ev = c.wait(lambda e: e.get("ev") == "ui" and e["meta"]["bg"] == [] and e["meta"]["wfs"] == [], 5, "bg off")
    assert not any(r.get("s") == "run" for t in ev["turns"] if t["ix"] in (221, 222) for r in t["rows"]), "still running"
    fake_cmd("bg c1 on")
    c.wait(lambda e: e.get("ev") == "ui" and len(e["meta"]["bg"]) == 2, 5, "bg on")
    ok("bg c1 off: meta.bg/wfs empty, rows ended; bg c1 on: back")

    # ui_send with files, as Playdown takes them: the first 6, bad ones left out.
    import random
    png_b64 = small["data"][:]
    txt = lambda t: base64.b64encode(t.encode()).decode()
    files = [{"name": "photo.png", "mime": "image/png", "data": png_b64},
             {"name": "notes.txt", "mime": "text/plain", "data": txt("some notes\n")},
             {"name": "x.bin", "mime": "x" * 101, "data": txt("bad mime")},
             {"name": "y.txt", "mime": "text/plain", "data": "@@not base64@@"},
             {"name": "z1.txt", "mime": "text/plain", "data": txt("one")},
             {"name": "z2.txt", "mime": "text/plain", "data": txt("two")},
             {"name": "z3.txt", "mime": "text/plain", "data": txt("the seventh: left out")}]
    cid = f"files-{random.randrange(1 << 30)}"
    c.send({"op": "ui_send", "id": "c1", "text": "with files", "cid": cid, "files": files})
    ev = c.wait(lambda e: e.get("ev") == "ui" and any(t.get("cid") == cid for t in e["turns"]), 5, "turn with files")
    t = next(t for t in ev["turns"] if t.get("cid") == cid)
    assert t["i"] == 1 and t["ims"] == [""] and t["fl"] == ["notes.txt", "z1.txt", "z2.txt"], t
    ev = c.wait(lambda e: e.get("ev") == "ui" and any(t.get("cid") == cid and t.get("ims", [""])[0] for t in e["turns"]), 5, "thumbnail")
    t = next(t for t in ev["turns"] if t.get("cid") == cid)
    assert t["ims"][0] == "data:image/png;base64," + png_b64
    done = c.wait(lambda e: e.get("ev") == "ui" and any(t.get("cid") == cid and t["d"] for t in e["turns"]), 5, "reply")
    t = next(t for t in done["turns"] if t.get("cid") == cid)
    assert "cost" in t and os.path.exists(os.path.join(FAKE_DIR, "uploads")), t
    c.send({"op": "ui_pic", "id": "c1", "k": t["k"], "n": 0})
    assert c.wait(lambda e: e.get("ev") == "ui_pic" and e.get("k") == t["k"], 5, "pic of the sent photo")["data"] == png_b64
    cid2 = cid + "-long"
    c.send({"op": "ui_send", "id": "c1", "text": "x" * 64_001, "cid": cid2})
    assert c.wait(lambda e: e.get("ev") == "ui_ack" and e.get("cid") == cid2, 5, "ack empty")["why"] == "empty"
    for why in ("big", "readonly"):
        fake_cmd(f"nack {why}")
        time.sleep(0.8)
        c.send({"op": "ui_send", "id": "c1", "text": "refused", "cid": f"{cid}-{why}"})
        assert c.wait(lambda e: e.get("ev") == "ui_ack" and e.get("cid") == f"{cid}-{why}", 5, f"ack {why}")["why"] == why
    ok("ui_send files: photo -> i 1, ims '' then filled, its ui_pic; 3 files in fl (bad mime, bad base64, a 7th left out); "
       "64001 characters -> empty; nack big/readonly")

    if os.path.exists(ctl):
        # The companion itself: a device that may only look gets `readonly`.
        view_ans = pair_app("ws_check readonly", "view")
        view = Ws(f"/ws?dt={view_ans['token']}")
        view.wait(lambda e: e.get("ev") == "hello")
        view.send({"op": "ui_send", "id": "c1", "text": "from a viewer", "cid": cid + "-ro"})
        nack = view.wait(lambda e: e.get("ev") == "ui_ack", 5, "readonly from the companion")
        assert nack == {"ev": "ui_ack", "id": "c1", "cid": cid + "-ro", "ok": False, "why": "readonly"}, nack
        req = urllib.request.Request(f"http://127.0.0.1:{PORT}/unpair", json.dumps({"dt": view_ans["token"]}).encode(), {"content-type": "application/json"})
        assert urllib.request.urlopen(req, timeout=10).status == 204
        ok("a view-only app's ui_send: the companion answers readonly")


def term_frames(ws, tid, secs, ev="output"):
    out, end = [], time.time() + secs
    while time.time() < end:
        e = ws.recv(max(0.05, end - time.time()))
        if e and e.get("ev") == ev and e.get("id") == tid:
            out.append(base64.b64decode(e["data"]))
    return out


if "--terminal" in sys.argv:
    # FB-7 and S-C8/S-C9 (needs a companion with proto 6). Run on a fake that was just started.
    assert hello["proto"] >= 6, f"--terminal needs a companion with proto 6, this one has {hello['proto']}"
    a, b = Ws(f"/ws?token={TOKEN}"), Ws(f"/ws?token={TOKEN}")
    a.wait(lambda e: e.get("ev") == "hello")
    b.wait(lambda e: e.get("ev") == "hello")
    replay = lambda ws, tid: ws.wait(lambda e: e.get("ev") == "scrollback" and e.get("id") == tid, 5, f"scrollback {tid}")

    a.send({"op": "attach", "id": "t1"})
    sb = replay(a, "t1")
    data = base64.b64decode(sb["data"])
    text = data.decode("utf-8")
    assert "redraw" not in sb and "\x1b[38;5;" in text and "\x1b[38;2;" in text and "\x07" in text, sb.get("redraw")
    assert "\u4f60\u597d" in text and "\U0001f389" in text and "http://localhost:5173/" in text and "\x1b]8;;" in text
    assert b.quiet(lambda e: e.get("ev") == "scrollback", 1.0), "S-C9: another connection got a's replay"
    b.send({"op": "attach", "id": "t1"})
    replay(b, "t1")
    assert a.quiet(lambda e: e.get("ev") == "scrollback", 1.0), "S-C9: a got b's replay"
    ok(f"t1 replay: {len(data)} bytes, 16/256/truecolour, BEL, CJK + emoji, links; each replay only to the connection that asked")

    a.send({"op": "attach", "id": "t2"})
    ring = base64.b64decode(replay(a, "t2")["data"])
    assert len(ring) == 65536 and 0x80 <= ring[0] <= 0xBF, (len(ring), ring[:4])
    try:
        ring.decode("utf-8")
        raise AssertionError("the ring should start inside a character")
    except UnicodeDecodeError:
        pass
    ok("t2 replay: the 64 KiB ring, starting inside a UTF-8 character")

    restore = "\x1b[?1h\x1b[?25l\x1b[?1000h\x1b[?1002h\x1b[?1006h\x1b[?1049h\x1b[?2004h"
    mark = log_mark()
    a.send({"op": "attach", "id": "t4"})
    sb = replay(a, "t4")
    tui = base64.b64decode(sb["data"]).decode("utf-8")
    assert tui.endswith(restore) and sb.get("redraw") is True, (tui[-60:], sb.get("redraw"))
    a.send({"op": "attach", "id": "t4"})
    seen = []
    again = a.wait(lambda e: (e.get("ev") == "output" and e.get("id") == "t4" and seen.append(base64.b64decode(e["data"])))
                   or (e.get("ev") == "scrollback" and e.get("id") == "t4"), 5, "the second t4 replay")
    assert "redraw" not in again, "a second redraw within a second"
    frame = b"".join(seen + term_frames(a, "t4", 0.5)).decode("utf-8")
    assert "fake TUI" in frame and "80x24" in frame, frame[:80]
    time.sleep(1.1)
    a.send({"op": "attach", "id": "t4", "redraw": False})
    assert "redraw" not in replay(a, "t4")
    log_wait(mark, "TERM attach t4 bytes=")
    ok("t4 (full-screen program): replay ends with the mode restore (DECCKM, cursor off, mouse 1000/1002/1006, alt screen, paste), "
       "redraw:true then a frame; at most once a second; redraw:false honoured")

    mark = log_mark()
    a.send({"op": "input", "id": "t1", "data": base64.b64encode(b"ls\r").decode()})
    echoed = b"".join(term_frames(a, "t1", 0.8)).decode("utf-8", "replace")
    assert "ls\r\n" in echoed and "README.md" in echoed and echoed.endswith("$ "), repr(echoed[-40:])
    a.send({"op": "input", "id": "t1", "data": base64.b64encode(b"\x03").decode()})
    assert "^C" in b"".join(term_frames(a, "t1", 0.8)).decode()
    log_wait(mark, "TERM input t1 b'\\x03'")
    a.send({"op": "resize", "id": "t1", "cols": 100, "rows": 30})
    log_wait(mark, "TERM resize t1 100x30 (held t1)")
    ok("t1: typing echoes and runs `ls`; ^C logged as b'\\x03'; resize logged with the hold")

    fake_cmd("tail t1 on")
    got_a = term_frames(a, "t1", 2.0)
    fake_cmd("tail t1 off")
    got_b = term_frames(b, "t1", 0.3)
    assert len(got_a) >= 4 and got_b, (len(got_a), len(got_b))
    halves = 0
    for c in got_a:
        try:
            c.decode("utf-8")
        except UnicodeDecodeError:
            halves += 1
    whole = b"".join(got_a).decode("utf-8")
    assert halves >= 2 and "\x1b[" in whole and "\u6771\u4eac" in whole, (halves, whole[:60])
    ok(f"tail t1: {len(got_a)} chunks to a ({halves} cut inside a character, whole when joined), b gets them too")

    time.sleep(0.6)
    term_frames(a, "t1", 0.3)
    term_frames(b, "t1", 0.3)
    mark = log_mark()
    b.send({"op": "detach", "id": "t1"})
    time.sleep(0.5)
    fake_cmd("bel t1")
    assert term_frames(a, "t1", 1.5) == [b"\x07"]
    assert term_frames(b, "t1", 0.3) == [], "b still gets t1 after detach"
    assert not log_has(mark, "TERM detach t1"), "a still shows t1, Playdown was told anyway"
    a.send({"op": "detach", "id": "t1"})
    log_wait(mark, "TERM detach t1 (cover lifted)")
    fake_cmd("bel t1")
    assert term_frames(a, "t1", 1.5) == []
    ok("detach: b's t1 output stops and Playdown hears nothing (a still shows t1); a's detach (the last) lifts the cover, its output stops")

    a.send({"op": "attach", "id": "t1"})
    replay(a, "t1")
    fake_cmd("split t1")
    chunks = term_frames(a, "t1", 1.5)
    assert len(chunks) > 20 and all(len(c) == 1 for c in chunks)
    assert b"".join(chunks).decode("utf-8") == "UTF-8 split: h\u00e9llo \u4e16\u754c \U0001f389 \u2713\r\n"
    ok(f"split t1: {len(chunks)} one-byte chunks decode to the line")

    mark = log_mark()
    a.send({"op": "resize", "id": "t4", "cols": 60, "rows": 20})
    assert "60x20" in b"".join(term_frames(a, "t4", 1.0)).decode("utf-8")
    log_wait(mark, "TERM resize t4 60x20 (held t4)")
    a.send({"op": "input", "id": "t4", "data": base64.b64encode(b"\x1b[<0;10;5M\x1b[<0;10;5m").decode()})
    log_wait(mark, "TERM mouse button=0 at 10,5 press t4")
    a.send({"op": "input", "id": "t4", "data": base64.b64encode(b"\x1b[200~pasted text\x1b[201~").decode()})
    log_wait(mark, "TERM paste t4 11 bytes")
    a.send({"op": "input", "id": "t4", "data": base64.b64encode(b"\x1bOA").decode()})
    log_wait(mark, "TERM key t4 up")
    ok("t4: resize redraws at 60x20; SGR mouse, bracketed paste and app cursor keys logged")

    fake_cmd("flood t2 100")
    time.sleep(1.0)
    a.send({"op": "attach", "id": "t2"})
    assert len(base64.b64decode(replay(a, "t2")["data"])) == 65536
    mark = log_mark()
    a.send({"op": "resize", "id": "t2", "cols": 90, "rows": 25})
    log_wait(mark, "TERM resize t2 90x25")
    a.s.close()
    log_wait(mark, "TERM detach t2 (cover lifted)")
    ok("flood t2 100: the ring stays 64 KiB; a connection that goes away lets go of what it showed (cover lifted)")

def rpc_ok(ws, rid, cmd, args):
    res = rpc(ws, rid, cmd, args)
    assert res["ok"], (cmd, res)
    return res["result"]


def rpc_err(ws, rid, cmd, args):
    res = rpc(ws, rid, cmd, args)
    assert not res["ok"], (cmd, res)
    return res["error"]


def unpair(*answers):
    for a in answers:
        req = urllib.request.Request(f"http://127.0.0.1:{PORT}/unpair", json.dumps({"dt": a["token"]}).encode(), {"content-type": "application/json"})
        assert urllib.request.urlopen(req, timeout=10).status == 204


if "--files" in sys.argv:
    # FB-8 (files) and S-C10 for wave 4 of playdown-mobile, through the companion,
    # with a full and a view-only app. Run on a fake folder made by this tree's fake.
    P = FAKE_DIR.rstrip("/") + "/proj"
    full_ans, view_ans = pair_app("ws_check files full", "full"), pair_app("ws_check files view", "view")
    F, V = Ws(f"/ws?dt={full_ans['token']}"), Ws(f"/ws?dt={view_ans['token']}")
    F.wait(lambda e: e.get("ev") == "hello")
    assert V.wait(lambda e: e.get("ev") == "hello")["view_only"] is True
    first = rpc(F, 100, "git_status", {"root": P})
    assert first["ok"] or "not available remotely" not in first["error"], "this companion does not pass git_status on (S-C10): build it from this tree"
    st = first["result"]
    marks = {f["path"][len(P) + 1:]: f["mark"] for f in st["files"]}
    assert st["branch"] == "main" and marks.get("src/list.ts") == "M" and marks.get("src/api.ts") == "M" and marks.get("src/privacy.ts") == "U" and marks.get("src/search.ts") == "A", st
    assert rpc_ok(F, 101, "git_status", {"root": FAKE_DIR.rstrip("/") + "/code/notes"}) is None
    assert rpc_err(F, 102, "git_status", {"root": "proj"}) == "the folder must be a full path"
    ok(f"git_status: branch main, {marks}; a folder outside git -> null")

    src = {e["name"]: e for e in rpc_ok(F, 103, "list_dir", {"path": P + "/src"})}
    assert src["components"]["items"] == 6 and src["__tests__"]["items"] == 3 and src["list.ts"]["size"] > 0, src.keys()
    assert list(src)[:2] == ["__tests__", "components"], list(src)
    tree = rpc_ok(F, 104, "list_dir_tree", {"path": P})
    top = [n["name"] for n in tree["nodes"]]
    assert "node_modules" not in top and "dist" not in top and ".git" not in top and tree["truncated"] is False, top
    assert top[:4] == ["assets", "data", "docs", "src"] and all("children" not in n for n in tree["nodes"] if not n["is_dir"]), top
    assert rpc_err(F, 105, "list_dir_tree", {"path": P + "/README.md"}) == f"Not a directory: {P}/README.md"
    ok(f"list_dir src: components 6 items, __tests__ 3 items; tree top {top} (skip list honoured)")

    s1, s2, s3 = (rpc_ok(F, 106 + i, "stat", {"path": P + p}) for i, p in enumerate(["/src/list.ts", "/assets/blob.bin", "/data/big.log"]))
    assert s1["text"] is True and s1["dir"] is False and s2["text"] is False and s3["size"] > 3_000_000 and s3["text"] is False, (s1, s2, s3)
    assert rpc_err(F, 109, "read_file", {"path": P + "/assets/blob.bin"}) == "stream did not contain valid UTF-8"
    assert rpc_err(F, 110, "read_file", {"path": P + "/nope.ts"}) == "No such file or directory (os error 2)"
    ok("stat: list.ts text, blob.bin binary, big.log 3 MB (over 2 MB: not text); read errors in Playdown's words")

    got = rpc_ok(F, 111, "fs_read_stamped", {"path": P + "/src/list.ts"})
    assert got["text"].splitlines()[3].startswith("export async function listChats"), got["text"][:120]
    mark = log_mark()
    fake_cmd("edit proj/src/list.ts // changed on the computer by ws_check")
    log_wait(mark, "EDIT ", 5)
    time.sleep(0.6)
    clash = rpc_ok(F, 112, "fs_write_stamped", {"path": P + "/src/list.ts", "contents": got["text"] + "// mine\n", "expect": got["stamp"]})
    assert set(clash) == {"conflict"} and clash["conflict"] != got["stamp"], clash
    forced = rpc_ok(F, 113, "fs_write_stamped", {"path": P + "/src/list.ts", "contents": got["text"] + "// mine\n", "expect": None})
    assert set(forced) == {"stamp"} and open(P + "/src/list.ts").read().endswith("// mine\n")
    ok("edit command -> a stamped save is a conflict; expect:null forces it")

    head = rpc_ok(F, 114, "git_head_content", {"root": P, "path": P + "/src/list.ts"})
    assert "    members: user.id," in head and "// mine" not in head, head[:200]
    assert "not in 'HEAD'" in rpc_err(F, 115, "git_head_content", {"root": P, "path": P + "/src/privacy.ts"})
    assert rpc_err(F, 116, "git_head_content", {"root": P, "path": "/etc/hosts"}) == "File is outside the workspace"
    img = rpc_ok(F, 117, "read_image_data_url", {"path": P + "/assets/logo.png"})
    assert img.startswith("data:image/png;base64,iVBOR"), img[:40]
    ok("git_head_content (HEAD side of Changes), its errors; read_image_data_url")

    hits = rpc_ok(F, 118, "search_in_files", {"root": P, "query": "LISTCHATS"})
    paths = {h["path"][len(P) + 1:] for h in hits}
    assert paths <= {"src/list.ts", "src/export.ts", "src/__tests__/list.test.ts"} and "src/list.ts" in paths, paths
    assert {"line": 3, "text": "export async function listChats(user, page) {"}.items() <= next(h for h in hits if h["path"].endswith("src/list.ts")).items()
    assert rpc_ok(F, 119, "search_in_files", {"root": P, "query": "  "}) == []
    ok(f"search_in_files: {len(hits)} hits in {sorted(paths)} (node_modules, dist, big files skipped), line 0-based")

    assert rpc_ok(F, 120, "create_file", {"path": P + "/a/b/c.ts"}) is None and os.path.isfile(P + "/a/b/c.ts")
    assert rpc_err(F, 121, "create_file", {"path": P + "/a/b/c.ts"}) == "A file with that name already exists"
    assert rpc_err(F, 122, "create_dir", {"path": P + "/a"}) == "A folder with that name already exists"
    assert rpc_err(F, 123, "rename_path", {"from": P + "/a/b/c.ts", "to": P + "/README.md"}) == "A file or folder with that name already exists"
    assert rpc_ok(F, 124, "rename_path", {"from": P + "/a/b/c.ts", "to": P + "/a/d.ts"}) is None
    assert rpc_ok(F, 125, "delete_path", {"path": P + "/a/d.ts"}) is None and not os.path.exists(P + "/a/d.ts")
    assert any(n.startswith("d") for n in os.listdir(FAKE_DIR.rstrip("/") + "/.trash"))
    up = [rpc_ok(F, 126 + i, "import_file", {"dir": P + "/a", "name": "photo.png", "dataBase64": base64.b64encode(b"png").decode()}) for i in range(2)]
    assert up == [P + "/a/photo.png", P + "/a/photo (1).png"], up
    assert rpc_err(F, 128, "import_file", {"dir": P, "name": "../x.png", "dataBase64": "eA=="}) == 'not a file name: "../x.png"'
    ok("create_file makes parents, refuses a taken name; rename refuses to overwrite; delete -> .trash; import_file names")

    assert rpc_ok(F, 129, "fs_watch", {"path": P + "/"}) == {"watching": [P]}, "the folder key has no trailing /"
    time.sleep(0.6)
    open(P + "/a/new.txt", "w").write("x")
    t0 = time.time()
    ch = F.wait(lambda e: e.get("ev") == "fs_change", 3, "fs_change")
    assert P + "/a/new.txt" in ch["paths"] and ch["root"] == P, ch
    took = time.time() - t0
    assert rpc_ok(F, 130, "fs_watch", {"path": P + "/src"}) == {"watching": [P + "/src"]}  # replaces the first
    time.sleep(0.6)
    open(P + "/a/other.txt", "w").write("x")
    assert F.quiet(lambda e: e.get("ev") == "fs_change", 1.2), "the first watch should have been replaced"
    open(P + "/src/touched.ts", "w").write("x")
    F.wait(lambda e: e.get("ev") == "fs_change" and P + "/src/touched.ts" in e["paths"], 3, "fs_change in src")
    # S-D7: keep adds folders (tablet folder tabs), 8 per device; fs_unwatch {path} stops one.
    P2, P3 = FAKE_DIR.rstrip("/") + "/proj2", FAKE_DIR.rstrip("/") + "/proj3"
    assert rpc_ok(F, 131, "fs_watch", {"path": P2, "keep": True}) == {"watching": [P + "/src", P2]}
    assert rpc_ok(F, 132, "fs_watch", {"path": P2, "keep": True}) == {"watching": [P + "/src", P2]}, "again: restarted, not doubled"
    time.sleep(0.6)
    open(P2 + "/k.txt", "w").write("x")
    F.wait(lambda e: e.get("ev") == "fs_change" and e.get("root") == P2, 3, "fs_change in proj2")
    for i in range(6):
        os.makedirs(f"{P3}/w{i}", exist_ok=True)
        rpc_ok(F, 133 + i, "fs_watch", {"path": f"{P3}/w{i}", "keep": True})
    assert rpc_err(F, 139, "fs_watch", {"path": P3, "keep": True}) == "too many watched folders"
    assert rpc_err(F, 160, "fs_watch", {"path": "proj"}) == "the folder must be a full path"
    assert rpc_ok(F, 161, "fs_unwatch", {"path": P2})["watching"][:1] == [P + "/src"]
    assert rpc_ok(F, 162, "fs_unwatch", {}) == {"watching": []}
    time.sleep(0.6)
    open(P + "/src/touched2.ts", "w").write("x")
    open(P2 + "/k2.txt", "w").write("x")
    assert F.quiet(lambda e: e.get("ev") == "fs_change", 1.2), "fs_unwatch should stop them"
    ok(f"fs_watch: a change on the host arrives in {took:.2f} s with root; a plain watch replaces; keep adds (8 at most, again = restart); fs_unwatch path / all; answers {{watching}}")

    assert rpc_err(V, 140, "read_file", {"path": FAKE_DIR.rstrip("/") + "/code/notes/todo.md"}) == "outside the folders open in Playdown"
    assert rpc_err(V, 141, "git_status", {"root": FAKE_DIR.rstrip("/") + "/code"}) == "outside the folders open in Playdown"
    assert rpc_err(V, 142, "fs_watch", {"path": FAKE_DIR.rstrip("/") + "/code"}) == "outside the folders open in Playdown"
    assert rpc_ok(V, 143, "git_status", {"root": P})["branch"] == "main" and rpc_ok(V, 144, "stat", {"path": P + "/src/list.ts"})["text"]
    for i, (cmd, args) in enumerate([("create_file", {"path": P + "/v.ts"}), ("delete_path", {"path": P + "/README.md"}),
                                     ("import_file", {"dir": P, "name": "v.png", "dataBase64": "eA=="}), ("agent_login", {"provider": "claude"})]):
        assert rpc_err(V, 145 + i, cmd, args) == "this device is view-only", cmd
    assert rpc_err(F, 150, "quota_read", {}) == "not available remotely"
    ok("view-only: reads only inside the open folders (git_status, stat, fs_watch too), every write refused; unknown rpc refused")
    unpair(full_ans, view_ans)


if "--meters" in sys.argv:
    # FB-9 (meters) and S-C10 for wave 5 of playdown-mobile.
    full_ans, view_ans = pair_app("ws_check meters full", "full"), pair_app("ws_check meters view", "view")
    F, V = Ws(f"/ws?dt={full_ans['token']}"), Ws(f"/ws?dt={view_ans['token']}")
    F.wait(lambda e: e.get("ev") == "hello")
    V.wait(lambda e: e.get("ev") == "hello")
    a = rpc_ok(F, 200, "sys_sample", {})
    b = rpc_ok(F, 201, "sys_sample", {})
    assert a["cpu_busy"] is None and isinstance(b["cpu_busy"], float) and a["cores"] == 10 and a["mem_total"] == 32 << 30, (a, b)
    assert 0.3 < b["cpu_busy"] < 0.45 and round(b["mem_used"] / (1 << 30), 1) == 21.0 and b["pressure"] == "normal", b
    fake_cmd("meter 70 25")
    time.sleep(1.0)
    c = rpc_ok(F, 202, "sys_sample", {})
    assert c["cpu_busy"] == 0.7 and c["mem_used"] == 25 << 30, c
    fake_cmd("pressure null")
    time.sleep(1.0)
    assert rpc_ok(F, 203, "sys_sample", {})["pressure"] is None
    fake_cmd("pressure normal")
    time.sleep(0.6)
    fake_cmd("meter auto")
    time.sleep(1.0)
    ok(f"sys_sample: first cpu_busy null, then {b['cpu_busy']}; meter 70 25 -> 0.7 / 25 GiB; pressure null")

    t1 = rpc_ok(F, 204, "top_processes", {"by": "mem", "limit": 3})
    assert t1["supported"] and len(t1["rows"]) == 3 and t1["rows"][0]["cpu"] is None, t1
    mems = [r["mem"] for r in t1["rows"]]
    assert mems == sorted(mems, reverse=True)
    t2 = rpc_ok(F, 205, "top_processes", {"by": "cpu", "limit": 99})
    cpus = [r["cpu"] for r in t2["rows"]]
    assert len(t2["rows"]) <= 50 and all(isinstance(x, float) for x in cpus) and cpus == sorted(cpus, reverse=True), cpus
    rows = {r["name"]: r for r in t2["rows"]}
    assert set(rows["node"]) == {"pid", "started", "name", "app", "cpu", "mem", "own"} and rows["Playdown"]["own"] is True
    ok(f"top_processes: by mem limit 3, first reading cpu null; by cpu {len(t2['rows'])} rows, sorted")

    mark = log_mark()
    own, stuck, node = rows["Playdown"], rows["stuck-worker"], rows["node"]
    assert rpc_err(F, 206, "kill_process", {"pid": own["pid"], "started": own["started"], "force": False}) == "that process cannot be ended from here"
    assert rpc_err(F, 207, "kill_process", {"pid": node["pid"], "started": node["started"] + 1, "force": False}) == "the process has already ended"
    assert rpc_err(F, 208, "kill_process", {"pid": 424242, "started": 1, "force": False}) == "the process has already ended, or is not yours"
    assert rpc_err(V, 209, "kill_process", {"pid": node["pid"], "started": node["started"], "force": False}) == "this device is view-only"
    assert rpc_ok(F, 210, "kill_process", {"pid": stuck["pid"], "started": stuck["started"], "force": False}) is None
    assert "stuck-worker" in [r["name"] for r in rpc_ok(F, 211, "top_processes", {"limit": 50})["rows"]], "SIGTERM must not end it"
    assert rpc_ok(F, 212, "kill_process", {"pid": stuck["pid"], "started": stuck["started"], "force": True}) is None
    assert "stuck-worker" not in [r["name"] for r in rpc_ok(F, 213, "top_processes", {"limit": 50})["rows"]]
    log_wait(mark, "KILL {'pid': 909")
    fake_cmd("procs unsupported")
    time.sleep(1.0)
    assert rpc_ok(F, 214, "top_processes", {}) == {"supported": False, "rows": []}
    fake_cmd("procs supported")
    time.sleep(0.6)
    ok("kill_process: own/stale/gone/view-only errors; stuck-worker ignores SIGTERM, Force ends it; procs unsupported")

    prov = rpc_ok(F, 215, "agent_providers", {})
    assert prov[0]["id"] == "claude" and prov[0]["connected"] is True and prov[0]["login_cmd"] == "claude auth login", prov
    m = rpc_ok(F, 216, "agent_meters", {"ids": ["t1", "t4"]})
    assert [r["id"] for r in m] == ["t4"] and m[0]["context_size"] == 200000 and m[0]["five_hour"]["used_percentage"] == 72.0, m
    assert m[0]["seven_day"]["used_percentage"] == 41.0 and m[0]["five_hour"]["resets_at"] > time.time()
    fake_cmd("limits 90 50")
    time.sleep(1.0)
    lim = rpc(F, 217, "limits", {})
    assert lim["ok"] or "not available remotely" not in lim["error"], "this companion does not pass limits on (S-C10): build it from this tree"
    lim = lim["result"]
    assert lim["claude"]["five_hour"]["used_percentage"] == 90.0 and lim["claude"]["src"] == "status_line" and isinstance(lim["claude"]["at"], int), lim
    assert lim["codex"] == {"five_hour": None, "seven_day": None, "src": None, "logged_in": False, "installed": True, "metered": False}, lim
    fake_cmd("limits off")
    time.sleep(1.0)
    assert rpc_ok(F, 218, "agent_meters", {"ids": ["t4"]})[0]["five_hour"] is None
    assert rpc_ok(V, 219, "limits", {})["claude"] == {"five_hour": None, "seven_day": None, "src": None}
    fake_cmd("limits 72 41")
    time.sleep(0.6)
    fake_cmd("codex on")
    time.sleep(1.0)
    cx = rpc_ok(F, 220, "limits", {})["codex"]
    assert cx["logged_in"] is True and cx["metered"] is True and cx["five_hour"]["used_percentage"] == 18.0, cx
    fake_cmd("codex off")
    time.sleep(0.6)
    ok("agent_providers; agent_meters only for agent terminals, with five_hour/seven_day/context_size; limits (view-only may read), codex on")

    login = rpc_ok(F, 221, "agent_login", {"provider": "claude"})
    assert login == {"cmd": "claude auth login", "ws": "main"}, login
    rows = F.wait(lambda e: e.get("ev") == "sessions" and any(r.get("title") == "claude auth login" for r in e["sessions"]), 5, "the login terminal")
    login_id = next(r["id"] for r in rows["sessions"] if r.get("title") == "claude auth login")
    assert rpc_err(V, 222, "agent_login", {"provider": "claude"}) == "this device is view-only"
    assert rpc_err(F, 223, "agent_login", {"provider": "gemini"}) == "unknown provider: gemini"
    assert rpc_err(F, 224, "agent_login", {}) == "missing argument: provider"
    F.send({"op": "ui_attach", "id": "c1", "v": 2, "have": []})
    meta = F.wait(lambda e: e.get("ev") == "ui" and e.get("id") == "c1", 5, "ui c1")["meta"]
    assert meta["ctx"] == 200000 and meta["tok"] == 41200 and 60 * 60_000 <= time.time() * 1000 - meta["t0"] < 3 * 3600_000, meta
    assert meta["in"] > 0 and meta["out"] > 0, meta
    F.send({"op": "close", "id": login_id})
    ok(f"agent_login -> {login}, a terminal {login_id}; refused view-only, unknown/missing provider; meta ctx/t0/in/out on c1")
    unpair(full_ans, view_ans)

print("ALL PASS", flush=True)
