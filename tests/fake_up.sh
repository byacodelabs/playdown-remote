#!/bin/sh
# Start tests/fake_bridge.py and the companion pointed at it, in a folder of
# their own. Never touches ~/.playdown: the socket, the paired devices and the
# logs all live in that folder. See tests/README-fake-bridge.md.
#
#   tests/fake_up.sh [folder] [port]
#   NAME="Office Mac" tests/fake_up.sh [folder] [port]
#
# NAME: the computer's name apps see (companion --name); without it, this
# computer's host name, the same for every fake started here.
# Same folder and port again: an app paired last time comes back in with the
# token it kept (the devices file is in the folder).
set -eu
cd "$(dirname "$0")/.."
D=${1:-$(mktemp -d /tmp/pdr-fake.XXXXXX)}
mkdir -p "$D"
D=$(cd "$D" && pwd)
case "$D" in "$HOME"/.playdown*) echo "use a folder outside ~/.playdown" >&2; exit 1;; esac
PORT=${2:-$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')}
BIN=${BIN:-target/debug/playdown-remote}
[ -x "$BIN" ] || cargo build

python3 tests/fake_bridge.py "$D/b.sock" >"$D/fake.log" 2>&1 &
echo $! >"$D/fake.pid"
i=0
while [ ! -S "$D/b.sock" ]; do
  i=$((i + 1)); [ $i -lt 50 ] || { echo "the fake bridge did not start, see $D/fake.log" >&2; exit 1; }
  sleep 0.1
done

# The companion's stdin is the supervisor's: append JSON lines to $D/ctl to
# open pairing or answer an app (README "Supervisor protocol").
: >"$D/ctl"
rm -f "$D/ctl.fifo"; mkfifo "$D/ctl.fifo"
tail -f "$D/ctl" >"$D/ctl.fifo" &
echo $! >"$D/tail.pid"
# The companion's HOME is the folder (unless FAKE_REAL_HOME=1): `hello.home`
# is then this folder, the fake projects show as ~/proj, ~/proj2, ~/proj3, and
# a folder browser that starts at home stays inside it. --socket and --devices
# are given, so nothing else of the companion reads HOME.
if [ "${FAKE_REAL_HOME:-}" != 1 ]; then HOME=$D; export HOME; fi
if [ -n "${NAME:-}" ]; then
  "$BIN" --json --socket "$D/b.sock" --port "$PORT" --devices "$D/devices.json" --name "$NAME" <"$D/ctl.fifo" >"$D/out.jsonl" 2>"$D/companion.log" &
else
  "$BIN" --json --socket "$D/b.sock" --port "$PORT" --devices "$D/devices.json" <"$D/ctl.fifo" >"$D/out.jsonl" 2>"$D/companion.log" &
fi
echo $! >"$D/companion.pid"
i=0
while [ ! -s "$D/out.jsonl" ]; do
  i=$((i + 1)); [ $i -lt 100 ] || { echo "the companion did not start, see $D/companion.log" >&2; exit 1; }
  sleep 0.1
done

# The token of this run is in the link the ready line carries (#t=<token>).
python3 -c 'import json, re, sys; l = json.loads(open(sys.argv[1]).readline()); print(re.search(r"#t=([0-9a-f]+)", l["urls"][0]["url"]).group(1))' "$D/out.jsonl" >"$D/token"
echo "$PORT" >"$D/port"
echo "folder: $D"
echo "port:   $PORT"
echo "name:   $(python3 -c 'import json, sys; print(json.loads(open(sys.argv[1]).readline()).get("name", "?"))' "$D/out.jsonl")"
echo "token:  $(cat "$D/token")"
echo "page:   http://127.0.0.1:$PORT/#t=$(cat "$D/token")"
echo "ws:     ws://127.0.0.1:$PORT/ws?token=$(cat "$D/token")"
echo "stop:   kill \$(cat $D/companion.pid $D/tail.pid $D/fake.pid)"
