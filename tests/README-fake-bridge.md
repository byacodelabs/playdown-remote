# A fake Playdown for trying apps

`tests/fake_bridge.py` stands in for the desktop app at the other end of the
bridge socket, so the companion, the page and the phone apps can be tried
without Playdown. It speaks chat sync v2 (`docs/CHAT_SYNC.md` in
playdown-mobile). Python 3 standard library only.

It always runs on a socket in a folder of its own. Never point it, or the
companion started here, at `~/.playdown/bridge.sock`: that is the real
Playdown's, and the fake refuses to listen inside `~/.playdown`.

## What it has

- Terminals `t1`, `t2`, `t3` (typing echoes back) and three Playdown windows,
  each a project folder inside the fake's folder; `rpc` file commands work on
  those folders.
- Chat `c1`, "Fix the discount bug": 230 turns, the same every run. Markdown
  with a table every tenth turn, Bash, Edit (with a diff), Grep, Read,
  Agent (with nested rows), TodoWrite, notes, a few dividers, a finished
  background command, and a Workflow card at ix 40 and ix 214. A permission
  request is waiting.
- Chat `c2`, "Live stream demo": 60 turns to start with, then a new turn
  every 4 seconds (`FAKE_STREAM_EVERY`), written in steps like a real reply.
- Every turn carries `ix` and `h`; every `ui` event `n` and `win` (the last
  50 turns); `meta.sid` is the chat's Claude session id.
- `ui_attach` with `v:2` / `have`: the window from the first turn the phone
  lacks or has with another hash (`from` says where), as Playdown answers
  it. Without: the whole window.
- `ui_page {before, n, have}`: up to 100 turns below `before` (`n` 1 to 100,
  50 when missing), leaving out those in `have` with the same hash; the event
  has `from`, the lowest index the page covers. `before: 0` gives
  `turns: []`. Answered only to companions watching the chat, as Playdown does.
- `ui_send` with `cid`: about 300 ms later the user's turn shows up with that
  `cid`, then the reply in two steps. There is no `ui_ack ok:true` (Playdown
  sends none either: the turn is the answer). While busy (the chat is
  replying, or the busy switch is on) it is refused with
  `ui_ack ok:false why:"busy"`; an empty message gets `why:"empty"`, an
  unknown chat `why:"gone"` (to the asking companion only). A `cid` that is
  not 1 to 64 of `A-Z a-z 0-9 . _ : -` is not sent at all. The last 200
  `cid`s of a chat are remembered: a repeat is ignored.
- `FAKE_OLD_DESKTOP=1`: a Playdown from before chat sync v2 (40 turns, no
  `ix`/`h`/`n`/`win`/`sid`, `ui_page` answered `unknown op`, no `ui_ack`), to
  try an app's fallback.

## Run it

From the repository root:

```sh
cargo build
tests/fake_up.sh
```

It starts both in a new folder `/tmp/pdr-fake.XXXXXX` on a free port, and
prints what you need:

```
folder: /tmp/pdr-fake.AbC123
port:   <port>
token:  <token>
page:   http://127.0.0.1:<port>/#t=<token>
ws:     ws://127.0.0.1:<port>/ws?token=<token>
stop:   kill $(cat /tmp/pdr-fake.AbC123/companion.pid /tmp/pdr-fake.AbC123/tail.pid /tmp/pdr-fake.AbC123/fake.pid)
```

The token is new on every start (the companion makes it; it is read from the
`--json` ready line and kept in `<folder>/token`, the port in
`<folder>/port`). Use the `stop` line to end all three processes.

`tests/fake_up.sh <folder> <port>` starts again in the same folder on the same
port. A phone on another device reaches the companion on the computer's LAN or
Tailscale address with that port (`<folder>/out.jsonl` lists them).

The same, by hand:

```sh
D=$(mktemp -d /tmp/pdr-fake.XXXXXX)
PORT=7499                                   # any free port
python3 tests/fake_bridge.py "$D/b.sock" > "$D/fake.log" 2>&1 &
target/debug/playdown-remote --json --socket "$D/b.sock" --port "$PORT" \
  --devices "$D/devices.json" > "$D/out.jsonl" 2> "$D/companion.log" < /dev/null &
head -1 "$D/out.jsonl"                      # the urls carry #t=<token>
```

`--socket` picks the bridge socket and `--devices` the paired-devices file:
with both in the folder nothing of the real setup is read or written.

## Check it

```sh
D=/tmp/pdr-fake.AbC123                      # the folder fake_up.sh printed
python3 tests/ws_check.py "$(cat $D/port)" "$(cat $D/token)" "$D" --pair
```

A phone in a script: attach with `have` gets the window from the first turn
it lacks, paging reaches ix 0, a `cid` comes back on its turn and a repeat is
not sent twice, the busy switch gives `ui_ack ok:false why=busy`, an unknown
chat `why=gone`, a malformed `cid` is not sent, the streaming chat grows.
`--pair` also pairs an app the way the phone app does and attaches with its
own token. It ends with `ALL PASS`.

## Pair the phone app

The run's token (`/ws?token=…`) is enough for chats. Files and meters
(`rpc`) need a paired app. With the companion started by `fake_up.sh`, its
supervisor stdin is `<folder>/ctl`: append one JSON line per command.

```sh
echo '{"cmd":"pair","open":true}' >> $D/ctl
grep '"event":"pairing"' $D/out.jsonl | tail -1     # "app":{"code":"K7Q2-9XMF",…,"link":"playdown://pair?…"}
# enter the code in the app (or scan the link as a QR), then:
grep '"event":"request"' $D/out.jsonl | tail -1     # its "pid" and "confirm"
echo '{"cmd":"decide","pid":1,"approve":true,"access":"full"}' >> $D/ctl
```

The app keeps its token, and the companion keeps the device in
`<folder>/devices.json`: started again with the same folder and port, the app
comes back in without pairing.

## While it runs

Write one command into `<folder>/cmd`; it is read and removed every half
second and shows in `<folder>/fake.log`:

```sh
echo 'busy on'    > $D/cmd    # every ui_send: ui_ack ok:false why=busy
echo 'busy off'   > $D/cmd
echo 'stream off' > $D/cmd    # pause chat c2 (stream on to go on)
echo 'rewind c1 200' > $D/cmd # keep the first 200 turns of c1 (a rewind or fork: n drops)
echo '{"ev":"ui_ack","id":"c1","cid":"x","ok":false,"why":"starting"}' > $D/cmd   # any line, to every companion
```

`FAKE_BUSY=1` starts with the busy switch on.
