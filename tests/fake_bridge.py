#!/usr/bin/env python3
"""A fake Playdown at the other end of the bridge socket, for trying the
companion and the phone apps without the desktop app.

JSON lines on a unix socket, as in Playdown's BRIDGE_PROTOCOL.md, with chat
sync v2 (docs/CHAT_SYNC.md in playdown-mobile): turns carry `ix` and `h`,
`ui` events carry `n` and `win`, `ui_attach` with `have` gets the window from
the first turn the phone lacks, `ui_page` pages older turns, `ui_send` with
`cid` is echoed, and a dropped one is answered with `ui_ack ok:false`. Where
the spec leaves a choice, it does what Playdown does, so an app tried here
behaves the same against the real one.

    python3 tests/fake_bridge.py <socket path>

Always give it a socket of its own (a temp folder), never Playdown's
~/.playdown/bridge.sock. See tests/README-fake-bridge.md.

Environment:
    FAKE_DIR            folder for the fake projects and the `cmd` file
                        (default: the socket's folder)
    FAKE_OLD_DESKTOP=1  act like a Playdown before chat sync v2: 40 turns,
                        no ix/h/n/win, no ui_page, no ui_ack
    FAKE_BUSY=1         start with every ui_send refused as busy
    FAKE_STREAM_EVERY   seconds between new turns in the streaming chat (4)
    FAKE_ONE_WINDOW=1   one Playdown window instead of three

While it runs, write one command into $FAKE_DIR/cmd (it is read and removed
every half second):
    busy on | busy off      refuse ui_send with ui_ack why=busy, or not
    stream on | stream off  pause the streaming chat
    rewind <chat> <n>       keep only the first n turns (a rewind or fork)
    !close <ws>             that Playdown window was closed
    {...}                   any JSON line, sent to every companion as it is
"""
import asyncio, base64, collections, json, os, sys, shutil, time

SOCK = sys.argv[1]
DIR = os.environ.get("FAKE_DIR") or os.path.dirname(os.path.abspath(SOCK))
OLD = os.environ.get("FAKE_OLD_DESKTOP") == "1"
STREAM_EVERY = float(os.environ.get("FAKE_STREAM_EVERY", "4"))
# What Playdown keeps of a chat for phones: 50 turns since v2, 40 before.
WINDOW = 40 if OLD else 50
PAGE_MOST = 100
PAGE_HAVE_MOST = 100
CIDS_KEPT = 200
CID_OK = __import__("re").compile(r"[A-Za-z0-9._:-]{1,64}")
switch = {"busy": os.environ.get("FAKE_BUSY") == "1", "stream": True}

# Three Playdown windows = three projects (FAKE_ONE_WINDOW=1 for one).
ROOTS = {"main": f"{DIR}/proj", "win-1": f"{DIR}/proj2", "win-2": f"{DIR}/proj3"}
if os.environ.get("FAKE_ONE_WINDOW"):
    ROOTS = {"main": f"{DIR}/proj"}
for root in ROOTS.values():
    os.makedirs(root, exist_ok=True)
    readme = os.path.join(root, "README.md")
    if not os.path.exists(readme):
        open(readme, "w").write(f"# {os.path.basename(root)}\n\nA fake project for the fake bridge.\n")
CMD_FILE = os.path.join(DIR, "cmd")

SESS = [{"id": "t1", "label": "Terminal 1", "status": "idle", "ws": "main"},
        {"id": "t2", "label": "Terminal 2", "title": "build", "status": "working", "ws": "main"},
        {"id": "t3", "label": "Terminal 1", "status": "blocked", "ws": "win-1"}]
SESS = [s for s in SESS if s["ws"] in ROOTS]
scroll = {"t1": b"fake terminal t1 (main)\r\n$ ", "t2": b"fake terminal t2 (building)\r\n",
          "t3": b"fake terminal t3 (project two) Allow? [y/n]\r\n"}
PNG = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="
CMDS = [["compact", "summarise the conversation"], ["review", "review the open changes"], ["init", "write CLAUDE.md"]]


def now_ms():
    return int(time.time() * 1000)


def dumps(o):
    # As JSON.stringify writes it: no spaces, text as it is.
    return json.dumps(o, separators=(",", ":"), ensure_ascii=False)


def fnv1a(text):
    """32-bit FNV-1a over the UTF-16 code units, as a JS loop over
    charCodeAt does it, in base 36. Only Playdown makes these; a phone
    compares them and never needs to compute one."""
    h = 0x811C9DC5
    data = text.encode("utf-16-le")
    for i in range(0, len(data), 2):
        h ^= data[i] | (data[i + 1] << 8)
        h = (h * 0x01000193) & 0xFFFFFFFF
    digits = "0123456789abcdefghijklmnopqrstuvwxyz"
    out = ""
    while True:
        h, r = divmod(h, 36)
        out = digits[r] + out
        if h == 0:
            return out


# ---- turns ----------------------------------------------------------------

def table_md(i):
    return ("Here is where each call ends up:\n\n"
            "| File | Line | Calls `apply_discount` | Status |\n"
            "|---|---:|:---:|---|\n"
            f"| src/cart.rs | {40 + i % 9} | yes | **fixed** |\n"
            f"| src/checkout.rs | {100 + i % 13} | no | ok |\n"
            f"| src/promo/mod.rs | {7 + i % 5} | yes | _to check_ |\n\n"
            "The second row was the double call.")


def workflow_row(i, running=False):
    agents = [
        {"aid": f"a{i}-1", "l": "Read the cart code", "ty": "explorer", "s": "ok", "ln": "Found 2 call sites",
         "st": ["Read src/cart.rs", "Grep apply_discount", "Found 2 call sites"], "tc": 6, "tk": 8200, "ms": 41000, "el": 0},
        {"aid": f"a{i}-2", "l": "Write the fix", "ty": "engineer", "s": "run" if running else "ok",
         "ln": "Editing src/cart.rs" if running else "Removed the second call",
         "st": ["Read src/cart.rs", "Edit src/cart.rs"], "tc": 4, "tk": 5100, "ms": 0 if running else 33000,
         "el": 15000 if running else 0},
        {"aid": f"a{i}-3", "l": "Run the tests", "ty": "tester", "s": "run" if running else "ok",
         "ln": "cargo test --lib cart" if running else "12 passed", "st": ["cargo test --lib cart"], "tc": 1,
         "tk": 900, "ms": 0 if running else 12000, "el": 5000 if running else 0},
    ]
    return {"t": "tool", "n": "Workflow", "v": "Workflow", "d": "fix-discount", "s": "run" if running else "ok",
            "id": f"wf{i}", "wf": {
                "st": "running" if running else "completed", "nm": "fix-discount", "tid": f"task-{i}",
                "ph": [["Explore", "done"], ["Fix", "now" if running else "done"], ["Test", "todo" if running else "done"]],
                "cur": 1 if running else -1, "nx": "Test" if running else "", "more": 0, "ag": agents,
                "tk": 14200, "tu": 11, "ms": 0 if running else 86000, "el": 20000 if running else 0}}


def make_turn(chat_id, i, total, t0):
    """Turn `i` of a long conversation: varied, and the same every run."""
    ts = t0 + i * 90_000
    turn = {"k": f"{chat_id}-{i}", "d": True, "ts": ts, "te": ts + 30_000}
    if i % 31 == 30:
        turn.update({"u": "/compact", "c": "compact", "div": "Conversation compacted"})
        return turn
    turn["u"] = f"Step {i}: " + ["check the cart totals", "look at the promo code path", "run the tests again",
                                 "explain what changed", "tidy the module"][i % 5]
    rows = []
    if i % 4 == 0:
        rows.append({"t": "think", "on": False, "ms": 1200 + i * 10})
    rows.append({"t": "text", "x": f"**Turn {i}.** Looking at it now.\n\n- first point\n- second point with `code`"})
    if i % 3 == 0:
        rows.append({"t": "tool", "n": "Bash", "v": "Ran", "d": "cargo test --lib cart", "s": "ok",
                     "cmd": "cargo test --lib cart", "out": f"running 12 tests\ntest result: ok. 12 passed (turn {i})"})
    if i % 3 == 1:
        rows.append({"t": "tool", "n": "Edit", "v": "Edited", "d": "src/cart.rs", "s": "ok",
                     "diff": [["@", "@@ -55,5 +55,4 @@"], [" ", "    let total = sum(items);"],
                              ["-", "    let total = apply_discount(total);"],
                              ["+", f"    // turn {i}: discount already applied above"], [" ", "    total"]]})
    if i % 3 == 2:
        rows.append({"t": "tool", "n": "Grep", "v": "Searched", "d": "discount in src/", "s": "ok"})
        rows.append({"t": "tool", "n": "Read", "v": "Read", "d": "src/cart.rs", "s": "ok"})
    if i % 10 == 5:
        rows.append({"t": "text", "x": table_md(i)})
    if i % 17 == 8:
        rows.append({"t": "tool", "n": "Agent", "v": "Agent", "d": "Review the change", "s": "ok", "id": f"ag{i}",
                     "ms": 21000, "res": "Looks right. One caveat: **rounding** differs.",
                     "kids": [{"t": "text", "x": "Checking rounding…"},
                              {"t": "tool", "n": "Read", "v": "Read", "d": "src/money.rs", "s": "ok"}]})
    if i % 23 == 11:
        rows.append({"t": "tool", "n": "TodoWrite", "v": "Updated to-dos", "d": "3 items", "s": "ok",
                     "todos": [["completed", "Find the call sites"], ["in_progress", "Remove the second call"],
                               ["pending", "Run the tests"]]})
    if i % 29 == 13:
        rows.append({"t": "note", "l": "warn", "x": "The context is getting long."})
    if i in (40, total - 15):
        rows.append(workflow_row(i))
    if i % 37 == 20:
        rows.append({"t": "tl", "w": "Command", "n": "npm run build", "ok": True, "e": "finished"})
    rows.append({"t": "text", "x": f"Done with step {i}."})
    turn["rows"] = rows
    turn["ms"] = 30_000
    return turn


def first_chat_last_turn(ts):
    """The turn the old fake bridge had: pictures, every kind of tool card."""
    return {"k": "c1-last", "d": True, "ts": ts, "u": "The discount is applied twice on the cart page. Can you find out why?",
            "ims": ["data:image/png;base64," + PNG], "i": 1, "ms": 38000,
            "rows": [{"t": "think", "on": False, "ms": 4200},
                     {"t": "text", "x": "I'll look at the cart code first.\n\n**Plan**\n1. find where `discount` is computed\n2. check the call sites"},
                     {"t": "tool", "n": "Grep", "v": "Searched", "d": "discount in src/", "s": "ok",
                      "out": "src/cart.rs:42: let total = apply_discount(total);\nsrc/cart.rs:57: let total = apply_discount(total);"},
                     {"t": "tool", "n": "Edit", "v": "Edited", "d": "src/cart.rs", "s": "ok",
                      "diff": [["@", "@@ -55,5 +55,4 @@"], [" ", "    let total = sum(items);"],
                               ["-", "    let total = apply_discount(total);"], ["+", "    // discount already applied above"],
                               [" ", "    total"]]},
                     {"t": "text", "x": "Found it: `apply_discount` was called twice (lines 42 and 57). I removed the second call."}]}


class Chat:
    def __init__(self, cid, title, sid, ws, count, pending=None):
        self.id, self.title, self.sid, self.ws = cid, title, sid, ws
        t0 = now_ms() - (count + 2) * 90_000
        self.turns = [make_turn(cid, i, count, t0) for i in range(count)]
        self.pending = pending or []
        self.busy = False
        self.mode = "default"
        self.model = "sonnet"
        self.cids = collections.deque(maxlen=CIDS_KEPT)
        self.next_key = count

    def key(self):
        self.next_key += 1
        return f"{self.id}-{self.next_key}"

    def status(self):
        return "blocked" if self.pending else "working" if self.busy else "idle"

    def meta(self):
        m = {"st": self.status(), "busy": self.busy, "starting": False, "mode": self.mode, "model": self.model,
             "modelName": "Sonnet 5.5" if self.model == "sonnet" else self.model, "effort": None, "ultra": False,
             "tok": 41200, "cost": 0.37, "cwd": ROOTS.get(self.ws, ROOTS["main"]),
             "models": [{"v": "default", "t": "Default", "s": "recommended"}, {"v": "sonnet", "t": "Sonnet 5.5", "s": "fast"},
                        {"v": "opus", "t": "Opus 5.5", "s": "most capable"}],
             "levels": [["low", "Low"], ["medium", "Medium"], ["high", "High"], ["max", "Max"]],
             "modes": [["default", "Ask", "ask before edits", False], ["acceptEdits", "Accept edits", "edits without asking", False],
                       ["plan", "Plan", "plan first", False], ["bypassPermissions", "Bypass", "no questions asked", True]],
             "ultraOk": True, "wfs": []}
        if not OLD:
            m["sid"] = self.sid
        return m

    # A turn as phones get it: with its place and its hash (v2).
    def wire(self, ix):
        t = self.turns[ix]
        if OLD:
            return t
        return {**t, "ix": ix, "h": fnv1a(dumps(t))}

    def start(self):
        return max(0, len(self.turns) - WINDOW)

    def ui(self, frm=None, whole=False):
        """A `ui` event: the window from absolute index `frm` on."""
        start = self.start()
        rel = max(0, (frm or 0) - start)
        turns = [self.wire(ix) for ix in range(start + rel, len(self.turns))]
        ev = {"ev": "ui", "id": self.id, "meta": self.meta(), "pending": self.pending, "offset": start,
              "from": rel, "turns": turns}
        if not OLD:
            ev["n"] = len(self.turns)
            ev["win"] = [[ix, self.wire(ix)["h"]] for ix in range(start, len(self.turns))]
        if whole:
            ev["cmds"] = CMDS
        return ev

    def session(self):
        return {"id": self.id, "label": "Claude", "title": self.title, "status": self.status(), "kind": "claude-ui", "ws": self.ws}


CHATS = {
    "c1": Chat("c1", "Fix the discount bug", "8f0c2a5e-1b7d-4c39-9a51-0d6e2f4b7a10", "main", 229,
               pending=[{"r": "p1", "n": "Bash", "v": "Run", "d": "cargo test", "cmd": "cargo test --lib cart",
                         "always": "Always allow `cargo test`"}]),
    "c2": Chat("c2", "Live stream demo", "3a9d7e21-6c4f-4b88-b2e0-5f1c9d0a8e33", "main", 60),
}
CHATS["c1"].turns.append(first_chat_last_turn(now_ms() - 60_000))


def all_sessions():
    return SESS + [c.session() for c in CHATS.values() if c.ws in ROOTS]


def workspaces_ev():
    out = []
    ss_all = all_sessions()
    for ws, root in ROOTS.items():
        ss = [s for s in ss_all if s["ws"] == ws]
        out.append({"ws": ws, "root": root, "name": os.path.basename(root), "open": True,
                    "sessions": len(ss), "blocked": sum(1 for s in ss if s["status"] == "blocked")})
    return {"ev": "workspaces", "workspaces": out}


# ---- companions -------------------------------------------------------------

class Conn:
    def __init__(self, w):
        self.w = w
        self.watching = set()
        self.view_only = True

    def send(self, o):
        try:
            self.w.write((dumps(o) + "\n").encode())
        except Exception:
            pass


CONNS = set()


async def to_all(o):
    for c in list(CONNS):
        c.send(o)
        try:
            await c.w.drain()
        except Exception:
            pass


async def to_watchers(chat_id, o, also=None):
    """Like Playdown: chat updates go only to companions watching that chat."""
    for c in list(CONNS):
        if chat_id in c.watching or c is also:
            c.send(o)
            try:
                await c.w.drain()
            except Exception:
                pass


async def lists_changed():
    await to_all({"ev": "sessions", "sessions": all_sessions()})
    await to_all(workspaces_ev())


async def ack(chat_id, cid, why, only=None):
    """A message that was not sent (Playdown never sends `ok:true`: the turn
    with the `cid` is the answer). `only`: to that companion alone, as
    Playdown answers "gone" (nobody watches a chat that does not exist)."""
    if OLD or not cid:
        return
    ev = {"ev": "ui_ack", "id": chat_id, "cid": cid, "ok": False, "why": why}
    if only is not None:
        only.send(ev)
    else:
        await to_watchers(chat_id, ev)


async def on_send(conn, m):
    """ui_send: like the desktop composer. Refused while busy; otherwise the
    user's turn shows up (with its cid) after ~300 ms, then the reply."""
    chat = CHATS.get(m.get("id"))
    cid = m.get("cid")
    if cid is not None and not (isinstance(cid, str) and CID_OK.fullmatch(cid)):
        print("UI ui_send with a bad cid, not sent:", repr(cid), flush=True)
        return
    if chat is None:
        await ack(m.get("id"), cid, "gone", only=conn)
        return
    if cid and cid in chat.cids:
        print("UI ui_send repeated cid, ignored:", cid, flush=True)
        return
    text = m.get("text") or ""
    files = [f.get("name") for f in m.get("files", []) if isinstance(f, dict)]
    if switch["busy"] or chat.busy:
        await ack(chat.id, cid, "busy")
        return
    if not text.strip() and not files:
        await ack(chat.id, cid, "empty")
        return
    if cid:
        chat.cids.append(cid)
    chat.busy = True
    await asyncio.sleep(0.3)
    turn = {"k": chat.key(), "d": False, "ts": now_ms(), "u": text, "rows": []}
    if files:
        turn["fl"] = files
    if cid and not OLD:
        turn["cid"] = cid
    chat.turns.append(turn)
    ix = len(chat.turns) - 1
    await to_watchers(chat.id, chat.ui(frm=ix))
    await lists_changed()
    await asyncio.sleep(0.5)
    turn["rows"] = [{"t": "think", "on": True, "ms": 0}]
    await to_watchers(chat.id, chat.ui(frm=ix))
    await asyncio.sleep(0.5)
    turn["rows"] = [{"t": "think", "on": False, "ms": 500},
                    {"t": "text", "x": "Got it — you said: **" + text + "**" + (f"\n\nFiles: {', '.join(files)}" if files else "")}]
    turn.update({"d": True, "te": now_ms(), "ms": 1300})
    chat.busy = False
    await to_watchers(chat.id, chat.ui(frm=ix))
    await lists_changed()


async def streamer():
    """The chat that never stops: a new assistant turn every few seconds,
    written in steps like a real reply."""
    chat = CHATS["c2"]
    tick = 0
    while True:
        await asyncio.sleep(STREAM_EVERY)
        if not switch["stream"] or chat.busy:
            continue
        tick += 1
        chat.busy = True
        turn = {"k": chat.key(), "d": False, "ts": now_ms(), "u": f"Tick {tick}: anything new?", "rows": []}
        chat.turns.append(turn)
        ix = len(chat.turns) - 1
        await to_watchers(chat.id, chat.ui(frm=ix))
        parts = [f"Tick {tick}.", " Checking the build", " — all green.", f"\n\n| run | result |\n|---|---|\n| {tick} | ok |"]
        text = ""
        for p in parts:
            await asyncio.sleep(0.4)
            text += p
            turn["rows"] = [{"t": "text", "x": text}]
            if tick % 3 == 0:
                turn["rows"].append({"t": "tool", "n": "Bash", "v": "Ran", "d": "make check", "s": "run", "cmd": "make check"})
            await to_watchers(chat.id, chat.ui(frm=ix))
        if tick % 3 == 0:
            turn["rows"][-1].update({"s": "ok", "out": "all checks passed"})
        if tick % 5 == 0:
            turn["rows"].append(workflow_row(ix))
        turn.update({"d": True, "te": now_ms(), "ms": 1600})
        chat.busy = False
        await to_watchers(chat.id, chat.ui(frm=ix))


async def poll_cmd():
    while True:
        await asyncio.sleep(0.5)
        if not os.path.exists(CMD_FILE):
            continue
        c = open(CMD_FILE).read().strip()
        os.remove(CMD_FILE)
        print("CMD", c, flush=True)
        try:
            words = c.split()
            if c in ("busy on", "busy off"):
                switch["busy"] = c.endswith("on")
            elif c in ("stream on", "stream off"):
                switch["stream"] = c.endswith("on")
            elif words[:1] == ["rewind"] and len(words) == 3 and words[1] in CHATS:
                chat = CHATS[words[1]]
                del chat.turns[int(words[2]):]
                await to_watchers(chat.id, chat.ui(frm=0, whole=True))
            elif c.startswith("!close "):
                ws = words[1]
                ROOTS.pop(ws, None)
                SESS[:] = [x for x in SESS if x.get("ws") != ws]
                await lists_changed()
            elif c:
                await to_all(json.loads(c))
        except Exception as e:
            print("CMD failed:", e, flush=True)


# ---- rpc (Playdown's file and meter commands) --------------------------------

SKIP = {"node_modules", ".git", "target"}
WRITE = {"write_file", "fs_write_stamped", "create_file", "create_dir", "rename_path", "delete_path", "kill_process", "import_file"}


def tree(p):
    out = []
    for n in sorted(os.listdir(p), key=lambda x: (not os.path.isdir(os.path.join(p, x)), x.lower())):
        fp = os.path.join(p, n)
        if os.path.isdir(fp):
            if n in SKIP:
                continue
            out.append({"name": n, "path": fp, "is_dir": True, "children": tree(fp)})
        else:
            out.append({"name": n, "path": fp, "is_dir": False})
    return out


def stamp(p):
    st = os.stat(p)
    return f"{st.st_mtime_ns}-{st.st_size}"


def call(cmd, a, ro):
    if cmd in WRITE and ro:
        raise Exception("this device is view-only")
    if cmd == "list_dir_tree": return {"nodes": tree(a["path"]), "truncated": False}
    if cmd == "is_dir": return os.path.isdir(a["path"])
    if cmd == "read_file": return open(a["path"]).read()
    if cmd == "fs_read_stamped": return {"text": open(a["path"]).read(), "stamp": stamp(a["path"])}
    if cmd == "write_file": open(a["path"], "w").write(a["contents"]); return None
    if cmd == "fs_write_stamped":
        p = a["path"]
        if a.get("expect") and os.path.exists(p) and stamp(p) != a["expect"]: return {"conflict": stamp(p)}
        open(p, "w").write(a["contents"]); return {"stamp": stamp(p)}
    if cmd == "create_file":
        if os.path.exists(a["path"]): raise Exception("exists")
        open(a["path"], "w").close(); return None
    if cmd == "create_dir": os.makedirs(a["path"]); return None
    if cmd == "rename_path": os.rename(a["from"], a["to"]); return None
    if cmd == "delete_path":
        shutil.rmtree(a["path"]) if os.path.isdir(a["path"]) else os.remove(a["path"]); return None
    if cmd == "is_git_repo": return os.path.isdir(os.path.join(a["path"], ".git"))
    if cmd == "default_shell": return "/bin/zsh"
    if cmd == "sys_sample": return {"cpu_busy": 0.37, "cores": 10, "mem_total": 32 << 30, "mem_used": 21 << 30, "pressure": "normal"}
    if cmd == "top_processes": return {"supported": True, "rows": [
        {"pid": 4242, "started": 1797900000, "name": "node", "app": None, "cpu": 1.8, "mem": 900 << 20, "own": False},
        {"pid": 111, "started": 1797800000, "name": "Google Chrome Helper", "app": "Google Chrome", "cpu": 0.6, "mem": 1400 << 20, "own": False},
        {"pid": 1, "started": 1797700000, "name": "Playdown", "app": "Playdown", "cpu": 0.1, "mem": 300 << 20, "own": True}]}
    if cmd == "agent_usage": return [{"session_id": "s1", "cwd": ROOTS["main"], "model": "claude-sonnet-5-5", "context_tokens": 41200,
                                      "input": 1200, "output": 9000, "cache_read": 30000, "cache_write": 2000, "cost_usd": 0.37,
                                      "limit": None, "last_activity": 1797985000}]
    if cmd in ("agent_providers", "agent_meters"): return []
    if cmd == "kill_process": print("KILL", a, flush=True); return None  # never kills anything
    if cmd == "import_file":
        name = a["name"]
        if "/" in name or "\\" in name or name in ("", ".", ".."): raise Exception("not a file name")
        dest = os.path.join(a["dir"], name); base, ext = os.path.splitext(name); i = 1
        while os.path.exists(dest): dest = os.path.join(a["dir"], f"{base} ({i}){ext}"); i += 1
        open(dest, "wb").write(base64.b64decode(a["dataBase64"])); print("UPLOAD", dest, flush=True); return dest
    if cmd == "search_in_files":
        res = []
        for d, _, fs in os.walk(a["root"]):
            for f in fs:
                fp = os.path.join(d, f)
                try:
                    for i, l in enumerate(open(fp)):
                        if a["query"].lower() in l.lower(): res.append({"path": fp, "line": i, "text": l.strip()})
                except Exception:
                    pass
        return res
    raise Exception("not available remotely: " + cmd)


# ---- one companion connection ------------------------------------------------

def have_of(m, most=WINDOW):
    out = {}
    for p in (m.get("have") or [])[:most]:
        if isinstance(p, list) and len(p) == 2 and isinstance(p[0], int) and isinstance(p[1], str):
            out[p[0]] = p[1]
    return out


async def serve(r, w):
    conn = Conn(w)
    CONNS.add(conn)
    try:
        await serve2(conn, r, w)
    except BaseException:
        import traceback
        traceback.print_exc()
    finally:
        CONNS.discard(conn)
        print("companion left", flush=True)


async def serve2(conn, r, w):
    send = conn.send
    while True:
        line = await r.readline()
        if not line:
            break
        try:
            m = json.loads(line)
        except Exception:
            continue
        op = m.get("op")
        chat = CHATS.get(m.get("id")) if isinstance(m.get("id"), str) else None
        if op == "hello":
            conn.view_only = m.get("view_only", True)
            print("hello", {k: m.get(k) for k in ("v", "caps", "view_only")}, flush=True)
            send({"ev": "hello", "v": 1, "app": "fake", "version": "0"})
            send({"ev": "sessions", "sessions": all_sessions()})
            send(workspaces_ev())
        elif op == "status":
            pass
        elif op == "sessions":
            send({"ev": "sessions", "sessions": all_sessions()}); send(workspaces_ev())
        elif op == "open":
            ws = m.get("ws") or "main"
            n = len(SESS) + 1; sid = f"t{n}"
            if ws in ROOTS:
                SESS.append({"id": sid, "label": f"Terminal {n}", "status": "idle", "ws": ws})
                scroll[sid] = f"new terminal {sid} in {ws}\r\n$ ".encode()
                print("OPEN", ws, sid, flush=True)
                await lists_changed()
        elif op == "close":
            print("CLOSE", m.get("id"), flush=True)
            SESS[:] = [x for x in SESS if x["id"] != m.get("id")]
            await lists_changed()
        elif op == "rename":
            print("RENAME", m.get("id"), m.get("name"), flush=True)
            for x in SESS:
                if x["id"] == m.get("id"):
                    if (m.get("name") or "").strip(): x["custom"] = m["name"].strip()
                    else: x.pop("custom", None)
            await lists_changed()
        elif op == "attach":
            send({"ev": "scrollback", "id": m["id"], "data": base64.b64encode(scroll.get(m["id"], b"")).decode()})
        elif op == "input":
            d = base64.b64decode(m["data"])
            send({"ev": "output", "id": m["id"], "data": base64.b64encode(d.replace(b"\r", b"\r\n")).decode()})
        elif op == "resize":
            pass
        elif op == "ui_attach" and chat:
            conn.watching.add(chat.id)
            v2 = not OLD and (m.get("v") == 2 or "have" in m)
            if v2:
                # From the first turn the phone lacks or has with another
                # hash, as Playdown does: an older phone on the same companion
                # applies the reply as "the window from `from` on", so it must
                # not have gaps.
                have = have_of(m)
                lacks = [ix for ix in range(chat.start(), len(chat.turns)) if have.get(ix) != chat.wire(ix)["h"]]
                ev = chat.ui(frm=lacks[0] if lacks else len(chat.turns), whole=True)
            else:
                ev = chat.ui(frm=0, whole=True)
            print("UI_ATTACH", chat.id, "v2" if v2 else "v1", f"have={len(m.get('have') or [])}",
                  f"sent={len(ev['turns'])}", flush=True)
            # The reply goes to the companion that asked, as Playdown does it.
            send(ev)
        elif op == "ui_detach":
            conn.watching.discard(m.get("id")); print("UI_DETACH", m.get("id"), flush=True)
        elif op == "ui_page":
            if OLD:
                send({"ev": "error", "msg": "unknown op"})
            elif chat and isinstance(m.get("before"), int) and not isinstance(m.get("before"), bool) and m["before"] >= 0:
                # As Playdown: `before` a whole number >= 0, `n` 1 to 100
                # (50 when missing), `from` the lowest index the page covers,
                # and the answer only to companions watching the chat.
                before = min(m["before"], len(chat.turns))
                n = m.get("n") if isinstance(m.get("n"), int) else 50
                n = max(1, min(n, PAGE_MOST))
                have = have_of(m, PAGE_HAVE_MOST)
                lo = max(0, before - n)
                turns = [chat.wire(ix) for ix in range(lo, before)]
                turns = [t for t in turns if have.get(t["ix"]) != t["h"]]
                print("UI_PAGE", chat.id, f"before={before}", f"sent={len(turns)}", flush=True)
                await to_watchers(chat.id, {"ev": "ui_page", "id": chat.id, "before": m["before"], "from": lo,
                                            "n": len(chat.turns), "turns": turns})
        elif op == "ui_send":
            print("UI ui_send", dumps({k: (v if k != "files" else [f.get("name") for f in v]) for k, v in m.items()}), flush=True)
            asyncio.ensure_future(on_send(conn, m))
        elif op in ("ui_allow", "ui_deny") and chat:
            print("UI", op, dumps(m), flush=True)
            chat.pending = []
            await to_watchers(chat.id, chat.ui(frm=len(chat.turns)))
            await lists_changed()
        elif op == "ui_interrupt" and chat:
            chat.busy = False
            await to_watchers(chat.id, chat.ui(frm=len(chat.turns)))
        elif op == "ui_mode" and chat:
            chat.mode = m.get("mode") or "default"
            await to_watchers(chat.id, chat.ui(frm=len(chat.turns)))
        elif op == "ui_model" and chat:
            chat.model = m.get("model") or "default"
            await to_watchers(chat.id, chat.ui(frm=len(chat.turns)))
        elif op == "ui_effort":
            print("UI", op, dumps(m), flush=True)
        elif op == "ui_history":
            send({"ev": "ui_history", "cwd": ROOTS["main"], "sessions": [
                {"id": "11111111-1111-1111-1111-111111111111", "t": "Refactor the parser", "p": "split lexer and parser", "m": 1797980000, "sz": 12345, "rid": None},
                {"id": CHATS["c1"].sid, "t": "Fix the discount bug", "p": "find out why", "m": 1797985000, "sz": 999, "rid": "c1"}]})
        elif op == "ui_pic":
            await to_watchers(m.get("id"), {"ev": "ui_pic", "id": m.get("id"), "k": m.get("k"), "n": m.get("n"), "mime": "image/png", "data": PNG}, also=conn)
        elif op == "ui_steps":
            await to_watchers(m.get("id"), {"ev": "ui_steps", "id": m.get("id"), "tool": m.get("tool"), "agent": m.get("agent"),
                                            "count": 12, "steps": [f"step {i}" for i in range(12)]}, also=conn)
        elif op == "ui_open":
            n = len(CHATS) + 1
            cid = f"c{n}"
            CHATS[cid] = Chat(cid, "New chat", f"00000000-0000-4000-8000-{n:012d}", m.get("ws") or "main", 0)
            await lists_changed()
        elif op == "client_gone":
            print("GONE", m.get("cid"), flush=True)
        elif op == "rpc" and m.get("cmd") == "workspace_open":
            path = (m.get("args") or {}).get("path") or ""
            print("WORKSPACE_OPEN", path, "ro=" + str(m.get("ro")), flush=True)
            if m.get("ro") or conn.view_only: res = {"ok": False, "error": "this device is view-only"}
            elif not os.path.isabs(path) or not os.path.isdir(path): res = {"ok": False, "error": "no such folder"}
            else:
                real = os.path.realpath(path)
                hit = [ws for ws, r in ROOTS.items() if os.path.realpath(r) == real]
                if hit: res = {"ok": True, "result": {"ws": hit[0], "existing": True}}
                else:
                    n = 1
                    while f"win-{n}" in ROOTS: n += 1
                    ROOTS[f"win-{n}"] = path
                    res = {"ok": True, "result": {"ws": f"win-{n}", "existing": False}}
                    await to_all(workspaces_ev())
            send({"ev": "rpc_result", "rid": m["rid"], "cid": m.get("cid"), **res})
        elif op == "rpc" and m.get("cmd") == "fs_watch":
            cid = m.get("cid"); root = m["args"]["path"]
            snap = lambda: {os.path.join(d, f): os.stat(os.path.join(d, f)).st_mtime_ns for d, _, fs in os.walk(root) for f in fs}

            async def watch(cid=cid):
                seen = snap()
                while conn in CONNS:
                    await asyncio.sleep(0.4)
                    now = snap()
                    ch = [p for p in now if seen.get(p) != now[p]] + [p for p in seen if p not in now]
                    if ch:
                        send({"ev": "fs_change", "cid": cid, "paths": ch}); await w.drain()
                    seen = now
            asyncio.ensure_future(watch())
            send({"ev": "rpc_result", "rid": m["rid"], "cid": cid, "ok": True, "result": None})
        elif op == "rpc":
            try:
                res = call(m["cmd"], m.get("args") or {}, m.get("ro") or conn.view_only)
                send({"ev": "rpc_result", "rid": m["rid"], "cid": m.get("cid"), "ok": True, "result": res})
            except Exception as e:
                send({"ev": "rpc_result", "rid": m["rid"], "cid": m.get("cid"), "ok": False, "error": str(e)})
        else:
            print("ignored", dumps(m)[:200], flush=True)
        await w.drain()


async def main():
    if os.path.expanduser("~/.playdown") in os.path.abspath(SOCK):
        sys.exit("refusing to listen inside ~/.playdown: that is the real Playdown's place; use a temp folder")
    if os.path.exists(SOCK):
        os.remove(SOCK)
    srv = await asyncio.start_unix_server(serve, SOCK, limit=2 ** 24)
    print("fake bridge on", SOCK, "(old desktop)" if OLD else "(chat sync v2)", flush=True)
    asyncio.ensure_future(streamer())
    asyncio.ensure_future(poll_cmd())
    async with srv:
        await srv.serve_forever()

asyncio.run(main())
