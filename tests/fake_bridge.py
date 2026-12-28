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
    FAKE_NO_EXTRAS=1    act like a Playdown before the session extras (wave 2
                        of playdown-mobile): no pv/wf/since/agent on session
                        rows, no branch on workspaces, ui_history as before
                        (two rows, no ws/cwd/q/find/paging), no list_dir.
                        Implied by FAKE_OLD_DESKTOP=1.
    FAKE_NO_DETACH=1    act like a Playdown before S-D8/S-D9 (wave 3): no
                        `caps` in its hello, `detach` answered with
                        {"ev":"error","msg":"unknown op"}, no `redraw` on
                        attach. Implied by FAKE_OLD_DESKTOP=1.
    FAKE_TAIL_EVERY     seconds between lines of `tail <id> on` (0.5)
  files and meters (waves 4 and 5, FB-8 / FB-9):
    FAKE_BEFORE_W4=1    act like a Playdown before wave 4: no git_status, no
                        stat (both "not available remotely: <cmd>"); fs_watch
                        one folder per device, keep/path ignored, answers null
    FAKE_BEFORE_W5=1    act like a Playdown before wave 5: no limits, no
                        agent_login, no meta.ctx / t0 / in / out
                        (both implied by FAKE_NO_EXTRAS=1 / FAKE_OLD_DESKTOP=1)
    FAKE_TREE_MOST      entries list_dir_tree returns before it cuts by depth
                        and says truncated (60000, as Playdown)
    FAKE_PRESSURE=null  sys_sample says pressure null (not macOS)
    FAKE_PROCS=unsupported  top_processes {supported:false, rows:[]}, kill
                        "macOS only for now"

The main window's folder (proj) is made a git project the first time
(FB-8): src/list.ts with symbols, src/api.ts and src/list.ts changed (M),
src/search.ts staged (A), src/privacy.ts new (U), src/components (6), src/__tests__ (3), JSON (good
and bad), docs/guide.md, assets/logo.png, assets/blob.bin, data/big.log
(3 MB), node_modules/ and dist/ (skipped). Deleting moves to $FAKE_DIR/.trash.

While it runs, write one command into $FAKE_DIR/cmd (it is read and removed
every half second):
    busy on | busy off      refuse ui_send with ui_ack why=busy, or not
    stream on | stream off  pause the streaming chat
    rewind <chat> <n>       keep only the first n turns (a rewind or fork)
    long <chat> <n>|off     a turn of n steps that Claude goes on writing, 4
                            times a second, or its end
    !close <ws>             that Playdown window was closed
    status <id> <st>        set a session's status: idle|working|blocked|done
    pend <chat> <kind>      re-arm the chat's pending request:
                            bash|question|question2|plan|clear
    wf <chat> on|next|off   a running workflow in that chat (row field wf)
    history on | history off  answer ui_history, or stay silent (a remote
                            folder: the app has to time out)
  chat (wave 3, FB-6):
    bg <chat> on|off        background agents/commands and a workflow running
                            in that chat (meta.bg / meta.wfs, rows with bg),
                            or all of them ended (c1 starts with them on)
    thumbs <chat>           the pictures of the chat's last turn lose their
                            thumbnails (ims "") and get them back 2 s later
    pics on | pics off      answer ui_pic, or stay silent (the app times out)
    steps on | steps off    answer ui_steps, or stay silent
    nack <why>              the next ui_send is refused with ui_ack why=<why>
                            (big|readonly|busy|starting|empty|gone) instead
    ultraok <chat> on|off   meta.ultraOk (Ultracode offered) for that chat
  terminals (wave 3, FB-7):
    tail <id> on|off        live output: a coloured log line every 0.5 s, each
                            sent as two chunks split inside a UTF-8 character
    bel <id>                a BEL (\x07) as live output
    split <id>              a line with accents, CJK and an emoji, one byte
                            per output event
    flood <id> [kb]         kb (default 80) KB of output at once: the 64 KB
                            ring wraps
    tui <id> on|off         a full-screen program starts (alternate screen,
                            mouse, bracketed paste, app cursor keys, hidden
                            cursor) or ends in that terminal (t4 runs one)
  files (wave 4, FB-8):
    edit <path> <text>      add a line to a file on the computer (path from
                            $FAKE_DIR, e.g. proj/src/list.ts): an app's save
                            with the stamp it read is then a conflict
  meters (wave 5, FB-9):
    meter <cpu%> <mem GiB>  sys_sample answers these (e.g. meter 70 25)
    meter auto              back to values that drift around 37 % / 21.0 GiB
    pressure normal|warn|critical|null
    procs supported|unsupported
    limits <5h%> <7d%>      the Claude limits in agent_meters rows and limits
    limits on|off           with limits, or none (five_hour/seven_day null)
    codex on|off            limits says Codex is logged in (with its windows)
    {...}                   any JSON line, sent to every companion as it is
"""
import asyncio, base64, collections, json, os, re, struct, sys, shutil, time, zlib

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
EXTRAS = not OLD and os.environ.get("FAKE_NO_EXTRAS") != "1"
# S-D8 `detach` and S-D9 `redraw`, said in Playdown's hello (`caps`).
DETACH = not OLD and os.environ.get("FAKE_NO_DETACH") != "1"
TAIL_EVERY = float(os.environ.get("FAKE_TAIL_EVERY", "0.5"))
switch = {"busy": os.environ.get("FAKE_BUSY") == "1", "stream": True, "history": True,
          "pics": True, "steps": True, "nack": None}
# The fake's clock for history rows and status times: fixed at start, so a
# paging cursor (`before`) stays valid for the whole run.
START_S = int(time.time())

# Three Playdown windows = three projects (FAKE_ONE_WINDOW=1 for one).
ROOTS = {"main": f"{DIR}/proj", "win-1": f"{DIR}/proj2", "win-2": f"{DIR}/proj3"}
if os.environ.get("FAKE_ONE_WINDOW"):
    ROOTS = {"main": f"{DIR}/proj"}
for root in ROOTS.values():
    os.makedirs(root, exist_ok=True)
    readme = os.path.join(root, "README.md")
    if not os.path.exists(readme):
        open(readme, "w").write(f"# {os.path.basename(root)}\n\nA fake project for the fake bridge.\n")
# Folders with no Playdown window, for a folder browser (`list_dir`) and for
# `ui_history` with `cwd`: a side project with a sub folder, and notes.
for sub in ("code/side-project/src", "code/notes"):
    os.makedirs(os.path.join(DIR, sub), exist_ok=True)
for f, text in (("code/side-project/README.md", "# side-project\n\nNot open in Playdown.\n"),
                ("code/side-project/src/main.rs", "fn main() {}\n"),
                ("code/notes/todo.md", "- water the plants\n")):
    if not os.path.exists(os.path.join(DIR, f)):
        open(os.path.join(DIR, f), "w").write(text)
CMD_FILE = os.path.join(DIR, "cmd")

SESS = [{"id": "t1", "label": "Terminal 1", "status": "idle", "ws": "main"},
        {"id": "t2", "label": "Terminal 2", "title": "build", "status": "working", "ws": "main"},
        {"id": "t3", "label": "Terminal 1", "status": "blocked", "ws": "win-1"},
        # Started with the agent command (`open {agent:true}`): `agent: true`.
        {"id": "t4", "label": "Terminal 1", "title": "claude", "status": "idle", "ws": "win-2", "agent": True}]
SESS = [s for s in SESS if s["ws"] in ROOTS]
# The terminals' screens (Term objects, made below with the fixtures).
TERMS = {}
# Ids for new terminals and chats: never one that was used before.
next_id = {"t": 5, "c": 3, "p": 2}
# The branch of each window's folder (S-D2), as Playdown reads it from git.
BRANCH = {"main": "main", "win-1": "feat/projects"}


def new_id(kind):
    n = next_id[kind]
    next_id[kind] += 1
    return f"{kind}{n}"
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


def make_turn(chat_id, i, total, t0, ts=None):
    """Turn `i` of a long conversation: varied, and the same every run."""
    ts = t0 + i * 90_000 if ts is None else ts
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
    if not OLD:
        # What Claude says the session has cost so far (total_cost_usd), on a finished turn.
        turn["cost"] = round(0.05 + i * 0.0213, 4)
    return turn


# ---- chat fixtures (FB-6) -------------------------------------------------------

DAY_MS = 86_400_000


def local_midnight_ms():
    lt = time.localtime()
    return int(time.mktime((lt.tm_year, lt.tm_mon, lt.tm_mday, 0, 0, 0, 0, 0, -1)) * 1000)


def c1_ts(i, total):
    """c1's turns over several days, so a phone shows day dividers: the
    window (ix 180..229) has "Mon, 22 Dec"-style (3 days ago), "Yesterday"
    and "Today"; older pages go back 6 days."""
    midnight, now = local_midnight_ms(), now_ms()
    if i >= 215:
        return now - (total + 1 - i) * 60_000
    if i >= 200:
        return midnight - DAY_MS + 14 * 3_600_000 + (i - 200) * 90_000
    if i >= 180:
        return midnight - 3 * DAY_MS + 10 * 3_600_000 + (i - 180) * 90_000
    return midnight - 6 * DAY_MS + 9 * 3_600_000 + i * 90_000


PLAN_MD = ("## Plan: fix the double discount\n\n"
           "1. Remove the second `apply_discount` call in `src/cart.rs`.\n"
           "2. Add a test for a cart with a promo code.\n"
           "3. Run `cargo test --lib cart`.\n\n"
           "| Step | Risk |\n|---|---|\n| 1 | low |\n| 2 | none |")


def plan_and_error_rows():
    """ix 220: a plan row, and tool rows that failed (`s: "err"`)."""
    return [{"t": "tool", "n": "ExitPlanMode", "v": "Plan", "d": "## Plan: fix the double discount", "s": "ok", "plan": PLAN_MD},
            {"t": "tool", "n": "Bash", "v": "Ran", "d": "cargo test --lib promo", "s": "err", "cmd": "cargo test --lib promo",
             "out": "error[E0425]: cannot find value `rate` in this scope\n --> src/promo/mod.rs:12:9\n"
                    "error: could not compile `shop` (lib) due to 1 previous error"},
            {"t": "tool", "n": "Edit", "v": "Edit", "d": "src/promo/mod.rs", "s": "err",
             "out": "<tool_use_error>String to replace not found in file.</tool_use_error>"}]


def background_rows(on):
    """ix 221: background tasks, with every `bg` label Playdown sends. `on`:
    an agent and a command still run (meta.bg lists them); off: they ended."""
    rows = []
    if on:
        rows.append({"t": "tool", "n": "Agent", "v": "Agent", "d": "code-reviewer \u00b7 Review the change", "s": "run",
                     "id": "bg-ag1", "bg": "running", "now": "Reading src/cart.rs",
                     "kids": [{"t": "text", "x": "Reading the diff\u2026"},
                              {"t": "tool", "n": "Read", "v": "Read", "d": "src/cart.rs", "s": "ok"},
                              {"t": "tool", "n": "Grep", "v": "Search", "d": "apply_discount  in src", "s": "run"}]})
        rows.append({"t": "tool", "n": "Bash", "v": "Run", "d": "npm run dev", "s": "run", "id": "bg-cmd1", "bg": "running",
                     "cmd": "npm run dev", "out": "VITE v6.0.0  ready in 412 ms\n  \u279c  Local:   http://localhost:5173/"})
    else:
        rows.append({"t": "tool", "n": "Agent", "v": "Agent", "d": "code-reviewer \u00b7 Review the change", "s": "ok",
                     "id": "bg-ag1", "bg": "done", "ms": 95000, "res": "Looks right. One caveat: **rounding** differs.",
                     "kids": [{"t": "text", "x": "Reading the diff\u2026"},
                              {"t": "tool", "n": "Read", "v": "Read", "d": "src/cart.rs", "s": "ok"}]})
        rows.append({"t": "tool", "n": "Bash", "v": "Run", "d": "npm run dev", "s": "off", "id": "bg-cmd1", "bg": "stopped",
                     "cmd": "npm run dev", "out": "VITE v6.0.0  ready in 412 ms"})
    rows += [
        {"t": "tool", "n": "Agent", "v": "Agent", "d": "explorer \u00b7 Map the promo code", "s": "off", "id": "bg-ag2",
         "bg": "stopped", "ms": 42000},
        {"t": "tool", "n": "Agent", "v": "Agent", "d": "tester \u00b7 Run the slow suite", "s": "off", "id": "bg-ag3",
         "bg": "no result"},
        {"t": "tool", "n": "Bash", "v": "Run", "d": "npm run e2e", "s": "err", "id": "bg-cmd2", "bg": "failed",
         "cmd": "npm run e2e", "out": "1 failed, 41 passed"},
        {"t": "tool", "n": "Bash", "v": "Run", "d": "npm run lint", "s": "ok", "id": "bg-cmd3", "bg": "done",
         "cmd": "npm run lint", "out": "no problems"},
        {"t": "tl", "w": "Agent", "n": "Map the promo code", "ok": False, "e": "stopped"},
        {"t": "tl", "w": "Command", "n": "npm run e2e", "ok": False, "e": "Exit code 1"},
    ]
    if not on:
        rows.append({"t": "tl", "w": "Agent", "n": "Review the change", "ok": True, "e": "completed"})
    return rows


def set_fixtures(chat, bg_on):
    """Put the FB-6 rows into c1's turns 220..222 (inside the window)."""
    t220, t221, t222 = chat.turns[220], chat.turns[221], chat.turns[222]
    base = [r for r in t220["rows"] if r.get("n") not in ("ExitPlanMode",) and r.get("s") != "err"]
    t220["rows"] = base[:-1] + plan_and_error_rows() + base[-1:]
    keep = [r for r in t221["rows"] if not r.get("id", "").startswith("bg-") and r.get("t") != "tl"]
    t221["rows"] = keep[:-1] + background_rows(bg_on) + keep[-1:]
    keep = [r for r in t222["rows"] if r.get("n") != "Workflow"]
    t222["rows"] = keep[:-1] + [workflow_row(222, running=bg_on)] + keep[-1:]
    chat.bg_on = bg_on


def five_s(ms):
    """An elapsed time as Playdown sends it: whole 5 s steps."""
    return max(0, ms) // 5000 * 5000


def png(w, h, row):
    """A PNG from its rows (RGB bytes), standard library only."""
    raw = bytearray()
    for y in range(h):
        raw.append(0)
        raw += row(y)
    chunk = lambda t, d: struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d) & 0xFFFFFFFF)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(bytes(raw), 6)) + chunk(b"IEND", b""))


def gradient_row(w, h, noise_every=0):
    """Rows of a picture: colour bands across, a gradient down. With
    `noise_every`, a smooth gradient across too and a little noise on every
    n-th row, so it does not compress to nothing (a photo-sized payload)."""
    def row(y):
        out = bytearray(w * 3)
        seed = (y * 2654435761) & 0xFFFFFFFF
        noisy = noise_every and y % noise_every == 0
        for x in range(w):
            n = 0
            if noisy:
                seed = (seed * 1103515245 + 12345) & 0x7FFFFFFF
                n = (seed >> 16) & 1
            across = x * 255 // w if noise_every else (x * 8 // w) * 32
            out[3 * x] = (across + n) & 0xFF
            out[3 * x + 1] = (y * 255 // h) & 0xFF
            out[3 * x + 2] = 160 - ((x if noise_every else (x * 8 // w) * w // 8) + y) * 120 // (w + h)
        return out
    return row


PICS = {}


def picture(name):
    """The fixtures' pictures as base64, made once: `small` (320x200, the
    first picture of c1-last), `big` (1600x1200, about 0.9 M characters of
    base64, near the 1.2 M Playdown sends at most), `thumb` (144x90, a
    thumbnail: Playdown's are JPEG, these PNG)."""
    if name not in PICS:
        w, h, noise = {"small": (320, 200, 0), "big": (1600, 1200, 4), "thumb": (144, 90, 0)}[name]
        PICS[name] = base64.b64encode(png(w, h, gradient_row(w, h, noise))).decode()
    return PICS[name]


def data_url(mime, data):
    return f"data:{mime};base64,{data}"


def first_chat_last_turn(ts):
    """The turn the old fake bridge had: pictures, every kind of tool card.
    Two pictures: a small one and a big one (`ui_pic` n=0 / n=1)."""
    if OLD:
        ims, i = ["data:image/png;base64," + PNG], 1
    else:
        ims, i = [data_url("image/png", picture("thumb"))] * 2, 2
    return {"k": "c1-last", "d": True, "ts": ts, "u": "The discount is applied twice on the cart page. Can you find out why?",
            "ims": ims, "i": i, "ms": 38000, **({} if OLD else {"cost": 4.93}),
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
    def __init__(self, cid, title, sid, ws, count, pending=None, ts_of=None):
        self.id, self.title, self.sid, self.ws = cid, title, sid, ws
        t0 = now_ms() - (count + 2) * 90_000
        self.turns = [make_turn(cid, i, count, t0, ts_of(i, count) if ts_of else None) for i in range(count)]
        # Effort (`ui_effort`): None = auto; Ultracode on/off; whether it is offered.
        self.effort, self.ultra, self.ultra_ok = None, False, True
        self.cost = 0.37
        # S-D10: when the session started (meta.t0); the design's "1h 2m running".
        self.t0 = now_ms() - 62 * 60_000
        # FB-6 background tasks running (c1 only: the rows are in its turns).
        self.bg_on = False
        self.bg_t0 = now_ms() - 65_000
        # Pictures sent from a phone, for ui_pic: (turn key, n) -> (mime, data).
        self.pics = {}
        self.pending = pending or []
        self.busy = False
        # A turn finished and nobody started another: Playdown says `done`.
        self.done = False
        self.custom = None
        # A running workflow: {"nm", "ph": [names], "cur": index, "t0": ms}.
        self.wf = None
        self.mode = "default"
        self.model = "sonnet"
        self.cids = collections.deque(maxlen=CIDS_KEPT)
        self.next_key = count

    def key(self):
        self.next_key += 1
        return f"{self.id}-{self.next_key}"

    def status(self):
        return "blocked" if self.pending else "working" if self.busy else "done" if self.done else "idle"

    def meta(self):
        m = {"st": self.status(), "busy": self.busy, "starting": False, "mode": self.mode, "model": self.model,
             "modelName": "Sonnet 5.5" if self.model == "sonnet" else self.model, "effort": self.effort, "ultra": self.ultra,
             "tok": 41200, "cost": self.cost, "cwd": ROOTS.get(self.ws, ROOTS["main"]),
             "models": [{"v": "default", "t": "Default", "s": "recommended"}, {"v": "sonnet", "t": "Sonnet 5.5", "s": "fast"},
                        {"v": "opus", "t": "Opus 5.5", "s": "most capable"}],
             "levels": [["low", "Low"], ["medium", "Medium"], ["high", "High"], ["max", "Max"]] if OLD else
                       [["low", "Low"], ["medium", "Medium"], ["high", "High"], ["xhigh", "Extra high"], ["max", "Max"]],
             "modes": [["default", "Ask", "ask before edits", False], ["acceptEdits", "Accept edits", "edits without asking", False],
                       ["plan", "Plan", "plan first", False], ["bypassPermissions", "Bypass", "no questions asked", True]],
             "ultraOk": self.ultra_ok, "wfs": [], "bg": []}
        if not OLD:
            m["sid"] = self.sid
            m["fork"] = True  # `ui_open` takes `fork`
        if W5:
            # S-D10: the context window of the model (tok of it = Context %), and the start.
            m["ctx"] = 200000
            m["t0"] = self.t0
            m["in"], m["out"] = 1_254_300, 98_120  # totals of the Claude process
        if self.bg_on:
            now = now_ms()
            m["bg"] = [{"id": "bg-ag1", "k": "agent", "nm": "Review the change", "ty": "code-reviewer",
                        "ln": "Reading src/cart.rs", "el": five_s(now - self.bg_t0)},
                       {"id": "bg-cmd1", "k": "cmd", "nm": "npm run dev", "ty": "", "ln": "", "el": five_s(now - self.bg_t0 + 120_000)}]
            m["wfs"] = [{"id": "wf222", "nm": "fix-discount",
                         "ag": [["Write the fix", "Editing src/cart.rs"], ["Run the tests", "cargo test --lib cart"]]}]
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
        row = {"id": self.id, "label": "Claude", "title": self.title, "status": self.status(), "kind": "claude-ui", "ws": self.ws}
        if self.custom:
            row["custom"] = self.custom
        if EXTRAS and self.pending:
            row["pv"] = preview(self.pending[0])
        if EXTRAS and self.wf:
            w = self.wf
            row["wf"] = {"nm": w["nm"], "cur": w["cur"] + 1, "of": len(w["ph"]), "el": now_ms() - w["t0"]}
        return row


def preview(p):
    """S-D1 `pv`: the first pending request, without the bulky parts (diff,
    the other questions, the plan's text)."""
    out = {k: p[k] for k in ("r", "n", "v", "d", "cmd") if k in p}
    if p.get("q"):
        out["q"] = p["q"][:1]
    if "plan" in p:
        out["plan"] = True
    return out


CHATS = {
    "c1": Chat("c1", "Fix the discount bug", "8f0c2a5e-1b7d-4c39-9a51-0d6e2f4b7a10", "main", 229,
               pending=[{"r": "p1", "n": "Bash", "v": "Run", "d": "cargo test", "cmd": "cargo test --lib cart",
                         "always": "Always allow `cargo test`"}], ts_of=None if OLD else c1_ts),
    "c2": Chat("c2", "Live stream demo", "3a9d7e21-6c4f-4b88-b2e0-5f1c9d0a8e33", "main", 60),
}
CHATS["c1"].turns.append(first_chat_last_turn(now_ms() - 60_000))
if not OLD:
    set_fixtures(CHATS["c1"], True)
    CHATS["c1"].cost = 4.93


# When each session entered its status (S-D1 `since`, ms). Seeded so the
# list reads like a real afternoon; afterwards set whenever a status changes.
SINCE = {"t1": ("idle", START_S * 1000 - 2 * 3600_000), "t2": ("working", START_S * 1000 - 4 * 60_000),
         "t3": ("blocked", START_S * 1000 - 2 * 60_000), "t4": ("idle", START_S * 1000 - 25 * 60_000),
         "c1": ("blocked", START_S * 1000 - 60_000), "c2": ("idle", START_S * 1000 - 10 * 60_000)}


def all_sessions():
    rows = [dict(s) for s in SESS] + [c.session() for c in CHATS.values() if c.ws in ROOTS]
    for r in rows:
        was = SINCE.get(r["id"])
        if not was or was[0] != r["status"]:
            SINCE[r["id"]] = was = (r["status"], now_ms())
        if EXTRAS:
            r["since"] = was[1]
        else:
            r.pop("agent", None)
    return rows


def workspaces_ev():
    out = []
    ss_all = all_sessions()
    for ws, root in ROOTS.items():
        ss = [s for s in ss_all if s["ws"] == ws]
        w = {"ws": ws, "root": root, "name": os.path.basename(root), "open": True,
             "sessions": len(ss), "blocked": sum(1 for s in ss if s["status"] == "blocked")}
        if EXTRAS and ws in BRANCH:
            w["branch"] = BRANCH[ws]
        out.append(w)
    return {"ev": "workspaces", "workspaces": out}


# ---- companions -------------------------------------------------------------

class Conn:
    def __init__(self, w):
        self.w = w
        self.watching = set()
        self.view_only = True
        # Folder watches of this companion's devices: (cid, path) -> task.
        self.watches = {}
        # The terminal this companion's devices sized last: Playdown covers it
        # in its window ("in use on another device") until it is let go.
        self.held = None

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


IMAGE_TYPES = ("image/jpeg", "image/png", "image/gif", "image/webp")
B64_OK = re.compile(r"[A-Za-z0-9+/]+={0,2}")
MAX_FILES, MAX_TEXT, MAX_FILE_B64, MAX_UPLOAD = 6, 64_000, 8_000_000, 8 * 1024 * 1024
UPLOADS = os.path.join(DIR, "uploads")
upload_n = [0]


def attached_of(files):
    """As Playdown (remote.ts attachedOf): the first 6, each with a name of at
    most 200 characters, a mime type of at most 100 and base64 data of at
    most 8 M characters; anything else is left out."""
    out = []
    for f in (files if isinstance(files, list) else [])[:MAX_FILES]:
        ok = (isinstance(f, dict) and isinstance(f.get("name"), str) and len(f["name"]) <= 200
              and isinstance(f.get("mime"), str) and len(f["mime"]) <= 100
              and isinstance(f.get("data"), str) and 0 < len(f["data"]) <= MAX_FILE_B64 and B64_OK.fullmatch(f["data"]))
        if ok:
            out.append(f)
        else:
            print("UI ui_send file left out:", repr(f.get("name") if isinstance(f, dict) else f)[:80], flush=True)
    return out


def save_upload(f):
    """A file that is not a picture: saved, as Playdown saves it under
    ~/.playdown/uploads, but in the fake's folder. None when too large."""
    try:
        data = base64.b64decode(f["data"])
    except Exception:
        return None
    if len(data) > MAX_UPLOAD:
        print("UI ui_send file too large, left out:", f["name"], len(data), flush=True)
        return None
    upload_n[0] += 1
    folder = os.path.join(UPLOADS, str(upload_n[0]))
    os.makedirs(folder, exist_ok=True)
    path = os.path.join(folder, os.path.basename(f["name"]) or "file")
    with open(path, "wb") as out:
        out.write(data)
    return path


async def on_send(conn, m):
    """ui_send: like the desktop composer. Refused while busy; otherwise the
    user's turn shows up (with its cid) after ~300 ms, then the reply.
    Pictures become `i` and `ims` (thumbnails "" at first, filled a moment
    later); other files are saved and named in `fl`."""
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
    if switch["nack"]:
        why, switch["nack"] = switch["nack"], None
        print("UI ui_send refused by `nack`:", why, flush=True)
        await ack(chat.id, cid, why)
        return
    raw = m.get("text")
    text = raw.strip() if isinstance(raw, str) and len(raw) <= MAX_TEXT else ""
    files = attached_of(m.get("files")) if not OLD else [f for f in m.get("files", []) if isinstance(f, dict)]
    if not text and not files:
        await ack(chat.id, cid, "empty")
        return
    if switch["busy"] or chat.busy:
        await ack(chat.id, cid, "busy")
        return
    if cid:
        chat.cids.append(cid)
    images = [f for f in files if f.get("mime") in IMAGE_TYPES]
    saved = [(f["name"], p) for f in files if f.get("mime") not in IMAGE_TYPES for p in [save_upload(f)] if p]
    if OLD:
        images, saved = [], [(f.get("name"), "") for f in files]
    if not text and not images and not saved:
        if cid in chat.cids:
            chat.cids.remove(cid)
        await ack(chat.id, cid, "empty")
        return
    chat.busy = True
    chat.done = False
    await asyncio.sleep(0.3)
    turn = {"k": chat.key(), "d": False, "ts": now_ms(), "u": text, "rows": []}
    if saved:
        turn["fl"] = [n for n, _ in saved]
    if images:
        turn["i"] = len(images)
        turn["ims"] = [""] * len(images)
        for n, f in enumerate(images):
            chat.pics[(turn["k"], n)] = (f["mime"], f["data"])
    if cid and not OLD:
        turn["cid"] = cid
    chat.turns.append(turn)
    ix = len(chat.turns) - 1
    await to_watchers(chat.id, chat.ui(frm=ix))
    await lists_changed()
    await asyncio.sleep(0.5)
    if images:
        # The thumbnails are ready (Playdown makes ~144 px JPEGs; the fake
        # shows a small picture as it came, a big one as its own PNG).
        turn["ims"] = [data_url(f["mime"], f["data"]) if len(f["data"]) <= 150_000 else data_url("image/png", picture("thumb"))
                       for f in images]
    turn["rows"] = [{"t": "think", "on": True, "ms": 0}]
    await to_watchers(chat.id, chat.ui(frm=ix))
    await asyncio.sleep(0.5)
    said = "Got it \u2014 you said: **" + text + "**"
    if images:
        said += f"\n\nPictures: {len(images)}"
    if saved:
        said += "\n\nFiles: " + ", ".join(n for n, _ in saved)
        if not OLD:
            said += "\n\nAttached file" + ("s" if len(saved) > 1 else "") + ": " + ", ".join(p for _, p in saved)
    turn["rows"] = [{"t": "think", "on": False, "ms": 500}, {"t": "text", "x": said}]
    turn.update({"d": True, "te": now_ms(), "ms": 1300})
    if not OLD:
        chat.cost = round(chat.cost + 0.0123, 4)
        turn["cost"] = chat.cost
    chat.busy = False
    chat.done = True
    await to_watchers(chat.id, chat.ui(frm=ix))
    await lists_changed()


async def set_effort(chat, m):
    """ui_effort, as Playdown: ignored while the chat works; otherwise it is
    `/effort <level>` (or `/effort ultracode on|off`) sent to Claude, which
    answers by itself: a turn that shows as a divider ("Effort: High")."""
    level = m.get("level")
    if chat.busy:
        print("UI ui_effort ignored: busy", flush=True)
        return
    if level == "ultracode":
        on = m.get("on") is True
        chat.ultra = on
        u, div = f"/effort ultracode {'on' if on else 'off'}", f"Ultracode {'on' if on else 'off'}"
    elif level == "auto" or level in ("low", "medium", "high", "xhigh", "max"):
        chat.effort = None if level == "auto" else level
        u, div = f"/effort {level}", f"Effort: {level.capitalize()}"
    else:
        print("UI ui_effort ignored: unknown level", repr(level), flush=True)
        return
    ts = now_ms()
    chat.turns.append({"k": chat.key(), "d": True, "ts": ts, "te": ts + 200, "u": u, "c": "/effort", "div": div})
    await to_watchers(chat.id, chat.ui(frm=len(chat.turns) - 1))


async def refill_thumbs(chat):
    """`thumbs <chat>`: the last turn's thumbnails are not made yet ("")."""
    turn = next((t for t in reversed(chat.turns) if t.get("ims")), None)
    if turn is None:
        raise Exception(f"no pictures in {chat.id}")
    kept = list(turn["ims"])
    turn["ims"] = [""] * len(kept)
    await to_watchers(chat.id, chat.ui(frm=chat.turns.index(turn)))
    await asyncio.sleep(2.0)
    turn["ims"] = kept
    await to_watchers(chat.id, chat.ui(frm=chat.turns.index(turn)))


def pic_of(chat, k, n):
    """(mime, base64) of picture n of turn k, or None (Playdown then sends nothing)."""
    if chat is None or not isinstance(n, int):
        return None
    if k == "c1-last" and chat.id == "c1" and not OLD:
        return {0: ("image/png", picture("small")), 1: ("image/png", picture("big"))}.get(n)
    if k == "c1-last" and chat.id == "c1":
        return ("image/png", PNG) if n == 0 else None
    return chat.pics.get((k, n))


async def streamer():
    """The chat that never stops: a new assistant turn every few seconds,
    written in steps like a real reply."""
    tick = 0
    while True:
        await asyncio.sleep(STREAM_EVERY)
        chat = CHATS.get("c2")
        # Closed, paused, busy with something else, or waiting for an answer.
        if chat is None or not switch["stream"] or chat.busy or chat.pending:
            continue
        tick += 1
        chat.busy = True
        chat.done = False
        turn = {"k": chat.key(), "d": False, "ts": now_ms(), "u": f"Tick {tick}: anything new?", "rows": []}
        chat.turns.append(turn)
        ix = len(chat.turns) - 1
        await to_watchers(chat.id, chat.ui(frm=ix))
        # working: every list says so (and `since` moves).
        await lists_changed()
        parts = [f"Tick {tick}.", " Checking the build", " — all green.", f"\n\n| run | result |\n|---|---|\n| {tick} | ok |"]
        text, stopped = "", False
        for p in parts:
            await asyncio.sleep(0.4)
            if CHATS.get("c2") is not chat or not chat.busy:
                stopped = True  # closed, or stopped (ui_interrupt) meanwhile
                break
            text += p
            turn["rows"] = [{"t": "text", "x": text}]
            if tick % 3 == 0:
                turn["rows"].append({"t": "tool", "n": "Bash", "v": "Ran", "d": "make check", "s": "run", "cmd": "make check"})
            await to_watchers(chat.id, chat.ui(frm=ix))
        if CHATS.get("c2") is not chat:
            continue
        if stopped:
            # Stopped by the phone: the turn ends where it was.
            for row in turn["rows"]:
                if row.get("s") == "run":
                    row["s"] = "off"
            turn.update({"d": True, "te": now_ms(), "ms": 800})
            await to_watchers(chat.id, chat.ui(frm=ix))
            continue
        if tick % 3 == 0:
            turn["rows"][-1].update({"s": "ok", "out": "all checks passed"})
        if tick % 5 == 0:
            turn["rows"].append(workflow_row(ix))
        turn.update({"d": True, "te": now_ms(), "ms": 1600})
        chat.busy = False
        # working -> done: the "finished" an app can alert on.
        chat.done = True
        await to_watchers(chat.id, chat.ui(frm=ix))
        await lists_changed()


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
            elif words[:1] == ["long"] and len(words) == 3 and words[1] in CHATS:
                if words[2] == "off":
                    CHATS[words[1]].busy = False
                else:
                    asyncio.ensure_future(long_turn(CHATS[words[1]], int(words[2])))
            elif c.startswith("!close "):
                ws = words[1]
                ROOTS.pop(ws, None)
                SESS[:] = [x for x in SESS if x.get("ws") != ws]
                await lists_changed()
            elif c in ("history on", "history off"):
                switch["history"] = c.endswith("on")
            elif words[:1] == ["status"] and len(words) == 3:
                await set_status(words[1], words[2])
            elif words[:1] == ["pend"] and len(words) == 3:
                await set_pending(words[1], words[2])
            elif words[:1] == ["wf"] and len(words) == 3:
                await set_workflow(words[1], words[2])
            elif words[:1] in (["tail"], ["bel"], ["split"], ["flood"], ["tui"]):
                await term_cmd(words)
            elif words[:1] == ["bg"] and len(words) == 3 and words[2] in ("on", "off"):
                chat = CHATS.get(words[1])
                if chat is None or len(chat.turns) < 223 or OLD:
                    raise Exception("bg works on c1 (its turns 220..222 hold the rows)")
                set_fixtures(chat, words[2] == "on")
                chat.bg_t0 = now_ms() - 65_000
                await to_watchers(chat.id, chat.ui(frm=220))
            elif words[:1] == ["thumbs"] and len(words) == 2 and words[1] in CHATS:
                asyncio.ensure_future(refill_thumbs(CHATS[words[1]]))
            elif c in ("pics on", "pics off"):
                switch["pics"] = c.endswith("on")
            elif c in ("steps on", "steps off"):
                switch["steps"] = c.endswith("on")
            elif words[:1] == ["nack"] and len(words) == 2:
                switch["nack"] = words[1]
            elif words[:1] == ["ultraok"] and len(words) == 3 and words[1] in CHATS:
                CHATS[words[1]].ultra_ok = words[2] == "on"
                await to_watchers(words[1], CHATS[words[1]].ui(frm=len(CHATS[words[1]].turns)))
            elif words[:1] == ["edit"] and len(words) >= 3:
                await fake_edit(c.split(None, 1)[1])
            elif words[:1] == ["meter"] and len(words) == 2 and words[1] == "auto":
                METER["cpu"] = METER["mem"] = None
            elif words[:1] == ["meter"] and len(words) == 3:
                METER["cpu"] = max(0.0, min(float(words[1]), 100.0)) / 100
                METER["mem"] = int(max(0.0, min(float(words[2]), MEM_TOTAL / GiB)) * GiB)
            elif words[:1] == ["pressure"] and len(words) == 2 and words[1] in ("normal", "warn", "critical", "null"):
                METER["pressure"] = None if words[1] == "null" else words[1]
            elif c in ("procs supported", "procs unsupported"):
                globals()["PROCS_SUPPORTED"] = c.endswith(" supported")
            elif words[:1] == ["limits"] and len(words) == 2 and words[1] in ("on", "off"):
                LIMITS["on"] = words[1] == "on"
            elif words[:1] == ["limits"] and len(words) == 3:
                LIMITS["five"], LIMITS["seven"], LIMITS["on"] = float(words[1]), float(words[2]), True
            elif c in ("codex on", "codex off"):
                LIMITS["codex"] = c.endswith("on")
            elif c:
                await to_all(json.loads(c))
        except Exception as e:
            print("CMD failed:", e, flush=True)


STATUSES = ("idle", "working", "blocked", "done")


async def set_status(sid, st):
    """`status <id> <st>`: as if the session got there by itself. A chat
    that is to be blocked gets a Bash request to answer; one that is to be
    idle or done loses what it waited for."""
    if st not in STATUSES:
        raise Exception(f"status is one of {'|'.join(STATUSES)}")
    chat = CHATS.get(sid)
    term = next((x for x in SESS if x["id"] == sid), None)
    if chat:
        if st == "blocked":
            if not chat.pending:
                chat.pending = [pending_of("bash")]
        else:
            chat.pending = []
            chat.busy = st == "working"
            chat.done = st == "done"
        await to_watchers(chat.id, chat.ui(frm=len(chat.turns)))
    elif term:
        term["status"] = st
    else:
        raise Exception(f"no session {sid}")
    await lists_changed()


def pending_of(kind):
    """A permission request as Playdown sends it in `ui` (`pending[]`), with
    a new request id (`p2`, `p3`, ...)."""
    r = new_id("p")
    if kind == "bash":
        return {"r": r, "n": "Bash", "v": "Run", "d": "pnpm test", "cmd": "pnpm test", "always": "Always allow `pnpm test`"}
    ship = {"q": "Ship 1.0.1 to the store?", "h": "Release", "m": False,
            "o": [{"l": "Ship it", "d": "Upload the build and send it for review"},
                  {"l": "Wait", "d": "Keep it for tomorrow's batch"}]}
    if kind == "question":
        return {"r": r, "n": "AskUserQuestion", "q": [ship]}
    if kind == "question2":
        checks = {"q": "Which checks should run before the upload?", "h": "Checks", "m": True,
                  "o": [{"l": "Unit tests", "d": "cargo test, about a minute"},
                        {"l": "Lint", "d": "clippy and rustfmt"},
                        {"l": "End-to-end", "d": "the slow suite, about ten minutes"}]}
        return {"r": r, "n": "AskUserQuestion", "q": [ship, checks]}
    if kind == "plan":
        return {"r": r, "n": "ExitPlanMode", "plan": "## Plan: fix the double discount\n\n"
                "1. Remove the second `apply_discount` call in `src/cart.rs`.\n"
                "2. Add a test for a cart with a promo code.\n"
                "3. Run `cargo test --lib cart`."}
    raise Exception("pend kind is bash|question|question2|plan|clear")


async def set_pending(sid, kind):
    """`pend <chat> <kind>`: the chat waits for that answer now."""
    chat = CHATS.get(sid)
    if not chat:
        raise Exception(f"no chat {sid} (terminals have no pending requests)")
    chat.pending = [] if kind == "clear" else [pending_of(kind)]
    if chat.pending:
        chat.busy = chat.done = False
    print("PEND", sid, kind, chat.pending[0]["r"] if chat.pending else "", flush=True)
    await to_watchers(chat.id, chat.ui(frm=len(chat.turns)))
    await lists_changed()


async def set_workflow(sid, what):
    """`wf <chat> on|next|off`: a workflow of 7 phases runs in that chat,
    started 62 minutes ago and in phase 3 (`wf: {nm, cur:3, of:7, el}`);
    `next` moves to the next phase, past the last it is over."""
    chat = CHATS.get(sid)
    if not chat:
        raise Exception(f"no chat {sid}")
    if what == "on":
        chat.wf = {"nm": "ship-release", "cur": 2, "t0": now_ms() - 62 * 60_000,
                   "ph": ["Explore", "Plan", "Build", "Test", "Review", "Docs", "Ship"]}
    elif what == "next" and chat.wf:
        chat.wf["cur"] += 1
        if chat.wf["cur"] >= len(chat.wf["ph"]):
            chat.wf = None
    elif what == "off":
        chat.wf = None
    else:
        raise Exception("wf <chat> on|next|off")
    await lists_changed()


# ---- terminals (FB-7) ---------------------------------------------------------
#
# Each terminal keeps what Playdown keeps: the last 64 KiB of output (cut by
# bytes, so the ring may start inside an escape sequence or a UTF-8
# character) and the DEC private modes seen in the output. `attach` gets the
# ring plus a suffix that sets the modes that differ from a fresh terminal
# (Playdown's mode_restore), to the companion that asked. Output goes to every
# companion (Playdown sends it to all; the companion filters).

SCROLLBACK_CAP = 64 * 1024
DEC_MODE = re.compile(rb"\x1b\[\?([0-9;]+)([hl])")
TUI_ON = "\x1b[?1049h\x1b[?1h\x1b[?25l\x1b[?1000h\x1b[?1002h\x1b[?1006h\x1b[?2004h"
TUI_OFF = "\x1b[?2004l\x1b[?1006l\x1b[?1002l\x1b[?1000l\x1b[?25h\x1b[?1l\x1b[?1049l"


def mode_restore(modes):
    """As Playdown: every mode whose value is not a fresh terminal's, by number."""
    out = ""
    for p in sorted(modes):
        if modes[p] != (p in (7, 12, 25)):  # wrap, blink, cursor visible: on by default
            out += f"\x1b[?{p}{'h' if modes[p] else 'l'}"
    return out.encode()


class Term:
    def __init__(self, tid, data=b""):
        self.id = tid
        self.data = bytearray()
        self.modes = {}
        self.carry = b""
        self.cols, self.rows = 80, 24
        self.tui = False           # a full-screen program runs
        self.tui_lines = collections.deque(maxlen=200)
        self.typed = ""            # the TUI's input line
        self.line = ""             # the shell's input line
        self.tail = None           # the `tail on` task
        self.tail_n = 0
        self.redrawn = 0.0         # at most one redraw a second, as Playdown
        if data:
            self.record(data)

    def record(self, data):
        scan = self.carry + data
        for params, hl in DEC_MODE.findall(scan):
            for p in params.split(b";"):
                if p:
                    self.modes[min(int(p), 65535)] = hl == b"h"
        self.carry = scan[-16:]
        self.data += data
        if len(self.data) > SCROLLBACK_CAP:
            del self.data[:len(self.data) - SCROLLBACK_CAP]

    def replay(self):
        return bytes(self.data) + mode_restore(self.modes)

    def alt(self):
        return any(self.modes.get(m) for m in (1049, 1047, 47))


def b64(data):
    return base64.b64encode(data).decode()


async def term_out(tid, *chunks):
    """Live output of terminal `tid`, one `output` event per chunk."""
    t = TERMS.get(tid)
    if t is None:
        return
    for c in chunks:
        if isinstance(c, str):
            c = c.encode()
        if not c:
            continue
        t.record(c)
        await to_all({"ev": "output", "id": tid, "data": b64(c)})


def sgr(code, text):
    return f"\x1b[{code}m{text}\x1b[0m"


def colour_chart():
    sixteen = "".join(sgr(c, "\u2588\u2588") for c in list(range(30, 38)) + list(range(90, 98)))
    backs = "".join(f"\x1b[{c}m  \x1b[0m" for c in list(range(40, 48)) + list(range(100, 108)))
    ramp = "".join(f"\x1b[38;5;{i}m\u2588" for i in range(16, 232, 4)) + "\x1b[0m"
    rgb = "".join(f"\x1b[38;2;{255 - i * 4};{i * 4};{128}m\u2588" for i in range(64)) + "\x1b[0m"
    styles = " ".join(sgr(c, w) for c, w in (("1", "bold"), ("2", "dim"), ("3", "italic"), ("4", "underline"),
                                             ("7", "inverse"), ("9", "strike"), ("1;4;31", "all red")))
    return f"16:  {sixteen}\r\nbg:  {backs}\r\n256: {ramp}\r\nrgb: {rgb}\r\n{styles}\r\n"


LISTING = (f"{sgr('1;34', 'src')}  {sgr('1;34', 'tests')}  {sgr('1;32', 'build.sh')}  "
           f"{sgr('36', 'latest')} -> src  README.md  Cargo.toml  {sgr('1;31', 'core.dump')}\r\n")


def t1_screen():
    """A shell with colours, wide and combined characters, links and a BEL
    (inside the replay: it must not ring)."""
    return ("fake terminal t1 (main)\r\n"
            "$ ls --color\r\n" + LISTING +
            "$ ./colours.sh\r\n" + colour_chart() +
            "$ cat hello.txt\r\n"
            "h\u00e9llo w\u00f6rld \u2014 \u4f60\u597d\uff0c\u4e16\u754c \u2014 \U0001f389 \u2713 e\u0301 \u250c\u2500\u252c\u2500\u2510\r\n"
            "$ npm run dev\r\n"
            "  \u279c  Local:   http://localhost:5173/\r\n"
            "  \u279c  Network: http://127.0.0.1:5173/   docs: https://playdown.app/docs\r\n"
            "  \x1b]8;;http://localhost:3000/admin\x1b\\admin panel (OSC 8 link)\x1b]8;;\x1b\\\r\n"
            "$ printf 'done\\a'\r\n"
            "done\x07\r\n"
            "$ ").encode()


def t2_screen():
    """A build that wrote more than the ring holds: the replay is the last
    64 KiB, and it starts inside a UTF-8 character on purpose."""
    head = "fake terminal t2 (building)\r\n$ cargo build --release\r\n"
    lines = []
    for i in range(1400):
        if i % 50 == 49:
            lines.append(f"\x1b[1;33mwarning\x1b[0m: unused variable `gr\u00f6\u00dfe` in crate-{i:04d} \u2014 prefix it with `_`\r\n")
        lines.append(f"\x1b[1;32m   Compiling\x1b[0m crate-{i:04d} v0.{i % 9}.{i % 5} \u2014 \u00fcbersetzt \u2713\r\n")
    body = (head + "".join(lines)).encode()
    tail = b"\x1b[1;36m    Building\x1b[0m [=======================>  ] 1312/1400: crate-1312"
    # Pad the last line until the ring's first byte is a UTF-8 continuation byte.
    for pad in range(400):
        whole = body + tail + b" " * pad
        if 0x80 <= whole[-SCROLLBACK_CAP] <= 0xBF:
            return whole
    return body + tail


def tui_frame(t):
    """One full screen of the fake full-screen program, at the terminal's size."""
    w, h = max(t.cols, 20), max(t.rows, 8)
    inner = w - 2
    def row(r, text, style=""):
        visible = text[:inner].ljust(inner)
        return f"\x1b[{r};1H\x1b[36m\u2502\x1b[0m{style}{visible}\x1b[0m\x1b[36m\u2502\x1b[0m"
    title = " fake TUI \u00b7 " + t.id + " "
    out = ["\x1b[H\x1b[2J", "\x1b[1;1H\x1b[36m\u256d" + title + "\u2500" * max(0, inner - len(title)) + "\u256e\x1b[0m"]
    out.append(row(2, f" * Claude-ish TUI   {w}x{h}   mouse + bracketed paste on", "\x1b[1;35m"))
    out.append(row(3, ""))
    room = h - 6
    shown = list(t.tui_lines)[-room:] if room > 0 else []
    for i in range(room):
        out.append(row(4 + i, " " + (shown[i] if i < len(shown) else "")))
    out.append(row(h - 2, " > " + t.typed, "\x1b[1m"))
    out.append(f"\x1b[{h - 1};1H\x1b[36m\u2570" + "\u2500" * inner + "\u256f\x1b[0m")
    out.append(f"\x1b[{h};1H\x1b[2m esc to interrupt \u00b7 ctrl+c to clear \u00b7 tail/split/bel from the cmd file\x1b[0m")
    out.append(f"\x1b[{h - 2};{4 + len(t.typed) + 1}H")
    return "".join(out).encode()


async def tui_set(t, on):
    if on and not t.tui:
        t.tui = True
        t.tui_lines.append("started (alternate screen, mouse 1000/1002/1006, paste 2004, DECCKM, cursor hidden)")
        await term_out(t.id, TUI_ON.encode() + tui_frame(t))
    elif not on and t.tui:
        t.tui = False
        await term_out(t.id, TUI_OFF + "\r\n$ ")


async def tui_redraw(t):
    if t.tui:
        await term_out(t.id, tui_frame(t))


SGR_MOUSE = re.compile(rb"\x1b\[<(\d+);(\d+);(\d+)([Mm])")
KEYS = {b"\x1bOA": "up", b"\x1bOB": "down", b"\x1bOC": "right", b"\x1bOD": "left",
        b"\x1b[A": "up", b"\x1b[B": "down", b"\x1b[C": "right", b"\x1b[D": "left",
        b"\x1b[H": "home", b"\x1b[F": "end", b"\x1b[3~": "delete", b"\x1b[5~": "page up", b"\x1b[6~": "page down",
        b"\x1b": "esc", b"\t": "tab"}


def shell_run(cmd):
    cmd = cmd.strip()
    if not cmd:
        return ""
    if cmd == "ls":
        return LISTING
    if cmd in ("colors", "colours"):
        return colour_chart()
    if cmd == "clear":
        return "\x1b[H\x1b[2J"
    if cmd == "bell":
        return "\x07"
    if cmd == "date":
        return time.strftime("%a %d %b %Y %H:%M:%S") + "\r\n"
    return f"{cmd.split()[0]}: ran on the fake computer\r\n"


async def term_input(t, d):
    """What a terminal does with typed bytes: a TUI reads keys, mouse and
    paste; a shell echoes, keeps a line and runs a few words (ls, colours,
    clear, bell, date, tui)."""
    pasted = None
    m = re.search(rb"\x1b\[200~(.*?)\x1b\[201~", d, re.S)
    if m:
        pasted = m.group(1)
        print("TERM paste", t.id, f"{len(pasted)} bytes", repr(pasted[:60]), flush=True)
        d = d[:m.start()] + d[m.end():]
    if t.tui:
        for mm in SGR_MOUSE.finditer(d):
            b, x, y, kind = mm.groups()
            what = f"mouse button={int(b)} at {int(x)},{int(y)} {'press' if kind == b'M' else 'release'}"
            print("TERM", what, t.id, flush=True)
            t.tui_lines.append(what)
        d = SGR_MOUSE.sub(b"", d)
        if pasted is not None:
            t.tui_lines.append(f"pasted {len(pasted)} bytes: {pasted[:40].decode('utf-8', 'replace')}")
        if d in KEYS:
            print("TERM key", t.id, KEYS[d], flush=True)
            t.tui_lines.append("key " + KEYS[d])
        elif d:
            for ch in d.decode("utf-8", "replace"):
                if ch == "\r":
                    if t.typed:
                        t.tui_lines.append("> " + t.typed)
                        t.tui_lines.append("fake reply to: " + t.typed)
                    t.typed = ""
                elif ch == "\x7f":
                    t.typed = t.typed[:-1]
                elif ch == "\x03":
                    t.tui_lines.append("^C (interrupt)")
                    t.typed = ""
                elif ch >= " ":
                    t.typed += ch
        await tui_redraw(t)
        return
    out = ""
    if pasted is not None:
        text = pasted.decode("utf-8", "replace")
        t.line += text.replace("\r", "").replace("\n", " ")
        out += text.replace("\r\n", "\n").replace("\n", "\r\n")
    for k in sorted(KEYS, key=len, reverse=True):
        if k.startswith(b"\x1b") and k != b"\x1b":
            d = d.replace(k, b"")
    for ch in d.decode("utf-8", "replace"):
        if ch == "\r":
            cmd, t.line = t.line, ""
            if cmd.strip() == "tui":
                out += "\r\n"
                await term_out(t.id, out)
                await tui_set(t, True)
                return
            out += "\r\n" + shell_run(cmd) + "$ "
        elif ch == "\x03":
            t.line = ""
            out += "^C\r\n$ "
        elif ch == "\x7f":
            if t.line:
                t.line = t.line[:-1]
                out += "\b \b"
        elif ch >= " ":
            t.line += ch
            out += ch
    await term_out(t.id, out)


async def tail_loop(t):
    """`tail <id> on`: a log line every TAIL_EVERY seconds, each written as two
    output chunks with the cut inside a multi-byte character."""
    levels = (("32", "INFO "), ("33", "WARN "), ("31", "ERROR"), ("36", "DEBUG"))
    while TERMS.get(t.id) is t:
        t.tail_n += 1
        n = t.tail_n
        colour, level = levels[n % len(levels)]
        text = (f"\x1b[2m{time.strftime('%H:%M:%S')}\x1b[0m \x1b[{colour}m{level}\x1b[0m "
                f"request #{n} \u2192 \x1b[1m200\x1b[0m caf\u00e9 \u6771\u4eac \U0001f680 {'.' * (n % 7)}\r\n")
        if t.tui:
            t.tui_lines.append(f"{level} request #{n} -> 200 caf\u00e9 \u6771\u4eac")
            await tui_redraw(t)
        else:
            data = text.encode()
            cut = data.index("\u6771".encode()) + 1 + (n % 2)  # inside the 3-byte character
            await term_out(t.id, data[:cut], data[cut:])
        await asyncio.sleep(TAIL_EVERY)


async def term_cmd(words):
    """The terminal commands of the cmd file (FB-7)."""
    what, tid = words[0], words[1] if len(words) > 1 else ""
    t = TERMS.get(tid)
    if t is None:
        raise Exception(f"no terminal {tid}")
    if what == "tail" and len(words) == 3 and words[2] in ("on", "off"):
        if t.tail:
            t.tail.cancel()
            t.tail = None
        if words[2] == "on":
            t.tail = asyncio.ensure_future(tail_loop(t))
    elif what == "bel":
        await term_out(tid, b"\x07")
    elif what == "split":
        data = "UTF-8 split: h\u00e9llo \u4e16\u754c \U0001f389 \u2713\r\n".encode()
        await term_out(tid, *[data[i:i + 1] for i in range(len(data))])
    elif what == "flood":
        kb = int(words[2]) if len(words) > 2 else 80
        block = "\u2588"
        data = b"".join(f"\x1b[3{i % 7 + 1}mflood line {i:05d}\x1b[0m {block * (i % 40)}\r\n".encode() for i in range(kb * 20))[:kb * 1024]
        await term_out(tid, *[data[i:i + 4096] for i in range(0, len(data), 4096)])
    elif what == "tui" and len(words) == 3 and words[2] in ("on", "off"):
        await tui_set(t, words[2] == "on")
    else:
        raise Exception("tail <id> on|off | bel <id> | split <id> | flood <id> [kb] | tui <id> on|off")


def make_terms():
    TERMS["t1"] = Term("t1", t1_screen())
    TERMS["t2"] = Term("t2", t2_screen())
    TERMS["t3"] = Term("t3", "fake terminal t3 (project two) \x1b[1;33mAllow? [y/n]\x1b[0m\r\n".encode())
    t4 = Term("t4", b"claude (agent terminal in proj3)\r\n> ")
    t4.tui = True
    t4.tui_lines.extend(["Welcome to the fake agent TUI.", "Type, click, paste: each shows up here and in fake.log."])
    t4.record(TUI_ON.encode() + tui_frame(t4))
    TERMS["t4"] = t4
    for tid in list(TERMS):
        if not any(x["id"] == tid for x in SESS):
            del TERMS[tid]


make_terms()


# ---- past Claude sessions (ui_history) ----------------------------------------

HISTORY_MOST = 200   # Playdown lists at most this many per folder (MAX_LIST)
HISTORY_PAGE = 60    # and sends this many when the app does not say
TOPICS = ["Refactor the parser", "Fix the flaky login test", "Add dark mode", "Speed up the build",
          "Write the release notes", "Migrate the database", "Clean up the logging", "Review the API errors",
          "Port the settings page", "Track down a memory leak"]
FIRSTS = ["split lexer and parser", "the login test fails one run in five", "follow the system setting",
          "cold builds take four minutes", "for 1.0.1", "add the orders.notes column", "too noisy at info",
          "make the 4xx bodies consistent", "move it to the new forms", "the worker grows to 2 GB"]
BODIES = ["tokens, grammar, a lexer state machine", "retry, race, a timeout in CI", "theme tokens, contrast",
          "cache, incremental, sccache", "changelog, store text", "a migration with a backfill",
          "log levels, structured fields", "error envelope, status codes", "form state, validation",
          "heap profile, a leaked listener"]


def history_rows(folder):
    """Past sessions of a folder, newest first, the same every run: 75 in the
    main window's folder (more than one page), 3 in win-1's, none in win-2's,
    4 in any other folder that exists, none in one that does not. A session
    that is open as a chat has `rid`. `_b` stands for the transcript: `find`
    searches it, and it is never sent."""
    real = os.path.realpath(folder)
    if real == os.path.realpath(f"{DIR}/proj"):
        n, base = 75, 0
    elif real == os.path.realpath(f"{DIR}/proj2"):
        n, base = 3, 100
    elif real == os.path.realpath(f"{DIR}/proj3") or not os.path.isabs(folder) or not os.path.isdir(folder):
        n, base = 0, 0
    else:
        n, base = 4, 200 + sum(map(ord, os.path.basename(real))) % 50
    # Ages: minutes ago, hours ago, yesterday, this week, then weeks back.
    ages = [20 * 60, 3 * 3600, 26 * 3600, 30 * 3600, 3 * 86400, 5 * 86400]
    rows = []
    for i in range(n):
        k = base + i
        age = ages[i] if i < len(ages) else 6 * 86400 + (i - len(ages)) * 86400 // 2 + 3600
        topic = TOPICS[k % len(TOPICS)]
        rows.append({"id": f"{k:08x}-1111-4111-8111-{k:012x}", "t": topic if i < len(TOPICS) else f"{topic} ({i // len(TOPICS) + 1})",
                     "p": f"and {FIRSTS[(k + 3) % len(FIRSTS)]}", "m": START_S - age, "sz": 4000 + 997 * k,
                     "rid": None, "f": FIRSTS[k % len(FIRSTS)], "c": 3 + (k * 7) % 140,
                     "br": None if k % 4 == 3 else ["main", "feat/projects", "fix/login"][k % 3],
                     "_b": BODIES[k % len(BODIES)]})
    if n == 75:
        # The open chat c1 is the second newest; the oldest ones never had a branch.
        rows[1].update({"id": CHATS["c1"].sid if "c1" in CHATS else rows[1]["id"], "t": "Fix the discount bug",
                        "f": "The discount is applied twice on the cart page. Can you find out why?",
                        "p": "find out why", "c": 142, "br": "feat/projects"})
    open_by_sid = {c.sid: c.id for c in CHATS.values()}
    for r in rows:
        r["rid"] = open_by_sid.get(r["id"])
    return rows


def history_answer(m, conn):
    """The `ui_history` event for request `m`, or None when Playdown would
    not answer (a window it does not have, or the history switch is off)."""
    if not EXTRAS:
        return {"ev": "ui_history", "cwd": ROOTS["main"], "sessions": [
            {"id": "11111111-1111-1111-1111-111111111111", "t": "Refactor the parser", "p": "split lexer and parser", "m": 1797980000, "sz": 12345, "rid": None},
            {"id": CHATS["c1"].sid, "t": "Fix the discount bug", "p": "find out why", "m": 1797985000, "sz": 999, "rid": "c1" if "c1" in CHATS else None}]}
    ws, cwd = m.get("ws"), m.get("cwd")
    ev = {"ev": "ui_history"}
    if m.get("q") is not None:
        ev["q"] = m["q"]
    if isinstance(cwd, str) and cwd:
        if conn.view_only:
            return {**ev, "ws": ws, "cwd": cwd, "sessions": [], "error": "this device is view-only"}
        folder = cwd
        ws = ws if ws in ROOTS else next((w for w, r in ROOTS.items() if os.path.realpath(r) == os.path.realpath(cwd)), None)
    elif isinstance(ws, str) and ws:
        if ws not in ROOTS:
            return None
        folder = ROOTS[ws]
    else:
        ws, folder = "main", ROOTS["main"]
    rows = history_rows(folder)[:HISTORY_MOST]
    find = m.get("find")
    if isinstance(find, str) and find.strip():
        needle = find.strip().lower()
        rows = [r for r in rows if any(needle in (r.get(k) or "").lower() for k in ("t", "p", "f", "_b"))]
    before = m.get("before")
    if isinstance(before, int) and not isinstance(before, bool):
        rows = [r for r in rows if r["m"] < before]
    limit = m.get("limit")
    limit = max(1, min(limit, HISTORY_MOST)) if isinstance(limit, int) and not isinstance(limit, bool) else HISTORY_PAGE
    page = [{k: v for k, v in r.items() if k != "_b"} for r in rows[:limit]]
    return {**ev, "ws": ws, "cwd": folder, "sessions": page, "more": len(rows) > limit}


# ---- rpc (Playdown's file and meter commands) --------------------------------
#
# Playdown's allowlist (src-tauri/src/rpc.rs) with its answers and its error
# texts, so an app shows here what it will show against the real one. FB-8
# (files) and FB-9 (meters) of playdown-mobile.

# Wave 4 of playdown-mobile on the desktop (S-D6 git_status/stat, S-D7 several
# watches): FAKE_BEFORE_W4=1 acts like a Playdown before it. Wave 5 (S-D10
# meta.ctx/t0, S-D11 limits, S-D12 agent_login): FAKE_BEFORE_W5=1. Both are
# implied by FAKE_NO_EXTRAS=1 and FAKE_OLD_DESKTOP=1.
W4 = EXTRAS and os.environ.get("FAKE_BEFORE_W4") != "1"
W5 = EXTRAS and os.environ.get("FAKE_BEFORE_W5") != "1"
# S-D7 (as Playdown has it since wave 4): `fs_watch {path}` replaces the
# device's folder, `fs_watch {path, keep:true}` adds one (8 per device),
# `fs_unwatch {path?}` stops that one or all, both answer {watching}, and
# fs_change carries `root`. Before (FAKE_BEFORE_W4=1): one folder per device,
# `keep`/`path` ignored, answers null, no `root`.
WATCHES_PER_DEVICE = 8
WATCH_DEVICES = 16
WATCH_EVERY = 0.4

SKIP = {"node_modules", ".git", "target", "dist", "build", ".svelte-kit", ".next", ".cache"}
TREE_MOST = int(os.environ.get("FAKE_TREE_MOST", "60000"))
SEARCH_MOST, SEARCH_FILE_MOST = 500, 1_500_000
IMAGE_MOST = 25 * 1024 * 1024
LIST_DIR_MOST = 5000
TRASH = os.path.join(DIR, ".trash")

READ = {"fs_watch", "fs_unwatch", "list_dir", "list_dir_tree", "is_dir", "read_file", "fs_read_stamped",
        "read_image_data_url", "search_in_files", "is_git_repo", "git_head_content", "sys_sample", "top_processes",
        "agent_meters", "agent_usage", "agent_providers", "default_shell"}
WRITE = {"write_file", "fs_write_stamped", "create_file", "create_dir", "rename_path", "delete_path", "kill_process",
         "workspace_open", "import_file"}
if W4:
    READ |= {"git_status", "stat"}
if W5:
    READ |= {"limits"}
    WRITE |= {"agent_login"}
if not EXTRAS:
    READ.discard("list_dir")
OUTSIDE = "outside the folders open in Playdown"
VIEW_ONLY = "this device is view-only"


class RpcError(Exception):
    pass


def io_text(e):
    """An OS error as Rust's io::Error prints it: `No such file or directory (os error 2)`."""
    if isinstance(e, OSError) and e.errno:
        return f"{os.strerror(e.errno)} (os error {e.errno})"
    return str(e)


def arg(a, key):
    v = a.get(key)
    if not isinstance(v, str):
        raise RpcError(f"missing argument: {key}")
    return v


def inside_open_folders(path):
    real = os.path.realpath(path)
    return any(real == os.path.realpath(r) or real.startswith(os.path.realpath(r) + os.sep) for r in ROOTS.values())


def looked_at(cmd, a):
    """The paths a read command looks at (Playdown's `looked_at`)."""
    if cmd in ("list_dir", "list_dir_tree", "is_dir", "read_file", "fs_read_stamped", "read_image_data_url",
               "is_git_repo", "fs_watch", "stat"):
        return [arg(a, "path")]
    if cmd in ("search_in_files", "git_status"):
        return [arg(a, "root")]
    if cmd == "git_head_content":
        return [arg(a, "root"), arg(a, "path")]
    return []


def check(cmd, a, ro):
    """Playdown's checks before a command runs, with its texts."""
    if cmd not in READ and cmd not in WRITE:
        raise RpcError(f"not available remotely: {cmd}")
    if ro:
        if cmd in WRITE:
            raise RpcError(VIEW_ONLY)
        if not all(os.path.isabs(p) and inside_open_folders(p) for p in looked_at(cmd, a)):
            raise RpcError(OUTSIDE)


# -- files -------------------------------------------------------------------

def tree(root):
    """`list_dir_tree`: every entry but the SKIP folders; when more than
    TREE_MOST, the deepest cut that fits (folders at the cut have empty
    children) and `truncated`. Folders first, then by name in any case."""
    if not os.path.isdir(root):
        raise RpcError(f"Not a directory: {root}")
    # How many levels fit (never less than one).
    level, total, depth, fits = [root], 0, 0, None
    while level and fits is None:
        nxt = []
        for d in level:
            try:
                names = os.listdir(d)
            except OSError:
                continue
            for n in names:
                fp = os.path.join(d, n)
                isdir = os.path.isdir(fp)
                if isdir and n in SKIP:
                    continue
                total += 1
                if total > TREE_MOST:
                    fits = max(depth, 1)
                    break
                if isdir:
                    nxt.append(fp)
            if fits is not None:
                break
        depth += 1
        level = nxt
    cut = [False]

    def build(d, left):
        try:
            names = sorted(os.listdir(d))
        except OSError:
            return []
        out = []
        for n in names:
            fp = os.path.join(d, n)
            if os.path.isdir(fp):
                if n in SKIP:
                    continue
                if left > 1:
                    kids = build(fp, left - 1)
                else:
                    kids = []
                    cut[0] = True
                out.append({"name": n, "path": fp, "is_dir": True, "children": kids})
            else:
                out.append({"name": n, "path": fp, "is_dir": False})
        out.sort(key=lambda e: (not e["is_dir"], e["name"].lower()))
        return out
    nodes = build(root, fits if fits is not None else 10 ** 6)
    return {"nodes": nodes, "truncated": cut[0]}


def stamp(p):
    st = os.stat(p)
    return f"{st.st_mtime_ns}-{st.st_size}"


def read_text(p):
    try:
        data = open(p, "rb").read()
    except OSError as e:
        raise RpcError(io_text(e))
    try:
        return data.decode("utf-8")
    except UnicodeDecodeError:
        raise RpcError("stream did not contain valid UTF-8")


def list_dir(path):
    """S-D6a: one level of a folder, folders first, then by name in any case.
    `mtime` in ms; `items` (folders only) the number of entries inside."""
    if not os.path.isabs(path):
        raise RpcError("the folder must be a full path")
    if not os.path.exists(path):
        raise RpcError("no such folder")
    if not os.path.isdir(path):
        raise RpcError("not a folder")
    out = []
    for name in os.listdir(path):
        fp = os.path.join(path, name)
        is_dir = os.path.isdir(fp)
        try:
            st = os.stat(fp)
        except OSError:
            st = os.lstat(fp)  # a broken link: a file
        e = {"name": name, "path": fp, "is_dir": is_dir, "size": 0 if is_dir else st.st_size,
             "mtime": int(st.st_mtime * 1000)}
        if is_dir:
            try:
                e["items"] = len(os.listdir(fp))
            except OSError:
                pass
        out.append(e)
    out.sort(key=lambda e: (not e["is_dir"], e["name"].lower(), e["name"]))
    return out[:LIST_DIR_MOST]


def is_text(p):
    """As Playdown's is_text_file, without its size limit: no NUL byte and
    valid UTF-8 in the first 8 KB (a character cut at 8 KB is fine)."""
    try:
        head = open(p, "rb").read(8192)
    except OSError:
        return False
    if b"\0" in head:
        return False
    try:
        head.decode("utf-8")
        return True
    except UnicodeDecodeError as e:
        return len(head) == 8192 and e.end == len(head) and e.reason == "unexpected end of data"


TEXT_MOST = 2 << 20  # Playdown's is_text_file: at most 2 MB


def stat_of(path):
    """S-D6 `stat {path}` -> `{size, mtime, dir, text}`; `text` is Playdown's
    is_text_file: at most 2 MB, the first 8 KB UTF-8 with no NUL."""
    if not os.path.isabs(path):
        raise RpcError("the path must be a full path")
    try:
        st = os.stat(path)
    except OSError:
        raise RpcError("no such file or folder")
    d = os.path.isdir(path)
    text = (not d) and st.st_size <= TEXT_MOST and is_text(path)
    return {"size": 0 if d else st.st_size, "mtime": int(st.st_mtime * 1000), "dir": d, "text": text}


def git_env():
    """git without the user's settings, so the fake never reads or writes them."""
    return {**os.environ, "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_NOSYSTEM": "1", "GIT_TERMINAL_PROMPT": "0",
            "GIT_AUTHOR_NAME": "Fake", "GIT_AUTHOR_EMAIL": "fake@example.invalid",
            "GIT_COMMITTER_NAME": "Fake", "GIT_COMMITTER_EMAIL": "fake@example.invalid"}


def git(root, *args, check_ok=True):
    import subprocess
    r = subprocess.run(["git", *args], cwd=root, env=git_env(), capture_output=True, timeout=10)
    if check_ok and r.returncode != 0:
        raise RpcError(r.stderr.decode("utf-8", "replace").strip())
    return r


def git_status(root):
    """S-D6 `git_status {root}` -> `{branch, files:[{path, mark, from?}],
    upstream?, ahead?, behind?, truncated?, detached?}`, or null outside a
    git work tree. Marks: M changed, A added, D deleted, U not tracked."""
    if not os.path.isabs(root):
        raise RpcError("the folder must be a full path")
    if not os.path.isdir(root):
        raise RpcError("no such folder")
    if not shutil.which("git"):
        raise RpcError("git was not found on this computer")
    pre = git(root, "rev-parse", "--show-prefix", check_ok=False)
    if pre.returncode != 0:
        return None
    prefix = pre.stdout.decode().rstrip("\r\n")
    out = git(root, "--no-optional-locks", "status", "--porcelain=v1", "-z", "--branch", "--untracked-files=all", "--", ".").stdout
    base = root.rstrip("/") if len(root) > 1 else root
    full = lambda rel: f"{base}/{rel[len(prefix):]}" if rel.startswith(prefix) else None
    v, files, fields = {"branch": None, "files": []}, [], iter([f for f in out.split(b"\0") if f])
    for f in fields:
        text = f.decode("utf-8", "replace")
        if text.startswith("## "):
            head = text[3:]
            if head.startswith(("No commits yet on ", "Initial commit on ")):
                v["branch"] = head.split(" on ", 1)[1].strip()
                continue
            if head.startswith("HEAD (no branch)"):
                continue
            names, _, counts = head.partition(" [")
            b, _, up = names.partition("...")
            v["branch"] = b or None
            if up:
                v["upstream"] = up
            for word in ("ahead", "behind"):
                m = re.search(word + r" (\d+)", counts)
                if m:
                    v[word] = int(m.group(1))
            continue
        if len(f) < 4 or f[2:3] != b" ":
            continue
        x, y = text[0], text[1]
        frm = next(fields, b"").decode() if "R" in (x, y) or "C" in (x, y) else None
        if (x, y) == ("?", "?"):
            mark = "U"
        elif (x, y) == ("!", "!"):
            continue
        elif "U" in (x, y) or (x, y) in (("A", "A"), ("D", "D")):
            mark = "M"
        elif "D" in (x, y):
            mark = "D"
        elif x in "RCA" or y in "RCA":
            mark = "A"
        else:
            mark = "M"
        p = full(text[3:])
        if p is None:
            continue
        e = {"path": p, "mark": mark}
        if frm and full(frm):
            e["from"] = full(frm)
        files.append(e)
    v["files"] = files[:5000]
    if len(files) > 5000:
        v["truncated"] = True
    return v


def git_head_content(root, path):
    rel = os.path.relpath(path, root) if path.startswith(root.rstrip("/") + "/") else None
    if rel is None:
        raise RpcError("File is outside the workspace")
    return git(root, "show", f"HEAD:./{rel}").stdout.decode("utf-8", "replace")


MIMES = {"png": "image/png", "jpg": "image/jpeg", "jpeg": "image/jpeg", "gif": "image/gif", "webp": "image/webp",
         "svg": "image/svg+xml", "bmp": "image/bmp", "ico": "image/x-icon", "avif": "image/avif"}


def image_data_url(p):
    try:
        size = os.stat(p).st_size
    except OSError as e:
        raise RpcError(io_text(e))
    if size > IMAGE_MOST:
        raise RpcError("Image too large to preview (>25 MB)")
    mime = MIMES.get(os.path.splitext(p)[1][1:].lower(), "application/octet-stream")
    return f"data:{mime};base64," + base64.b64encode(open(p, "rb").read()).decode()


def search(root, query):
    q = query.lower()
    if not q.strip():
        return []
    out, stack = [], [root]
    while stack:
        d = stack.pop()
        try:
            names = os.listdir(d)
        except OSError:
            continue
        for n in names:
            fp = os.path.join(d, n)
            if os.path.isdir(fp):
                if n not in SKIP:
                    stack.append(fp)
                continue
            try:
                if os.path.getsize(fp) > SEARCH_FILE_MOST:
                    continue
                text = open(fp, "rb").read().decode("utf-8")
            except (OSError, UnicodeDecodeError):
                continue
            for i, line in enumerate(text.splitlines()):
                if q in line.lower():
                    out.append({"path": fp, "line": i, "text": line.strip()[:200]})
                    if len(out) >= SEARCH_MOST:
                        return out
    return out


def upload_name(raw):
    name = raw.strip()
    if (not name or name in (".", "..") or len(name.encode()) > 255
            or any(c in "/\\" or ord(c) < 32 or ord(c) == 127 for c in name)):
        raise RpcError(f"not a file name: {json.dumps(raw)}")
    return name


def unique_path(d, name):
    first = os.path.join(d, name)
    if not os.path.exists(first):
        return first
    stem, ext = os.path.splitext(name)
    if stem == "":  # ".env": all of it is the name, as Rust's file_stem
        stem, ext = name, ""
    i = 1
    while os.path.exists(os.path.join(d, f"{stem} ({i}){ext}")):
        i += 1
    return os.path.join(d, f"{stem} ({i}){ext}")


def to_trash(p):
    """Playdown moves to the OS trash; the fake moves to <fake dir>/.trash."""
    if not os.path.lexists(p):
        raise RpcError("No such file or directory (os error 2)")
    os.makedirs(TRASH, exist_ok=True)
    dest = unique_path(TRASH, os.path.basename(p.rstrip("/")) or "root")
    shutil.move(p, dest)
    print("TRASH", p, "->", dest, flush=True)


# -- meters (FB-9) -----------------------------------------------------------

GiB = 1 << 30
METER = {"cpu": None, "mem": None, "pressure": None if os.environ.get("FAKE_PRESSURE") == "null" else "normal",
         "t0": time.time()}
CORES, MEM_TOTAL = 10, 32 * GiB
# Readings already taken, per device: the first one has no CPU share yet.
SAMPLED = set()
PROCS_SUPPORTED = os.environ.get("FAKE_PROCS") != "unsupported"
LIMITS = {"five": 72.0, "seven": 41.0, "on": True, "codex": False}


def wave(period, lo, hi, phase=0.0):
    """A value that drifts between lo and hi, so a screen that polls sees it move."""
    import math
    t = time.time() - METER["t0"]
    return lo + (hi - lo) * (0.5 + 0.5 * math.sin(2 * math.pi * t / period + phase))


def sys_sample(key):
    first = key not in SAMPLED
    SAMPLED.add(key)
    # Around the design's 37 % and 21.0 GiB: the CPU moves, the memory stays 21.0 to one decimal.
    cpu = METER["cpu"] if METER["cpu"] is not None else round(wave(40, 0.33, 0.41), 3)
    mem = METER["mem"] if METER["mem"] is not None else int(wave(55, 20.96, 21.04, 1.0) * GiB)
    return {"cpu_busy": None if first else cpu, "cores": CORES, "mem_total": MEM_TOTAL, "mem_used": mem,
            "pressure": METER["pressure"]}


# pid, name, app, base cpu (share of one core), mem MiB, own. `started` is fixed per run.
PROCS = [[4242, "node", None, 1.8, 900, False], [111, "Google Chrome Helper (Renderer)", "Google Chrome", 0.6, 1400, False],
         [1, "Playdown", "Playdown", 0.1, 300, True], [5150, "cargo", None, 2.4, 650, False],
         [5151, "rustc", None, 3.1, 1200, False], [612, "Code Helper (Plugin)", "Visual Studio Code", 0.4, 820, False],
         [733, "Slack Helper", "Slack", 0.2, 510, False], [808, "postgres", None, 0.05, 180, False],
         [909, "stuck-worker", None, 0.9, 260, False], [1001, "WindowServer", None, 0.7, 330, False],
         [1102, "Spotify", "Spotify", 0.15, 290, False], [1203, "python3", None, 0.3, 120, False],
         [1304, "docker", "Docker", 0.5, 2100, False], [1405, "zsh", None, 0.0, 6, False],
         [1506, "esbuild", None, 1.1, 210, False]]
STARTED = {p[0]: START_S - 3600 - p[0] for p in PROCS}
PROC_SAMPLED = set()


def top_processes(key, a):
    if not PROCS_SUPPORTED:
        return {"supported": False, "rows": []}
    by = a.get("by") if a.get("by") in ("cpu", "mem") else "cpu"
    limit = a.get("limit") if isinstance(a.get("limit"), int) and not isinstance(a.get("limit"), bool) else 10
    limit = max(1, min(limit, 50))
    first = key not in PROC_SAMPLED
    PROC_SAMPLED.add(key)
    rows = []
    for i, (pid, name, app, cpu, mem, own) in enumerate(PROCS):
        rows.append({"pid": pid, "started": STARTED[pid], "name": name, "app": app,
                     "cpu": None if first else round(cpu * wave(20 + i, 0.6, 1.4, i), 3),
                     "mem": int(mem * wave(60, 0.95, 1.05, i) * (1 << 20)), "own": own})
    if by == "mem":
        rows.sort(key=lambda r: -r["mem"])
    else:
        rows.sort(key=lambda r: (-(r["cpu"] or 0.0), -r["mem"]))
    return {"supported": True, "rows": rows[:limit]}


def kill_process(a):
    pid, started, force = a.get("pid"), a.get("started"), a.get("force") is True
    if not isinstance(pid, int) or isinstance(pid, bool):
        raise RpcError("missing argument: pid")
    if not isinstance(started, int) or isinstance(started, bool) or started < 0:
        raise RpcError("missing argument: started")
    if not PROCS_SUPPORTED:
        raise RpcError("macOS only for now")
    row = next((p for p in PROCS if p[0] == pid), None)
    if pid <= 1 or (row and row[5]):
        raise RpcError("that process cannot be ended from here")
    if row is None:
        raise RpcError("the process has already ended, or is not yours")
    if STARTED[pid] != started:
        raise RpcError("the process has already ended")
    print("KILL", {"pid": pid, "started": started, "force": force, "name": row[1]}, flush=True)
    # stuck-worker ignores SIGTERM: only Force ends it (the UI's second step).
    if row[1] == "stuck-worker" and not force:
        print("KILL ignored by", row[1], "(SIGTERM)", flush=True)
        return None
    PROCS.remove(row)
    return None


def provider():
    return {"id": "claude", "name": "Claude Code", "installed": True, "logged_in": True, "account": "dev@example.com",
            "plan": "max", "login_cmd": "claude auth login", "limits": "bridge", "connected": True}


def window(pct, secs):
    return {"used_percentage": pct, "resets_at": int(time.time()) + secs}


def agent_meters(a):
    """Rows for the agent terminals among `ids` (Playdown has a status file only
    for terminals running Claude Code through pd-meter)."""
    ids = a.get("ids") if isinstance(a.get("ids"), list) else []
    agents = {s["id"] for s in SESS if s.get("agent")}
    rows = []
    for tid in ids:
        if tid not in agents:
            continue
        r = {"id": tid, "session_id": f"5e55{tid}-0000-4000-8000-000000000000", "model": "claude-opus-5-5",
             "context_size": 200000, "context_used": 136000, "five_hour": None, "seven_day": None,
             "cost_usd": 0.42, "updated_at": int(time.time()) - 3}
        if LIMITS["on"]:
            r["five_hour"] = window(LIMITS["five"], 2 * 3600 + 10 * 60)
            r["seven_day"] = window(LIMITS["seven"], 3 * 86400 + 4 * 3600)
        rows.append(r)
    return rows


def limits():
    """S-D11 `limits` as Playdown answers it: windows {used_percentage, resets_at}
    or null, `src` status_line|quota|null, `at` (s); codex present when its CLI
    is installed (here always)."""
    if LIMITS["on"]:
        claude = {"five_hour": window(LIMITS["five"], 2 * 3600 + 10 * 60), "seven_day": window(LIMITS["seven"], 3 * 86400 + 4 * 3600),
                  "src": "status_line", "at": int(time.time()) - 3}
    else:
        claude = {"five_hour": None, "seven_day": None, "src": None}
    if LIMITS["codex"]:
        codex = {"five_hour": window(18.0, 4 * 3600), "seven_day": window(9.0, 5 * 86400), "src": "quota",
                 "at": int(time.time()) - 20, "logged_in": True, "installed": True, "metered": True}
    else:
        codex = {"five_hour": None, "seven_day": None, "src": None, "logged_in": False, "installed": True, "metered": False}
    return {"claude": claude, "codex": codex}


LOGIN_CMDS = {"claude": "claude auth login", "codex": "codex login"}


async def agent_login(a):
    """S-D12 `agent_login {provider, ws?}`: a terminal in window `ws` (default
    main) runs the provider's login command -> {cmd, ws}; the next `sessions`
    shows it. Logged as AGENT_LOGIN."""
    prov = a.get("provider")
    if not isinstance(prov, str):
        raise RpcError("missing argument: provider")
    if prov not in LOGIN_CMDS:
        raise RpcError(f"unknown provider: {prov}")
    ws = a.get("ws") if isinstance(a.get("ws"), str) and a.get("ws") in ROOTS else "main" if "main" in ROOTS else next(iter(ROOTS))
    sid = new_id("t")
    n = sum(1 for x in SESS if x["ws"] == ws) + 1
    SESS.append({"id": sid, "label": f"Terminal {n}", "title": LOGIN_CMDS[prov], "status": "working", "ws": ws})
    TERMS[sid] = Term(sid, f"$ {LOGIN_CMDS[prov]}\r\nOpening the browser to log in...\r\n".encode())
    if prov == "codex":
        LIMITS["codex"] = True  # logged in from now on
    print("AGENT_LOGIN", prov, ws, sid, flush=True)
    await lists_changed()
    return {"cmd": LOGIN_CMDS[prov], "ws": ws}


def call(cmd, a, ro, key=None):
    check(cmd, a, ro)
    try:
        return run_call(cmd, a, key)
    except RpcError:
        raise
    except OSError as e:
        raise RpcError(io_text(e))


def run_call(cmd, a, key):
    if cmd == "list_dir": return list_dir(arg(a, "path"))
    if cmd == "list_dir_tree": return tree(arg(a, "path"))
    if cmd == "is_dir": return os.path.isdir(arg(a, "path"))
    if cmd == "read_file": return read_text(arg(a, "path"))
    if cmd == "fs_read_stamped":
        p = arg(a, "path")
        text = read_text(p)
        return {"text": text, "stamp": stamp(p)}
    if cmd == "write_file":
        open(arg(a, "path"), "w").write(arg(a, "contents")); return None
    if cmd == "fs_write_stamped":
        p, contents = arg(a, "path"), arg(a, "contents")
        expect = a.get("expect") if isinstance(a.get("expect"), str) else None
        if expect is not None and os.path.exists(p) and stamp(p) != expect:
            print("CONFLICT", p, flush=True)
            return {"conflict": stamp(p)}
        open(p, "w").write(contents)
        print("SAVE", p, "forced" if expect is None else "", flush=True)
        return {"stamp": stamp(p)}
    if cmd == "create_file":
        p = arg(a, "path")
        if os.path.lexists(p): raise RpcError("A file with that name already exists")
        os.makedirs(os.path.dirname(p) or "/", exist_ok=True)
        open(p, "w").close(); return None
    if cmd == "create_dir":
        p = arg(a, "path")
        if os.path.lexists(p): raise RpcError("A folder with that name already exists")
        os.makedirs(p); return None
    if cmd == "rename_path":
        frm, to = arg(a, "from"), arg(a, "to")
        if os.path.lexists(to): raise RpcError("A file or folder with that name already exists")
        os.rename(frm, to); return None
    if cmd == "delete_path": to_trash(arg(a, "path")); return None
    if cmd == "import_file":
        name = upload_name(arg(a, "name"))
        d, data = arg(a, "dir"), arg(a, "dataBase64")
        try:
            raw = base64.b64decode(data, validate=True)
        except Exception:
            raise RpcError("Invalid input")  # a malformed base64 payload
        if not os.path.isdir(d): raise RpcError(f"Not a directory: {d}")
        dest = unique_path(d, name)
        open(dest, "wb").write(raw); print("UPLOAD", dest, len(raw), flush=True); return dest
    if cmd == "read_image_data_url": return image_data_url(arg(a, "path"))
    if cmd == "search_in_files": return search(arg(a, "root"), arg(a, "query"))
    if cmd == "is_git_repo":
        p = arg(a, "path")
        return bool(shutil.which("git")) and os.path.isdir(p) and git(p, "rev-parse", "--is-inside-work-tree", check_ok=False).returncode == 0
    if cmd == "git_head_content": return git_head_content(arg(a, "root"), arg(a, "path"))
    if cmd == "git_status": return git_status(arg(a, "root"))
    if cmd == "stat": return stat_of(arg(a, "path"))
    if cmd == "default_shell": return "/bin/zsh"
    if cmd == "sys_sample": return sys_sample(key)
    if cmd == "top_processes": return top_processes(key, a)
    if cmd == "kill_process": return kill_process(a)
    if cmd == "agent_usage": return [{"session_id": "s1", "cwd": ROOTS.get("main", ""), "model": "claude-sonnet-5-5", "context_tokens": 41200,
                                      "input": 1200, "output": 9000, "cache_read": 30000, "cache_write": 2000, "cost_usd": 0.37,
                                      "limit": None, "last_activity": 1797985000}]
    if cmd == "agent_providers": return [provider()]
    if cmd == "agent_meters": return agent_meters(a)
    if cmd == "limits": return limits()
    raise RpcError(f"not available remotely: {cmd}")


# -- watching folders (fs_watch / fs_unwatch) ---------------------------------

def watch_worthy(path):
    if "/node_modules/" in path or "/target/" in path:
        return False
    i = path.find("/.git/")
    if i >= 0:
        rest = path[i + 6:]
        return rest == "HEAD" or rest.startswith("refs/") or rest == "index"
    return not path.endswith("/.git")


def snapshot(root):
    out = {}
    for d, dirs, fs in os.walk(root):
        dirs[:] = [x for x in dirs if x not in ("node_modules", "target")]
        for n in fs + dirs:
            fp = os.path.join(d, n)
            try:
                out[fp] = os.stat(fp).st_mtime_ns
            except OSError:
                pass
    return out


async def watch_loop(conn, cid, root):
    seen = snapshot(root)
    while conn in CONNS:
        await asyncio.sleep(WATCH_EVERY)
        now = snapshot(root)
        ch = sorted({p for p in now if seen.get(p) != now[p]} | {p for p in seen if p not in now})
        ch = [p for p in ch if watch_worthy(p) and len(p) < 512][:200]
        if ch:
            ev = {"ev": "fs_change", "cid": cid, "paths": ch}
            if W4:
                ev["root"] = root
            conn.send(ev)
            try:
                await conn.w.drain()
            except Exception:
                return
        seen = now


def watch_key(path):
    return path.rstrip("/") if len(path) > 1 else path


def unwatch(conn, cid, path=None):
    """Stop the device's watches (with a path, since S-D7: only that folder's)."""
    gone = [k for k in conn.watches if k[0] == cid and (path is None or not W4 or k[1] == watch_key(path))]
    for k in gone:
        conn.watches.pop(k).cancel()
    return gone


def watching(conn, cid):
    """The answer to fs_watch / fs_unwatch: the device's folders, oldest first
    (dicts keep the order they were added in). Before S-D7: null."""
    return {"watching": [k[1] for k in conn.watches if k[0] == cid]} if W4 else None


def watch_rpc(conn, m):
    """fs_watch / fs_unwatch as Playdown's bridge answers them."""
    cid, cmd, a = m.get("cid"), m.get("cmd"), m.get("args") or {}
    ro = m.get("ro") or conn.view_only
    if not isinstance(cid, int) or isinstance(cid, bool):
        raise RpcError("no device")
    if cmd == "fs_unwatch":
        gone = unwatch(conn, cid, a.get("path") if isinstance(a.get("path"), str) else None)
        print("UNWATCH", cid, a.get("path"), f"stopped={len(gone)}", flush=True)
        return watching(conn, cid)
    path = a.get("path")
    keep = W4 and a.get("keep") is True
    devices = {k[0] for k in conn.watches}
    if cid not in devices and len(devices) >= WATCH_DEVICES:
        raise RpcError("too many watched folders")
    if ro:
        check("fs_watch", a, True)
    if not isinstance(path, str):
        raise RpcError("missing argument: path")
    if W4 and not os.path.isabs(path):
        raise RpcError("the folder must be a full path")
    key = watch_key(path)
    mine = [k for k in conn.watches if k[0] == cid]
    if keep and (cid, key) not in conn.watches and len(mine) >= WATCHES_PER_DEVICE:
        raise RpcError("too many watched folders")
    if not os.path.exists(path):
        raise RpcError("No path was found.")  # notify's text for a folder that is not there
    if keep:
        unwatch(conn, cid, key)  # the same folder again: restarted, never refused
    else:
        unwatch(conn, cid)  # replaces this device's folders
    conn.watches[(cid, key)] = asyncio.ensure_future(watch_loop(conn, cid, key))
    print("WATCH", cid, key, "keep" if keep else "", f"(now {sum(1 for k in conn.watches if k[0] == cid)} for this device)", flush=True)
    return watching(conn, cid)


# -- the fixture project (FB-8) -------------------------------------------------

LIST_TS = {4: "export async function listChats(user, page) {", 22: "export function canRead(user, chat) {",
           41: "export async function exportCompany(company) {", 58: "function filterPrivate(rows, user) {",
           77: "export async function searchMessages(user, query) {"}


def list_ts(changed=False):
    lines = ['import { db } from "../db";', "", "// A page of chats the user may read."]
    body = ["  const rows = await db.chats.find({", "    members: user.id,", "  });",
            "  // Newest first, a page at a time.", "  return rows.slice(page * 20, page * 20 + 20);", "}"]
    for n in range(4, 96):
        if n in LIST_TS:
            lines.append(LIST_TS[n])
        elif n - max(k for k in LIST_TS if k <= n) <= len(body):
            lines.append(body[n - max(k for k in LIST_TS if k <= n) - 1])
        elif n + 1 in LIST_TS:
            lines.append("// " + {22: "Who may open a chat.", 41: "Everything of one company, for an export.",
                                  58: "Chats marked private stay with their members.", 77: "Messages that contain the words."}[n + 1])
        else:
            lines.append("")
    if changed:
        lines[6] = "    members: { $in: [user.id] },  // edited on the computer"
    return "\n".join(lines) + "\n"


def fixture_files():
    pad = lambda tag, n: "".join(f"// {tag} line {i}: keep the size near the design's.\n" for i in range(n))
    comps = ["ChatList.tsx", "ChatRow.tsx", "Composer.tsx", "Header.tsx", "Search.tsx", "index.ts"]
    files = {
        "src/list.ts": list_ts(),
        "src/api.ts": 'export const BASE = "/api/v1";\n\nexport async function get(path) {\n  return fetch(BASE + path).then((r) => r.json());\n}\n' + pad("api", 70),
        "src/export.ts": 'import { listChats } from "./list";\n\nexport async function exportAll(user) {\n  return listChats(user, 0);\n}\n' + pad("export", 38),
        "src/__tests__/list.test.ts": 'import { canRead } from "../list";\n\ntest("a member may read", () => {});\n',
        "src/__tests__/api.test.ts": 'test("get", () => {});\n',
        "src/__tests__/export.test.ts": 'test("export", () => {});\n',
        "package.json": json.dumps({"name": "web-app", "version": "1.4.0", "private": True,
                                    "scripts": {"dev": "vite", "test": "vitest"}}, indent=2) + "\n",
        "tsconfig.json": '{"compilerOptions":{"strict":true,"target":"es2022","module":"esnext"}}\n',
        "bad.json": '{\n  "name": "web-app",\n  "version": 1.4.0,\n  "private": true\n}\n',
        "docs/guide.md": "# Guide\n\nHow the web app is put together.\n\n## Chats\n\nListing and reading.\n\n### Privacy\n\n"
                         "Private chats stay with their members.\n\n## Export\n\nA company's chats, as JSON.\n",
        ".gitignore": "node_modules/\ndist/\n",
        "node_modules/left-pad/index.js": "module.exports = (s) => s; // listChats must not be found here\n",
        "dist/bundle.js": "function listChats(){} // build output, skipped\n",
    }
    for c in comps:
        files[f"src/components/{c}"] = f"// {c}\nexport default function {c.split('.')[0]}() {{ return null; }}\n"
    return files


def make_fixture_project():
    """FB-8: proj (the main window's folder) becomes a git project with depth:
    src/list.ts with symbols (listChats 4, canRead 22, exportCompany 41,
    filterPrivate 58, searchMessages 77), JSON (good and bad), Markdown, a
    picture, a binary, a 3 MB file, folders the tree and search skip. Committed,
    then src/list.ts and src/api.ts changed (M), src/search.ts added to the
    index (A) and src/privacy.ts new (U).
    Made once per fake folder (when proj has no .git)."""
    root = ROOTS.get("main")
    if not root or os.path.exists(os.path.join(root, ".git")):
        return
    for rel, text in fixture_files().items():
        p = os.path.join(root, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        if not os.path.exists(p):
            open(p, "w").write(text)
    os.makedirs(os.path.join(root, "assets"), exist_ok=True)
    open(os.path.join(root, "assets/logo.png"), "wb").write(png(64, 64, gradient_row(64, 64)))
    open(os.path.join(root, "assets/blob.bin"), "wb").write(bytes(range(256)) * 16)
    os.makedirs(os.path.join(root, "data"), exist_ok=True)
    line = "2026-12-25T14:00:00Z INFO request served in 12 ms, nothing to see here\n"
    open(os.path.join(root, "data/big.log"), "w").write(line * (3 * 1024 * 1024 // len(line) + 1))
    if shutil.which("git"):
        try:
            git(root, "init", "-q", "-b", BRANCH.get("main", "main"))
            git(root, "add", "-A")
            git(root, "-c", "commit.gpgsign=false", "commit", "-q", "-m", "The web app")
        except Exception as e:
            print("fixture: git failed:", e, flush=True)
    else:
        print("fixture: git not found, proj is not a git project", flush=True)
    open(os.path.join(root, "src/list.ts"), "w").write(list_ts(changed=True))
    with open(os.path.join(root, "src/api.ts"), "a") as f:
        f.write("export const TIMEOUT_MS = 10_000;\n")
    open(os.path.join(root, "src/privacy.ts"), "w").write(
        "// Who may see what.\nexport const PRIVATE = \"private\";\n" + "".join(f"// privacy rule {i}\n" for i in range(30)))
    # Added to the index, not committed: mark A.
    open(os.path.join(root, "src/search.ts"), "w").write("export function search(q) {\n  return [];\n}\n")
    if shutil.which("git"):
        try:
            git(root, "add", "src/search.ts")
        except Exception as e:
            print("fixture: git add failed:", e, flush=True)
    print("fixture project made in", root, flush=True)


make_fixture_project()


async def fake_edit(rest):
    """`edit <path> <text>`: the file changes on the computer (a line with the
    text is added), so a save from the app with the old stamp is a conflict."""
    path, _, text = rest.partition(" ")
    p = path if os.path.isabs(path) else os.path.join(DIR, path)
    if not os.path.isfile(p):
        raise Exception(f"no such file: {p}")
    time.sleep(0.01)  # a new mtime even on a coarse clock
    with open(p, "a") as f:
        f.write(text + "\n")
    print("EDIT", p, repr(text), "stamp", stamp(p), flush=True)


# ---- one companion connection ------------------------------------------------

def have_of(m, most=WINDOW):
    out = {}
    for p in (m.get("have") or [])[:most]:
        if isinstance(p, list) and len(p) == 2 and isinstance(p[0], int) and isinstance(p[1], str):
            out[p[0]] = p[1]
    return out


async def finish_soon(chat):
    await asyncio.sleep(1.5)
    if CHATS.get(chat.id) is chat and chat.busy and not chat.pending:
        chat.busy, chat.done = False, True
        await to_watchers(chat.id, chat.ui(frm=len(chat.turns)))
        await lists_changed()


UUID = __import__("re").compile(r"[0-9a-fA-F-]{36}")


async def ui_fork(m):
    """`ui_open` with `fork {id, k}`: a new chat with the turns before that
    message, or `ui_ack` with why there is none."""
    f = m["fork"] if isinstance(m["fork"], dict) else {}
    chat = CHATS.get(f.get("id")) if isinstance(f.get("id"), str) else None
    at = next((i for i, t in enumerate(chat.turns) if t["k"] == f.get("k") and "u" in t), None) if chat else None
    await asyncio.sleep(0.5)
    if at is None:
        print("UI_OPEN fork refused", dumps(f), flush=True)
        if chat and isinstance(m.get("cid"), str):
            await to_watchers(chat.id, {"ev": "ui_ack", "id": chat.id, "cid": m["cid"], "ok": False, "why": "gone"})
        return
    cid = new_id("c")
    CHATS[cid] = new = Chat(cid, f"Fork: {chat.title}", f"00000000-0000-4000-8000-{int(cid[1:]):012d}", chat.ws, 0)
    new.turns = [dict(t) for t in chat.turns[:at]]
    new.next_key = len(new.turns)
    print("UI_OPEN fork of", chat.id, f"at={at}", "->", cid, new.ws, flush=True)
    await lists_changed()


async def long_turn(chat, steps):
    """A turn like those of a long task: many finished steps, one that runs,
    and text that grows. Every so often a step ends and another starts."""
    while chat.busy:  # a turn of `streamer` that is not done yet: its end would end this one
        await asyncio.sleep(0.1)
    chat.busy, chat.done = True, False
    step = lambda i, s: {"t": "tool", "id": f"{chat.id}-s{i}", "n": "Bash", "v": "Ran", "d": f"step {i}", "s": s,
                         "cmd": f"make step-{i}", "out": (f"line {i} of what the tool printed\n" * 40)[:1000]}
    turn = {"k": chat.key(), "d": False, "ts": now_ms(), "u": f"Do all {steps} steps", "rows": [step(i, "ok") for i in range(steps)]}
    turn["rows"].append({"t": "text", "x": "Now"})
    chat.turns.append(turn)
    ix, n = len(chat.turns) - 1, 0
    await lists_changed()
    while chat.busy and CHATS.get(chat.id) is chat:
        n += 1
        if n % 8 == 0:
            for r in turn["rows"]:
                if r.get("s") == "run":
                    r["s"] = "ok"
            turn["rows"] += [step(len(turn["rows"]), "run"), {"t": "text", "x": f"After {n}:"}]
        else:
            turn["rows"][-1]["x"] += f" word{n}"
        await to_watchers(chat.id, chat.ui(frm=ix))
        await asyncio.sleep(0.25)
    for r in turn["rows"]:
        if r.get("s") == "run":
            r["s"] = "ok"
    turn.update({"d": True, "te": now_ms(), "ms": n * 250})
    chat.done = True
    await to_watchers(chat.id, chat.ui(frm=ix))
    await lists_changed()


async def ui_open(m):
    """`ui_open {ws?, resume?, title?, terminal?}`, as Playdown: a new chat
    ("New chat", or `title`) in window `ws` (main when absent or unknown).
    With `resume` (a Claude session id): the chat already open on it is only
    focused; otherwise a chat on that session opens, named `title` or the
    session's title, with a few turns of its past. `terminal: true` with
    `resume` opens it in an agent terminal instead."""
    ws = m.get("ws") if m.get("ws") in ROOTS else "main"
    title = m.get("title") if isinstance(m.get("title"), str) and 0 < len(m["title"]) <= 120 else None
    resume = m.get("resume") if isinstance(m.get("resume"), str) and UUID.fullmatch(m["resume"]) else None
    await asyncio.sleep(0.5)  # Playdown takes a moment to start Claude
    if resume:
        if m.get("terminal") is True:
            sid = new_id("t")
            n = sum(1 for x in SESS if x["ws"] == ws) + 1
            SESS.append({"id": sid, "label": f"Terminal {n}", "title": title or "claude --resume", "status": "idle", "ws": ws, "agent": True})
            TERMS[sid] = Term(sid, f"claude --resume {resume}\r\n> ".encode())
            print("UI_OPEN resume in terminal", resume, "->", sid, flush=True)
            await lists_changed()
            return
        open_one = next((c for c in CHATS.values() if c.sid == resume), None)
        if open_one:
            print("UI_OPEN resume", resume, "already open as", open_one.id, "(focused)", flush=True)
            return
        known = next((r for w in ROOTS.values() for r in history_rows(w) if r["id"] == resume), None)
        cid = new_id("c")
        CHATS[cid] = Chat(cid, title or (known["t"] if known else "Resumed chat"), resume, ws, 6)
        print("UI_OPEN resume", resume, "->", cid, ws, flush=True)
    else:
        cid = new_id("c")
        n = int(cid[1:])
        CHATS[cid] = Chat(cid, title or "New chat", f"00000000-0000-4000-8000-{n:012d}", ws, 0)
        print("UI_OPEN new", cid, ws, repr(title), flush=True)
    await lists_changed()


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
            hello = {"ev": "hello", "v": 1, "app": "fake", "version": "0"}
            if DETACH:
                hello["caps"] = ["detach", "redraw"]
            send(hello)
            send({"ev": "sessions", "sessions": all_sessions()})
            send(workspaces_ev())
        elif op == "status":
            # No device left: what they held is let go, as Playdown does.
            if m.get("viewers") == 0 and conn.held:
                print("TERM released", conn.held, "(no viewers)", flush=True)
                conn.held = None
        elif op == "sessions":
            send({"ev": "sessions", "sessions": all_sessions()}); send(workspaces_ev())
        elif op == "open":
            ws = m.get("ws") or "main"
            agent = m.get("agent") is True
            if ws in ROOTS:
                sid = new_id("t")
                # Labels count per window, as Playdown's tabs do.
                n = sum(1 for x in SESS if x["ws"] == ws) + 1
                row = {"id": sid, "label": f"Terminal {n}", "status": "idle", "ws": ws}
                if agent:
                    row.update({"title": "claude", "agent": True})
                SESS.append(row)
                TERMS[sid] = Term(sid, (f"claude (agent terminal {sid} in {ws})\r\n> " if agent else f"new terminal {sid} in {ws}\r\n$ ").encode())
                print("OPEN", ws, sid, "agent" if agent else "shell", flush=True)
                await asyncio.sleep(0.3)  # a moment, like a real tab
                await lists_changed()
        elif op == "close":
            print("CLOSE", m.get("id"), flush=True)
            SESS[:] = [x for x in SESS if x["id"] != m.get("id")]
            closed = TERMS.pop(m.get("id"), None) if isinstance(m.get("id"), str) else None
            if closed and closed.tail:
                closed.tail.cancel()
            gone = CHATS.pop(m.get("id"), None) if isinstance(m.get("id"), str) else None
            if gone:
                for c in CONNS:
                    c.watching.discard(gone.id)
            SINCE.pop(m.get("id"), None)
            await lists_changed()
        elif op == "rename":
            # As Playdown: one line, at most 80 characters; empty goes back
            # to the automatic name. Terminals and chats alike.
            name = " ".join(str(m.get("name") or "").split())[:80]
            print("RENAME", m.get("id"), repr(name), flush=True)
            for x in SESS:
                if x["id"] == m.get("id"):
                    if name: x["custom"] = name
                    else: x.pop("custom", None)
            if chat:
                chat.custom = name or None
            await lists_changed()
        elif op == "attach" and isinstance(m.get("id"), str):
            # As Playdown: the ring plus the mode restore, to the companion
            # that asked; a terminal it does not have gets an empty replay.
            # S-D9: a full-screen program draws itself again right after
            # (`redraw` absent: when it is on the alternate screen), at most
            # once a second per terminal.
            t = TERMS.get(m["id"])
            data = t.replay() if t else b""
            want = m["redraw"] if isinstance(m.get("redraw"), bool) else bool(t and t.alt())
            redraw = DETACH and want and t is not None and t.tui and time.time() - t.redrawn >= 1.0
            ev = {"ev": "scrollback", "id": m["id"], "data": b64(data)}
            if redraw:
                ev["redraw"] = True
                t.redrawn = time.time()
            send(ev)
            print("TERM attach", m["id"], f"bytes={len(data)}", f"alt={bool(t and t.alt())}",
                  "redraw" if redraw else "", flush=True)
            if redraw:
                await w.drain()
                await tui_redraw(t)
        elif op == "detach" and DETACH:
            tid = m.get("id")
            if isinstance(tid, str) and conn.held == tid:
                conn.held = None
                print("TERM detach", tid, "(cover lifted)", flush=True)
            else:
                print("TERM detach", tid, f"(not the held one: {conn.held})", flush=True)
        elif op == "input" and isinstance(m.get("id"), str):
            try:
                d = base64.b64decode(m.get("data") or "")
            except Exception:
                continue
            print("TERM input", m["id"], repr(d)[:160], flush=True)
            t = TERMS.get(m["id"])
            if t is None:
                send({"ev": "error", "msg": "write failed"})
            else:
                await term_input(t, d)
        elif op == "resize" and isinstance(m.get("id"), str):
            cols, rows = m.get("cols"), m.get("rows")
            if not (isinstance(cols, int) and isinstance(rows, int)):
                continue
            t = TERMS.get(m["id"])
            was = conn.held
            conn.held = m["id"]
            print("TERM resize", m["id"], f"{min(cols, 500)}x{min(rows, 300)}",
                  f"(held {m['id']}" + (f", released {was})" if was and was != m["id"] else ")"), flush=True)
            if t:
                t.cols, t.rows = max(1, min(cols, 500)), max(1, min(rows, 300))
                await tui_redraw(t)  # SIGWINCH: a full-screen program draws itself at the new size
        elif op == "interrupt":
            # S-D5: Ctrl-C for a terminal tab; logged so a live test can see it.
            print("TERM interrupt", m.get("id"), flush=True)
            t = TERMS.get(m.get("id")) if isinstance(m.get("id"), str) else None
            if t:
                await term_input(t, b"\x03")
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
            req = m.get("req")
            print("UI", op, f"req={req}", dumps(m), flush=True)
            hit = next((p for p in chat.pending if p.get("r") == req), None)
            if hit is None:
                # As Playdown: a request that is not waiting is ignored.
                print("UI", op, "stale req, ignored", flush=True)
                continue
            chat.pending = [p for p in chat.pending if p is not hit]
            if op == "ui_allow" and not chat.pending:
                # Claude goes on for a moment, then is done.
                chat.busy, chat.done = True, False
                asyncio.ensure_future(finish_soon(chat))
            await to_watchers(chat.id, chat.ui(frm=len(chat.turns)))
            await lists_changed()
        elif op == "ui_interrupt" and chat:
            print("UI ui_interrupt", chat.id, flush=True)
            was = chat.busy
            chat.busy = False
            await to_watchers(chat.id, chat.ui(frm=len(chat.turns)))
            if was:
                await lists_changed()
        elif op == "ui_mode" and chat:
            chat.mode = m.get("mode") or "default"
            await to_watchers(chat.id, chat.ui(frm=len(chat.turns)))
        elif op == "ui_model" and chat:
            chat.model = m.get("model") or "default"
            await to_watchers(chat.id, chat.ui(frm=len(chat.turns)))
        elif op == "ui_effort":
            print("UI", op, dumps(m), flush=True)
            if chat and not OLD:
                await set_effort(chat, m)
        elif op == "ui_history":
            ev = history_answer(m, conn) if switch["history"] else None
            print("UI_HISTORY", dumps({k: v for k, v in m.items() if k != "op"}),
                  "no answer" if ev is None else f"sent={len(ev['sessions'])} more={ev.get('more')}" + (f" error={ev['error']}" if ev.get("error") else ""), flush=True)
            if ev is None:
                pass
            elif not EXTRAS or ev.get("error"):
                send(ev)  # the old fake answered the asker; a refusal is for it alone
            else:
                # As Playdown: to every companion that asked for chat UIs.
                await to_all(ev)
        elif op == "ui_pic":
            got = pic_of(chat, m.get("k"), m.get("n")) if switch["pics"] else None
            print("UI ui_pic", m.get("id"), m.get("k"), m.get("n"),
                  f"sent {len(got[1])} chars" if got else ("no answer (pics off)" if not switch["pics"] else "no such picture"), flush=True)
            if got:
                await to_watchers(m.get("id"), {"ev": "ui_pic", "id": m.get("id"), "k": m.get("k"), "n": m.get("n"),
                                                "mime": got[0], "data": got[1]}, also=conn)
        elif op == "ui_steps" and not switch["steps"]:
            print("UI ui_steps", m.get("tool"), m.get("agent"), "no answer (steps off)", flush=True)
        elif op == "ui_steps":
            print("UI ui_steps", m.get("tool"), m.get("agent"), flush=True)
            await to_watchers(m.get("id"), {"ev": "ui_steps", "id": m.get("id"), "tool": m.get("tool"), "agent": m.get("agent"),
                                            "count": 12, "steps": [f"step {i}" for i in range(12)]}, also=conn)
        elif op == "ui_open":
            await (ui_fork(m) if m.get("fork") is not None and not OLD else ui_open(m))
        elif op == "client_gone":
            gone = unwatch(conn, m.get("cid"))
            print("GONE", m.get("cid"), f"(watches stopped: {len(gone)})" if gone else "", flush=True)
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
        elif op == "rpc" and m.get("cmd") in ("fs_watch", "fs_unwatch"):
            try:
                res = {"ok": True, "result": watch_rpc(conn, m)}
            except RpcError as e:
                res = {"ok": False, "error": str(e)}
            send({"ev": "rpc_result", "rid": m.get("rid"), "cid": m.get("cid"), **res})
        elif op == "rpc" and m.get("cmd") == "agent_login" and W5:
            try:
                check("agent_login", m.get("args") or {}, m.get("ro") or conn.view_only)
                res = {"ok": True, "result": await agent_login(m.get("args") or {})}
            except RpcError as e:
                res = {"ok": False, "error": str(e)}
            send({"ev": "rpc_result", "rid": m.get("rid"), "cid": m.get("cid"), **res})
        elif op == "rpc":
            cmd = m.get("cmd") if isinstance(m.get("cmd"), str) else ""
            if cmd == "agent_providers":
                await asyncio.sleep(0.8)  # Playdown asks the agent's CLI: a slow call
            try:
                res = call(cmd, m.get("args") or {}, m.get("ro") or conn.view_only, key=(id(conn), m.get("cid")))
                send({"ev": "rpc_result", "rid": m.get("rid"), "cid": m.get("cid"), "ok": True, "result": res})
            except Exception as e:
                send({"ev": "rpc_result", "rid": m.get("rid"), "cid": m.get("cid"), "ok": False, "error": str(e)})
            if cmd in ("sys_sample", "top_processes", "agent_meters", "limits", "git_status", "stat"):
                print("RPC", cmd, dumps(m.get("args") or {})[:120], f"cid={m.get('cid')}", flush=True)
        elif op == "detach":
            # A Playdown before S-D8.
            print("TERM detach", m.get("id"), "(unknown op: old Playdown)", flush=True)
            send({"ev": "error", "msg": "unknown op"})
        else:
            print("ignored", dumps(m)[:200], flush=True)
        await w.drain()


async def main():
    if os.path.expanduser("~/.playdown") in os.path.abspath(SOCK):
        sys.exit("refusing to listen inside ~/.playdown: that is the real Playdown's place; use a temp folder")
    if os.path.exists(SOCK):
        os.remove(SOCK)
    # A request may be 16 MiB (the companion's cap) plus its newline.
    srv = await asyncio.start_unix_server(serve, SOCK, limit=2 ** 25)
    print("fake bridge on", SOCK, "(old desktop)" if OLD else "(chat sync v2)", flush=True)
    asyncio.ensure_future(streamer())
    asyncio.ensure_future(poll_cmd())
    async with srv:
        await srv.serve_forever()

asyncio.run(main())
