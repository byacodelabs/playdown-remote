#!/usr/bin/env python3
"""Fake Playdown bridge for testing playdown-remote: JSON-lines on a unix socket.
Implements rpc against the real filesystem (same shapes as src-tauri/src/rpc.rs)."""
import asyncio, base64, json, os, sys, shutil, subprocess

SOCK = sys.argv[1]
# Three Playdown windows = three projects (set FAKE_ONE_WINDOW=1 for the old single window).
ROOTS = {"main": "/tmp/pdfake/proj", "win-1": "/tmp/pdfake/proj2", "win-2": "/tmp/pdfake/proj3"}
if os.environ.get("FAKE_ONE_WINDOW"): ROOTS = {"main": "/tmp/pdfake/proj"}
SESS = [{"id": "t1", "label": "Terminal 1", "status": "idle", "ws": "main"},
        {"id": "t2", "label": "Terminal 2", "title": "build", "status": "working", "ws": "main"},
        {"id": "t3", "label": "Terminal 1", "status": "blocked", "ws": "win-1"}]
SESS = [s for s in SESS if s["ws"] in ROOTS]
scroll = {"t1": b"fake terminal t1 (main)\r\n$ ", "t2": b"fake terminal t2 (building)\r\n", "t3": b"fake terminal t3 (project two) Allow? [y/n]\r\n"}
# ---- a fake Claude chat (kind "claude-ui") in project main ----
SESS.append({"id": "c1", "label": "Claude", "title": "Fix the discount bug", "status": "blocked", "kind": "claude-ui", "ws": "main"})
PNG = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="
def mk_meta():
    return {"st": "idle", "busy": CHAT["busy"], "starting": False, "mode": CHAT["mode"], "model": "sonnet", "modelName": "Sonnet 5.5",
            "effort": None, "ultra": False, "tok": 41200, "cost": 0.37, "cwd": "/tmp/pdfake/proj",
            "models": [{"v": "default", "t": "Default", "s": "recommended"}, {"v": "sonnet", "t": "Sonnet 5.5", "s": "fast"}, {"v": "opus", "t": "Opus 5.5", "s": "most capable"}],
            "levels": [["low", "Low"], ["medium", "Medium"], ["high", "High"], ["max", "Max"]],
            "modes": [["default", "Ask", "ask before edits", False], ["acceptEdits", "Accept edits", "edits without asking", False], ["plan", "Plan", "plan first", False], ["bypassPermissions", "Bypass", "no questions asked", True]],
            "ultraOk": True, "wfs": []}
CHAT = {"busy": False, "mode": "default", "turns": [
    {"k": "t1", "d": True, "u": "The discount is applied twice on the cart page. Can you find out why?", "ims": ["data:image/png;base64," + PNG], "i": 1,
     "rows": [{"t": "think", "on": False, "ms": 4200},
              {"t": "text", "x": "I'll look at the cart code first.\n\n**Plan**\n1. find where `discount` is computed\n2. check the call sites"},
              {"t": "tool", "n": "Grep", "v": "Searched", "d": "discount in src/", "s": "ok", "out": "src/cart.rs:42: let total = apply_discount(total);\nsrc/cart.rs:57: let total = apply_discount(total);"},
              {"t": "tool", "n": "Read", "v": "Read", "d": "src/cart.rs", "s": "ok"},
              {"t": "tool", "n": "TodoWrite", "v": "Updated to-dos", "d": "3 items", "s": "ok", "todos": [["completed", "Find the call sites"], ["in_progress", "Remove the second call"], ["pending", "Run the tests"]]},
              {"t": "tool", "n": "Edit", "v": "Edited", "d": "src/cart.rs", "s": "ok", "diff": [["@", "@@ -55,5 +55,4 @@"], [" ", "    let total = sum(items);"], ["-", "    let total = apply_discount(total);"], ["+", "    // discount already applied above"], [" ", "    total"]]},
              {"t": "tool", "n": "Task", "v": "Agent", "d": "Review the change", "s": "ok", "res": "Looks right. One caveat: **rounding** differs.", "kids": [{"t": "text", "x": "Checking rounding…"}, {"t": "tool", "n": "Read", "v": "Read", "d": "src/money.rs", "s": "ok"}]},
              {"t": "text", "x": "Found it: `apply_discount` was called twice (lines 42 and 57). I removed the second call."}], "ms": 38000},
    ], "pending": [{"r": "p1", "n": "Bash", "v": "Run", "d": "cargo test", "cmd": "cargo test --lib cart", "always": "Always allow `cargo test`"}]}
def chat_ev(frm=0):
    return {"ev": "ui", "id": "c1", "meta": mk_meta(), "pending": CHAT["pending"], "offset": 0, "from": frm, "turns": CHAT["turns"][frm:]}
chat_attached = set()

def workspaces_ev():
    out = []
    for ws, root in ROOTS.items():
        ss = [s for s in SESS if s["ws"] == ws]
        out.append({"ws": ws, "root": root, "name": os.path.basename(root), "open": True,
                    "sessions": len(ss), "blocked": sum(1 for s in ss if s["status"] == "blocked")})
    return {"ev": "workspaces", "workspaces": out}
SKIP = {"node_modules", ".git", "target"}
view_only = True

def tree(p):
    out = []
    for n in sorted(os.listdir(p), key=lambda x: (not os.path.isdir(os.path.join(p, x)), x.lower())):
        fp = os.path.join(p, n)
        if os.path.isdir(fp):
            if n in SKIP: continue
            out.append({"name": n, "path": fp, "is_dir": True, "children": tree(fp)})
        else:
            out.append({"name": n, "path": fp, "is_dir": False})
    return out

def stamp(p):
    st = os.stat(p); return f"{st.st_mtime_ns}-{st.st_size}"

WRITE = {"write_file", "fs_write_stamped", "create_file", "create_dir", "rename_path", "delete_path", "kill_process", "import_file"}

def call(cmd, a):
    if cmd in WRITE and view_only: raise Exception("this device is view-only")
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
    if cmd == "agent_usage": return [{"session_id": "s1", "cwd": "/tmp/pdfake/proj", "model": "claude-sonnet-5-5", "context_tokens": 41200, "input": 1200, "output": 9000, "cache_read": 30000, "cache_write": 2000, "cost_usd": 0.37, "limit": None, "last_activity": 1797985000}]
    if cmd in ("agent_providers", "agent_meters"): return []
    if cmd == "kill_process": print("KILL", a, flush=True); return None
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
                except Exception: pass
        return res
    raise Exception("not available remotely: " + cmd)

async def serve(r, w):
  try:
    await serve2(r, w)
  except BaseException as e:
    import traceback; traceback.print_exc(); sys.stdout.flush(); sys.stderr.flush()

async def serve2(r, w):
    global view_only
    def send(o): w.write((json.dumps(o, separators=(",", ":")) + "\n").encode())
    async def poll():
        while True:
            await asyncio.sleep(0.5)
            if os.path.exists("/tmp/pdfake/cmd"):
                c = open("/tmp/pdfake/cmd").read().strip(); os.remove("/tmp/pdfake/cmd")
                try:
                    # "!close win-1": that Playdown window was closed on the computer.
                    if c.startswith("!close "):
                        ws = c.split()[1]; ROOTS.pop(ws, None)
                        SESS[:] = [x for x in SESS if x.get("ws") != ws]
                        send({"ev": "sessions", "sessions": SESS}); send(workspaces_ev()); await w.drain()
                    elif c: send(json.loads(c)); await w.drain()
                except Exception: return
    asyncio.ensure_future(poll())
    while True:
        line = await r.readline()
        if not line: break
        m = json.loads(line); op = m.get("op")
        if op in ("pair_code","pair_request","pair_end","devices"):
            print("PAIR", json.dumps({k:v for k,v in m.items() if k not in ("qr_svg","payload")}), flush=True)
            if op == "pair_request":
                await asyncio.sleep(float(os.environ.get("APPROVE_AFTER","4")))
                send({"ev":"pair_decision","pid":m["pid"],"approve":os.environ.get("DECIDE","approve")=="approve","access":os.environ.get("ACCESS","full")})
        elif op == "hello":
            view_only = m.get("view_only", True)
            print("hello", {k: m.get(k) for k in ("caps", "view_only")}, flush=True)
            send({"ev": "hello", "v": 1, "app": "fake", "version": "0"}); send({"ev": "sessions", "sessions": SESS}); send(workspaces_ev()); send({"ev":"pair_open"}); send({"ev":"devices_get"})
        elif op == "sessions": send({"ev": "sessions", "sessions": SESS}); send(workspaces_ev())
        elif op == "open":
            ws = m.get("ws") or "main"
            n = len(SESS) + 1; sid = f"t{n}"
            if ws in ROOTS:
                SESS.append({"id": sid, "label": f"Terminal {n}", "status": "idle", "ws": ws}); scroll[sid] = f"new terminal {sid} in {ws}\r\n$ ".encode()
                print("OPEN", ws, sid, flush=True)
                send({"ev": "sessions", "sessions": SESS}); send(workspaces_ev())
        elif op == "close":
            print("CLOSE", m.get("id"), flush=True)
            SESS[:] = [x for x in SESS if x["id"] != m.get("id")]
            send({"ev": "sessions", "sessions": SESS}); send(workspaces_ev())
        elif op == "rename":
            print("RENAME", m.get("id"), m.get("name"), flush=True)
            for x in SESS:
                if x["id"] == m.get("id"):
                    if (m.get("name") or "").strip(): x["custom"] = m["name"].strip()
                    else: x.pop("custom", None)
            send({"ev": "sessions", "sessions": SESS}); send(workspaces_ev())
        elif op == "attach": send({"ev": "scrollback", "id": m["id"], "data": base64.b64encode(scroll.get(m["id"], b"")).decode()})
        elif op == "input":
            d = base64.b64decode(m["data"]); send({"ev": "output", "id": m["id"], "data": base64.b64encode(d.replace(b"\r", b"\r\n")).decode()})
        elif op == "ui_attach":
            chat_attached.add(m["id"]); e = chat_ev(0); e["id"] = m["id"]; send(e)
        elif op == "ui_detach":
            chat_attached.discard(m["id"]); print("UI_DETACH", m["id"], flush=True)
        elif op in ("ui_send", "ui_allow", "ui_deny", "ui_interrupt", "ui_mode", "ui_model", "ui_effort", "ui_pic", "ui_history", "ui_open", "ui_steps"):
            print("UI", op, json.dumps({k: (v if k != "files" else [f["name"] for f in v]) for k, v in m.items()}), flush=True)
            if op == "ui_send":
                n = len(CHAT["turns"]) + 1
                CHAT["turns"].append({"k": f"t{n}", "d": False, "u": m["text"], "fl": [f["name"] for f in m.get("files", [])], "rows": []})
                CHAT["busy"] = True; send(chat_ev(n - 1)); await w.drain()
                await asyncio.sleep(1.0)
                CHAT["turns"][-1]["rows"] = [{"t": "text", "x": "Got it — you said: **" + m["text"] + "**"}]; CHAT["turns"][-1]["d"] = True; CHAT["busy"] = False
                send(chat_ev(n - 1))
            elif op in ("ui_allow", "ui_deny"):
                CHAT["pending"] = []; send(chat_ev(len(CHAT["turns"])))
            elif op == "ui_mode":
                CHAT["mode"] = m["mode"]; send(chat_ev(len(CHAT["turns"])))
            elif op == "ui_history":
                send({"ev": "ui_history", "cwd": "/tmp/pdfake/proj", "sessions": [{"id": "11111111-1111-1111-1111-111111111111", "t": "Refactor the parser", "p": "split lexer and parser", "m": 1797980000, "sz": 12345, "rid": None}, {"id": "22222222-2222-2222-2222-222222222222", "t": "Fix the discount bug", "p": "find out why", "m": 1797985000, "sz": 999, "rid": "c1"}]})
            elif op == "ui_pic":
                send({"ev": "ui_pic", "id": "c1", "k": m["k"], "n": m["n"], "mime": "image/png", "data": PNG})
            elif op == "ui_open":
                n = len(SESS) + 1; SESS.append({"id": f"c{n}", "label": "Claude", "title": "New chat", "status": "idle", "kind": "claude-ui", "ws": m.get("ws") or "main"})
                send({"ev": "sessions", "sessions": SESS}); send(workspaces_ev())
        elif op == "client_gone":
            print("GONE", m.get("cid"), flush=True)
        elif op == "rpc" and m.get("cmd") == "workspace_open":
            path = (m.get("args") or {}).get("path") or ""
            print("WORKSPACE_OPEN", path, "ro=" + str(m.get("ro")), flush=True)
            if m.get("ro") or view_only: res = {"ok": False, "error": "this device is view-only"}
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
                    send(workspaces_ev())
            send({"ev": "rpc_result", "rid": m["rid"], "cid": m.get("cid"), **res})
        elif op == "rpc" and m.get("cmd") == "fs_watch":
            cid = m.get("cid"); root = m["args"]["path"]
            snap = lambda: {os.path.join(d, f): os.stat(os.path.join(d, f)).st_mtime_ns for d, _, fs in os.walk(root) for f in fs}
            async def watch(cid=cid, root=root, send=send):
                seen = snap()
                while True:
                    await asyncio.sleep(0.4)
                    now = snap()
                    ch = [p for p in now if seen.get(p) != now[p]] + [p for p in seen if p not in now]
                    if ch: send({"ev": "fs_change", "cid": cid, "paths": ch}); await w.drain()
                    seen = now
            asyncio.ensure_future(watch())
            send({"ev": "rpc_result", "rid": m["rid"], "cid": cid, "ok": True, "result": None})
        elif op == "rpc":
            try:
                res = call(m["cmd"], m.get("args") or {}); send({"ev": "rpc_result", "rid": m["rid"], "cid": m.get("cid"), "ok": True, "result": res})
            except Exception as e:
                send({"ev": "rpc_result", "rid": m["rid"], "cid": m.get("cid"), "ok": False, "error": str(e)})
        await w.drain()

async def main():
    if os.path.exists(SOCK): os.remove(SOCK)
    srv = await asyncio.start_unix_server(serve, SOCK, limit=2**24)
    print("fake bridge on", SOCK, flush=True)
    async with srv: await srv.serve_forever()
asyncio.run(main())
