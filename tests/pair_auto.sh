#!/bin/sh
# Plays the person at the computer for one pairing with a companion started
# by tests/fake_up.sh (its supervisor stdin is <folder>/ctl, its JSON lines go
# to <folder>/out.jsonl).
#
#   tests/pair_auto.sh <folder> [full|view|deny|cancel|none]
#
#   full    approve with full access (the default)
#   view    approve, look only
#   deny    the app shows "declined"
#   cancel  pairing closes while the app waits: "cancelled"
#   none    no answer: after 2 minutes the app shows "timeout"
#
# Prints code, link, addrs and name; waits for the app to ask (up to
# PAIR_WAIT seconds, default 300) and prints pid, device, via and confirm;
# answers; then prints end and, when approved, deviceId and access. Closes
# pairing afterwards (not with `none`). Exit 0 when the request ended as the
# mode asked, else 1. See tests/README-fake-bridge.md.
set -eu
D=${1:?usage: tests/pair_auto.sh <folder> [full|view|deny|cancel|none]}
MODE=${2:-full}
case "$MODE" in full|view|deny|cancel|none) ;; *) echo "unknown mode: $MODE" >&2; exit 2;; esac
[ -e "$D/ctl" ] && [ -e "$D/out.jsonl" ] || { echo "$D is not a folder of tests/fake_up.sh" >&2; exit 2; }
exec python3 - "$D" "$MODE" "${PAIR_WAIT:-300}" <<'EOF'
import json, sys, time

folder, mode, wait = sys.argv[1], sys.argv[2], float(sys.argv[3])
ctl, out = f"{folder}/ctl", f"{folder}/out.jsonl"
seen = len(open(out).read().splitlines())


def tell(cmd):
    with open(ctl, "a") as f:
        f.write(json.dumps(cmd) + "\n")


def show(key, value):
    print(f"{key + ':':10}{value}", flush=True)


def next_line(pred, secs, what, start=None):
    """The first line after `seen` (or after `start`, without moving on) that matches."""
    global seen
    at = seen if start is None else start
    end = time.time() + secs
    while time.time() < end:
        lines = open(out).read().splitlines()
        for line in lines[at:]:
            at += 1
            try:
                ev = json.loads(line)
            except ValueError:
                continue
            if pred(ev):
                if start is None:
                    seen = at
                return ev
        time.sleep(0.2)
    sys.exit(f"timed out waiting for {what}")


# The device list as it is now, so the new device can be told apart later.
tell({"cmd": "state"})
next_line(lambda e: e.get("event") == "devices", 10, "the device list")
tell({"cmd": "pair", "open": True})
opened = next_line(lambda e: e.get("event") == "pairing" and e.get("open") is True, 10, "pairing to open")
app = opened["app"]
show("code", app["code"])
show("link", app["link"])
show("addrs", " ".join(a["addr"] for a in app.get("addrs", [])))
show("name", app.get("name", ""))
print(f"waiting up to {wait:.0f} s for the app to ask ...", flush=True)

asked = next_line(lambda e: e.get("event") == "request" and "confirm" in e, wait, "an app to ask")
asked_at = seen
pid = asked["pid"]
show("pid", pid)
platform = f" ({asked['platform']})" if asked.get("platform") else ""
show("device", f"{asked.get('name', '')}{platform}")
show("via", f"{asked.get('via')} (encrypted: {str(bool(asked.get('encrypted'))).lower()})")
c = str(asked["confirm"])
show("confirm", f"{c[:3]} {c[3:]}" if len(c) == 6 else c)

if mode in ("full", "view"):
    tell({"cmd": "decide", "pid": pid, "approve": True, "access": mode})
elif mode == "deny":
    tell({"cmd": "decide", "pid": pid, "approve": False})
elif mode == "cancel":
    tell({"cmd": "pair", "open": False})
# none: no answer; the request runs out on its own (2 minutes).

ended = next_line(lambda e: e.get("event") == "request" and e.get("pid") == pid and "end" in e,
                  180 if mode == "none" else 30, "the request to end")
show("end", ended["end"])
ok = ended["end"] == {"full": "approved", "view": "approved", "deny": "denied",
                      "cancel": "cancelled", "none": "timeout"}[mode]
if ended["end"] == "approved":
    # Ids listed before it asked: the new device is the one not among them.
    # The list may come just before or after the end line.
    known = set()
    for line in open(out).read().splitlines()[:asked_at]:
        try:
            ev = json.loads(line)
        except ValueError:
            continue
        if ev.get("event") == "devices":
            known = {x["id"] for x in ev["devices"]}
    new = lambda e: [x for x in e.get("devices", []) if x["id"] not in known and x["name"] == asked["name"]]
    dev = next_line(lambda e: e.get("event") == "devices" and new(e), 5, "the device list", asked_at)
    mine = new(dev)[-1]
    show("deviceId", mine["id"])
    show("access", mine.get("access", ""))
if mode != "none" and mode != "cancel":
    tell({"cmd": "pair", "open": False})
sys.exit(0 if ok else 1)
EOF
