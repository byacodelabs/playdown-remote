# A fake Playdown for trying apps

`tests/fake_bridge.py` stands in for the desktop app at the other end of the
bridge socket, so the companion, the page and the phone apps can be tried
without Playdown. It speaks chat sync v2 (`docs/CHAT_SYNC.md` in
playdown-mobile). Python 3 standard library only.

It always runs on a socket in a folder of its own. Never point it, or the
companion started here, at `~/.playdown/bridge.sock`: that is the real
Playdown's, and the fake refuses to listen inside `~/.playdown`.

## What it has

- Terminals `t1`, `t2` (window `main`), `t3` (`win-1`, blocked) and `t4`
  (`win-2`, started with the agent command: `agent: true`); typing echoes
  back. Since wave 3 they are fixtures for a terminal renderer (FB-7, below):
  `t1` a shell with colours, wide characters, links and a BEL, `t2` a build
  log longer than the 64 KiB ring, `t4` a full-screen program. Three Playdown windows, each a project folder inside the fake's
  folder (`proj`, `proj2`, `proj3`); `rpc` file commands work on those
  folders. Two folders with no window, `code/side-project` (with `src/`)
  and `code/notes`, for a folder browser and for history by `cwd`.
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
- The session extras of wave 2 (formats below): `pv`, `wf`, `since` and
  `agent` on session rows, `branch` on workspaces, `ui_history` with
  `ws`/`cwd`/`q`/`find`/`before`/`limit` and rows with `f`/`c`/`br`,
  `ui_open` with `resume`/`title`, `open` with `agent`, `rename` and
  `close` on chats too, `rpc` `list_dir`. `FAKE_NO_EXTRAS=1` turns all of
  them off (a Playdown with chat sync v2 but before wave 2), to try an app's
  fallback; `FAKE_OLD_DESKTOP=1` implies it.

### Chat fixtures (wave 3 of playdown-mobile, FB-6)

All in chat `c1` (its turn count stays 230, so the checks above still hold):

- **Days.** The turns of the window (ix 180..229) fall on three days: ix
  180..199 three days ago from 10:00, 200..214 yesterday from 14:00,
  215..229 the last 15 minutes. Older pages go back six days.
- **Cost.** Every finished turn has `cost` (USD, the session's total so far,
  as Claude reports `total_cost_usd`), rising; `meta.cost` is the last one
  (4.93 at the start). A reply to a phone's message adds 0.0123.
- **Rows.** ix 220: an `ExitPlanMode` row with `plan` (Markdown with a list
  and a table), a Bash row and an Edit row with `s: "err"` and their error in
  `out`. ix 221: background tasks with every `bg` label: an Agent `running`
  (`s: "run"`, `now`, `kids`), a Bash `running`, an Agent `stopped`
  (`s: "off"`, `ms`), an Agent `no result` (`s: "off"`), a Bash `failed`
  (`s: "err"`), a Bash `done`, and two `tl` lines. ix 222: a running
  `Workflow` (`id: "wf222"`, three agents; `ui_steps` gives 12 steps).
- **meta.bg / meta.wfs.** While the background tasks run (from the start;
  `bg c1 off` / `bg c1 on`): `meta.bg` = the Agent `bg-ag1` and the command
  `bg-cmd1` (each `id` is a tool row's `id` in ix 221, `el` in 5 s steps),
  `meta.wfs` = `wf222` with its two running agents. With `bg c1 off` the rows
  end (`done`, `stopped`, the workflow `completed`) and both lists are empty.
- **Pictures.** `c1-last` (ix 229) has `i: 2` and two thumbnails (PNG data
  URLs; Playdown's are ~144 px JPEG). `ui_pic` `n: 0` answers a 320x200 PNG,
  `n: 1` a 1600x1200 PNG of about 0.9 M base64 characters (Playdown sends at
  most about 1.2 M). Any other `k`/`n` gets no answer, as from Playdown;
  `pics off` stops all answers (an app's timeout). `thumbs c1` blanks the
  thumbnails (`ims: ["", ""]`, the turn's `h` changes) and fills them again 2 s
  later.
- **Effort.** `meta.levels` = low, medium, high, xhigh ("Extra high"), max;
  `meta.effort` is `null` (auto) at first; `meta.ultraOk` true (`ultraok c1
  off` hides Ultracode). `ui_effort {level}` sets `meta.effort` (`auto` → `null`)
  and adds a turn `{u: "/effort high", c: "/effort", div: "Effort: High"}`
  (Playdown's label: the level with a capital, so `xhigh` → "Effort: Xhigh");
  `{level: "ultracode", on}` sets `meta.ultra` and adds "Ultracode on|off".
  Ignored while the chat works (`busy`), as Playdown does.
- **Sending files.** `ui_send` takes `files` as Playdown does: the first 6,
  each with a `name` ≤ 200 characters, a `mime` ≤ 100 and base64 `data` ≤ 8 M
  characters; anything else is left out (logged). Text over 64 000
  characters counts as none. Nothing left: `ui_ack why: "empty"`. Pictures
  (`image/jpeg|png|gif|webp`) make the turn's `i` and `ims` (`""` first,
  filled 0.5 s later; `ui_pic` on that turn answers the picture as sent);
  other files are saved in `<folder>/uploads/<n>/<name>` (≤ 8 MiB each) and
  named in `fl`; the reply names them.
- **Refusals.** `nack <why>` refuses the next `ui_send` with that `why`, so
  each refusal can be seen in an app: `big` and `readonly` really come from
  the companion (a request over 16 MiB; a device that may look only), `busy`,
  `starting`, `empty` and `gone` from Playdown.

```json
{"ev":"ui_pic","id":"c1","k":"c1-last","n":1,"mime":"image/png","data":"iVBORw0KGgo…"}
{"k":"c1-231","d":true,"ts":1798152300000,"te":1798152300200,"u":"/effort high","c":"/effort","div":"Effort: High","ix":231,"h":"…"}
{"k":"c1-232","d":false,"ts":1798152310000,"u":"with files","rows":[],"fl":["notes.txt"],"i":1,"ims":[""],"cid":"…","ix":232,"h":"…"}
"bg":[{"id":"bg-ag1","k":"agent","nm":"Review the change","ty":"code-reviewer","ln":"Reading src/cart.rs","el":65000},
      {"id":"bg-cmd1","k":"cmd","nm":"npm run dev","ty":"","ln":"","el":185000}],
"wfs":[{"id":"wf222","nm":"fix-discount","ag":[["Write the fix","Editing src/cart.rs"],["Run the tests","cargo test --lib cart"]]}]
```

### Terminal fixtures (wave 3, FB-7)

Each terminal keeps what Playdown keeps: the last 64 KiB of output, cut by
bytes (so the ring may start inside an escape sequence or a character), and
the DEC private modes seen in it. `attach` answers, to the companion that
asked, the ring plus a suffix that sets every mode that differs from a fresh
terminal, in mode order (Playdown's `mode_restore`). Output goes to every
companion; the companion passes it only to connections that attached.

- `t1`: a shell. `ls --color`, 16/bright/background colours, a 256-colour
  ramp, a truecolour ramp, bold/dim/italic/underline/inverse/strike, a line
  with accents, CJK, an emoji, a combining accent and box drawing,
  `http://localhost:5173/` and `http://127.0.0.1:5173/` (to rewrite to the
  address that answered), an OSC 8 link, and a BEL inside the replay (it must
  not ring). Typing echoes; Enter runs `ls`, `colours`, `clear`, `bell`,
  `date` or `tui` (anything else: "<word>: ran on the fake computer");
  `^C` prints `^C` and a new prompt; backspace works.
- `t2`: a build log of about 90 KB: the replay is exactly 65 536 bytes and
  starts inside a UTF-8 character on purpose (decode with `allowMalformed`).
- `t3`: one yellow line "Allow? [y/n]".
- `t4`: a full-screen program: alternate screen (1049), app cursor keys (1),
  hidden cursor (25 off), mouse 1000/1002/1006, bracketed paste (2004). Its
  replay ends with `\x1b[?1h\x1b[?25l\x1b[?1000h\x1b[?1002h\x1b[?1006h\x1b[?1049h\x1b[?2004h`.
  It draws a box at the terminal's size (80x24 until a `resize`) and draws
  again on every `resize` (as after SIGWINCH). Keys, SGR mouse clicks and
  pastes show inside it and in `fake.log`.
- `redraw` (S-D9): `attach` of a terminal whose program is on the alternate
  screen (or with `"redraw": true`) is answered with `"redraw": true` and the
  program's next frame follows as `output`; at most once a second per
  terminal; `"redraw": false` never.
- `detach` (S-D8): the fake keeps, per companion, the terminal last resized
  (the one Playdown covers). `detach` of that one logs `TERM detach t1 (cover
  lifted)`, of another `TERM detach t1 (not the held one: …)`. `status` with
  `viewers: 0` releases it too. The companion sends `detach` when the last
  of its connections showing that terminal lets go of it.
- Its hello says `"caps":["detach","redraw"]`. `FAKE_NO_DETACH=1` (or
  `FAKE_OLD_DESKTOP=1`): no `caps`, no `redraw`, and `detach` answered with
  `{"ev":"error","msg":"unknown op"}` like an older Playdown (the companion
  then never sends it one).

`fake.log` lines for a live check:

```
TERM attach t1 bytes=3149 alt=False
TERM attach t4 bytes=… alt=True redraw
TERM input t1 b'\x03'
TERM resize t1 100x30 (held t1)
TERM resize t4 60x20 (held t4, released t1)
TERM detach t1 (cover lifted)
TERM mouse button=0 at 10,5 press t4
TERM paste t4 11 bytes b'pasted text'
TERM key t4 up
TERM released t4 (no viewers)
```

Commands (into `<folder>/cmd`):

```sh
echo 'tail t1 on'  > $D/cmd   # a coloured log line every 0.5 s (FAKE_TAIL_EVERY), as two chunks cut inside a character; tail t1 off
echo 'bel t1'      > $D/cmd   # a BEL as live output (should vibrate, unlike the one in the replay)
echo 'split t1'    > $D/cmd   # "UTF-8 split: héllo 世界 🎉 ✓" one byte per output event
echo 'flood t2 100' > $D/cmd  # 100 KB of output at once: the ring wraps
echo 'tui t1 on'   > $D/cmd   # t1 starts the full-screen program; tui t4 off ends t4's
echo 'bg c1 off'   > $D/cmd   # background tasks end (meta.bg/wfs empty); bg c1 on
echo 'thumbs c1'   > $D/cmd   # c1-last thumbnails "" for 2 s
echo 'pics off'    > $D/cmd   # ui_pic unanswered (pics on); steps off|on for ui_steps
echo 'nack big'    > $D/cmd   # the next ui_send: ui_ack why=big (readonly|busy|starting|empty|gone)
echo 'ultraok c1 off' > $D/cmd  # meta.ultraOk false
echo 'long c1 150' > $D/cmd  # a turn of 150 steps that goes on being written, 4 times a second; long c1 off ends it
```

### Session extras (wave 2 of playdown-mobile)

As FEATURE_MAP.md (playdown-mobile) S-D1, S-D2, S-D3, S-D6a describe them;
every field is optional for an app (absent on a Playdown without them).

Session rows (`sessions[]`):

```json
{"id":"c1","label":"Claude","title":"Fix the discount bug","status":"blocked","kind":"claude-ui","ws":"main",
 "pv":{"r":"p1","n":"Bash","v":"Run","d":"cargo test","cmd":"cargo test --lib cart"},"since":1798144000000}
{"id":"c2","label":"Claude","title":"Live stream demo","status":"working","kind":"claude-ui","ws":"main",
 "wf":{"nm":"ship-release","cur":3,"of":7,"el":3720000},"since":1798144117000}
{"id":"t4","label":"Terminal 1","title":"claude","status":"idle","ws":"win-2","agent":true,"since":1798142600000}
```

- `pv`: the first pending request, `{r, n, v?, d?, cmd?, q?, plan?}`: `r` the
  request id for `ui_allow`/`ui_deny`, `n` the tool; a Bash request has `v`,
  `d`, `cmd`; a question has `q` = `[the first question]` (`{q, h, m, o:[{l,d}]}`
  as in `ui` `pending[]`), a plan `plan: true` (the text only in `ui`).
  Only on rows that wait for an answer.
- `wf`: the running workflow: `nm` its name, `cur` the phase running now
  (1-based: "phase 3 of 7"), `of` the number of phases, `el` ms since it
  started. Only while one runs.
- `since`: ms since the epoch when the row entered its `status`.
- `agent: true`: a terminal started with the agent command.
- A chat that finished a turn says `status: "done"` until the next one
  starts (c2 does that after every streamed turn: working → done).

Workspaces: `{"ws":"main","root":".../proj","name":"proj","open":true,"sessions":3,"blocked":1,"branch":"main"}`
(`branch` absent for a folder that is not a git checkout: win-2 here).

`ui_history` request (every field optional):

```json
{"op":"ui_history","ws":"main","cwd":"/abs/folder","q":"any id","find":"text","before":1798000000,"limit":60}
```

- `ws`: that window's folder; a window Playdown does not have gets no answer
  (as for a remote folder: time out). `cwd`: any folder, also one with no
  window (wins over `ws`; refused for a device that may look only, by the
  companion and by the fake). Neither: the main window.
- `q`: echoed on the answer, so an app tells its answer from another
  phone's (answers go to every phone).
- `find`: case-insensitive, over the title, prompts and the transcript.
- `before`: only rows with `m` (seconds) below it: pass the `m` of the last
  row you have for the next page. `limit`: 1 to 200, 60 when missing.

Answer:

```json
{"ev":"ui_history","q":"any id","ws":"main","cwd":".../proj","more":true,"sessions":[
 {"id":"…","t":"Fix the discount bug","p":"find out why","m":1798133000,"sz":1994,"rid":"c1",
  "f":"The discount is applied twice on the cart page. Can you find out why?","c":142,"br":"feat/projects"}]}
```

`f` the first prompt, `c` how many messages the person wrote, `br` the git
branch (`null` when the transcript has none), `rid` the open chat on that
session or `null`, `more` whether older rows are left. `ws` is the window
of that folder, `null` for a folder with no window. Refused:
`{"ev":"ui_history","q","ws","cwd","sessions":[],"error":"this device is view-only"}`.
The fake has 75 rows in `proj` (c1's session is the second), 3 in `proj2`,
none in `proj3`, 4 in any other folder that exists, none in one that does
not.

`ui_open {ws?, title?, resume?, terminal?}`: a new chat (`title`, else "New
chat") in window `ws` (main when absent or unknown), about half a second
later; `resume` = a Claude session id: the chat already open on it is only
focused (no new row), otherwise a chat on that session opens with the
session's title; with `terminal: true` it opens in an agent terminal.
With `fork {id, k}` (`meta.fork` says it can): a chat "Fork: ..." with the
turns before that message; when the message is gone, `ui_ack` with the `cid` of
the request, `ok: false` and `why: "gone"`.
`open {ws, agent: true}`: a terminal with `agent: true` and title `claude`.
`rename {id, name}` and `close {id}` work on chats as on terminals (name
cleaned to one line of at most 80 characters; empty restores the automatic
name).

`rpc` `list_dir {path}` → `[{"name","path","is_dir","size","mtime","items"?}]`
(one level, folders first then by name in any case, `mtime` in ms, `items`
the number of entries of a folder, at most 5000). Errors as Playdown's:
`the folder must be a full path`, `no such folder`, `not a folder`, and for
a device that may look only `outside the folders open in Playdown`.

### Files and meters (waves 4 and 5 of playdown-mobile, FB-8 / FB-9)

Every `rpc` answers with Playdown's formats and error texts (its
`src-tauri/src/rpc.rs`, `lib.rs`, `git.rs`, `procs.rs`, `meter_bridge.rs`),
so what an app shows here it shows against the real one.

The first start in a folder makes `proj` (window `main`, branch `main`) a git
project: `src/list.ts` (symbols `listChats` 4, `canRead` 22, `exportCompany`
41, `filterPrivate` 58, `searchMessages` 77), `src/api.ts`, `src/export.ts`,
`src/components/` (6 files), `src/__tests__/` (3), `package.json`,
`tsconfig.json`, `bad.json` (invalid at line 3), `docs/guide.md`,
`assets/logo.png`, `assets/blob.bin` (binary), `data/big.log` (3 MB),
`node_modules/` and `dist/` (skipped by the tree and search). After the
commit `src/list.ts` and `src/api.ts` are changed (`M`), `src/search.ts` is
added to the index (`A`) and `src/privacy.ts` is new (`U`). git runs without your git settings.

Files (FB-8):

- `list_dir_tree {path}` → `{nodes, truncated}`: skips `node_modules .git
  target dist build .svelte-kit .next .cache`; above 60 000 entries
  (`FAKE_TREE_MOST`) it keeps the deepest levels that fit and says
  `truncated` (folders at the cut have `children: []`). Files have no
  `children`. `Not a directory: <path>`.
- `read_file`, `fs_read_stamped` → `{text, stamp}`: `No such file or
  directory (os error 2)`, `stream did not contain valid UTF-8` (binary).
- `fs_write_stamped {path, contents, expect}` → `{stamp}` or `{conflict}`
  (`expect: null` forces). The `edit <path> <text>` command changes a file
  on the computer, so a save with the old stamp is a conflict.
- `create_file` makes missing parent folders; `A file with that name already
  exists`. `create_dir`: `A folder with that name already exists`.
  `rename_path` refuses to overwrite: `A file or folder with that name
  already exists`. `delete_path` moves to `<folder>/.trash` (Playdown: the
  OS Trash).
- `import_file {dir, name, dataBase64}` → the final path, ` (1)` added when
  taken; `not a file name: "../x.png"` (one plain name, at most 255 bytes, no
  `/ \` or control characters), `Not a directory: <dir>`. The 16 MiB cap is
  the companion's (`request too large`).
- `read_image_data_url` → `data:image/png;base64,…`; `Image too large to
  preview (>25 MB)`.
- `search_in_files {root, query}` → `[{path, line (0-based), text (≤ 200)}]`,
  case aside, at most 500, files above 1.5 MB and binary files skipped, the
  same skip list; an empty query → `[]`.
- `git_head_content {root, path}`: the file at HEAD; `File is outside the
  workspace`, git's own text for a file not in HEAD.
- S-D6 `git_status {root}` → `{branch, files:[{path, mark, from?}],
  upstream?, ahead?, behind?, truncated?, detached?}` (marks `M` `A` `D`
  `U`), `null` outside a git work tree; `the folder must be a full path`,
  `no such folder`. S-D6 `stat {path}` → `{size, mtime (ms), dir, text}`
  (`text` as Playdown's `is_text_file`: at most 2 MB, no NUL and UTF-8 in
  the first 8 KB, so `data/big.log` is not text); `the path must be a full
  path`, `no such file or folder`.
- S-D7 `fs_watch {path, keep?}` → `{"watching": [folders, oldest first]}`;
  changes come as `fs_change {cid, root, paths}` within about 0.5 s (no
  `node_modules`/`target`, in `.git` only `HEAD`, `refs/`, `index`). Without
  `keep` the device's folders are replaced by this one; with `keep: true` it
  is added (8 per device, then `too many watched folders`; the same folder
  again restarts it). The key is the path without a trailing `/`.
  `fs_unwatch {path?}` stops that folder, or all of the device's; the device
  leaving (`client_gone`) stops all. Errors: `missing argument: path`,
  `the folder must be a full path`, `No path was found.`, `no device`, 16
  devices at most. `FAKE_BEFORE_W4=1`: one folder per device, `keep`/`path`
  ignored, the answer `null`, no `root` (an app keeps one folder then).
- A device that may look only: every write `this device is view-only`;
  reads (also `git_status`, `stat`, `fs_watch`) only inside the open
  folders, else `outside the folders open in Playdown`. Not on the list:
  `not available remotely: <cmd>`.
- `FAKE_BEFORE_W4=1`: no `git_status`, `stat`, the old watches (a Playdown
  before wave 4).

Meters (FB-9):

- `sys_sample` → `{cpu_busy, cores: 10, mem_total: 32 GiB, mem_used,
  pressure}`: a device's first reading has `cpu_busy: null`, then it drifts
  around 0.37 while memory stays 21.0 GiB to one decimal. Commands
  `meter <cpu%> <mem GiB>`, `meter auto`, `pressure normal|warn|critical|null`
  (`FAKE_PRESSURE=null` starts with null).
- `top_processes {by: cpu|mem, limit 1..50 (10)}` → `{supported, rows:[{pid,
  started, name, app, cpu, mem, own}]}`, 15 processes; a device's first
  reading has `cpu: null`. `FAKE_PROCS=unsupported` / `procs unsupported`:
  `{supported:false, rows:[]}`.
- `kill_process {pid, started, force}`: `that process cannot be ended from
  here` (Playdown itself, pid 1), `the process has already ended` (other
  `started`), `the process has already ended, or is not yours`; logged as
  `KILL {...}` and the row goes. `stuck-worker` ignores a plain stop (logged
  `KILL ignored`): only `force: true` ends it.
- `agent_providers` → Claude Code, logged in, `connected: true` (0.8 s).
- `agent_meters {ids}` → rows only for agent terminals (`t4`, new `open
  {agent:true}` ones): `{id, session_id, model, context_size: 200000,
  context_used: 136000, five_hour, seven_day, cost_usd: 0.42, updated_at}`,
  windows `{used_percentage, resets_at}` (72 % in 2h 10m, 41 % weekly).
  `limits <5h%> <7d%>`, `limits off|on`.
- S-D11 `limits` → `{claude:{five_hour, seven_day, src:"status_line", at},
  codex:{five_hour:null, seven_day:null, src:null, logged_in:false,
  installed:true, metered:false}}`; `limits off` gives claude
  `{five_hour:null, seven_day:null, src:null}`; `codex on` a logged-in,
  metered Codex with windows (`src:"quota"`).
- S-D12 `agent_login {provider: claude|codex, ws?}` (a write) → `{cmd, ws}`
  (`claude auth login` / `codex login`): a new terminal titled with the
  command in that window (default `main`), shown by the next `sessions`;
  logged `AGENT_LOGIN`. `unknown provider: <x>`, `missing argument:
  provider`. After `codex` the Codex line is logged in.
- S-D10: chat `meta.ctx` 200000, `meta.t0` (62 minutes before the start),
  `meta.in` / `meta.out` (totals).
- `FAKE_BEFORE_W5=1`: no `limits`, `agent_login`, `meta.ctx`/`t0`/`in`/`out`.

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
port.

`NAME="Office Mac" tests/fake_up.sh <folder> <port>` gives that computer its
own name (the companion's `--name`): in `/info`, in the pairing link (`n=`),
as `computerName` and in the ready line. Without it every fake started here
has this computer's host name, so two of them look the same in an app.

```sh
NAME="Office Mac" tests/fake_up.sh /tmp/pdr-fake.A 7499
NAME="Studio"     tests/fake_up.sh /tmp/pdr-fake.B 7500
```
 A phone on another device reaches the companion on the computer's LAN or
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

`fake_up.sh` also starts the companion with `HOME` set to the folder, so
`hello.home` is the folder, the fake projects read as `~/proj`, `~/proj2`,
`~/proj3`, and a folder browser that starts at home stays in the temp
folder. `FAKE_REAL_HOME=1` keeps your own `HOME`.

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
own token; on a companion with proto 4 it then checks `addrs` (in the `/pair`
answer, `hello` and `/info?dt=`, not in plain `/info`), the
`{"ev":"bye","why":"access","access":"view"}` frame after an access change,
and `POST /unpair` (204, `bye` `unpaired`, `/auth` 401, gone from
`devices.json`). It ends with `ALL PASS`.

```sh
python3 tests/ws_check.py "$(cat $D/port)" "$(cat $D/token)" "$D" --pair --sessions
```

`--chat` checks the chat fixtures of wave 3 (FB-6) and `--terminal` (proto 6)
the terminal fixtures (FB-7) with the companion's `detach` and one replay per
attach (S-C8, S-C9); see "Wave 3 checks" below.

`--sessions` (proto 5) checks wave 2: `hello.playdown`/`home`; the session
extras; `status`, `pend`, `wf`, `history` commands; `ui_allow` with a stale
and the right `req`; `ui_history` paging (60 + 15), `find`, `cwd`, an
unknown window and `history off` staying silent; `ui_open` with `title` and
`resume`; `open` with `agent`; `rename`/`close` on chats; `list_dir` for a
full and a view-only app and the companion refusing `ui_history` with `cwd`
for the view-only one (both apps are unpaired again at the end). Last it
stops the fake Playdown (`up:false`, a newcomer gets `playdown: false` and no
lists) and starts it again (`up:true`, then the lists; the new pid goes to
`<folder>/fake.pid`, so the `stop` line still works). Run it on a fake that
was just started: it expects the starting state, and changes it.

### Wave 3 checks

```sh
python3 tests/ws_check.py "$(cat $D/port)" "$(cat $D/token)" "$D" --chat --terminal
```

`--chat`: `meta.levels` has `xhigh`; `meta.bg`/`meta.wfs` point at rows in
the window; the plan row, the `err` and `off` rows and every `bg` label; costs
rise and `meta.cost` is the last; the window spans three days; `ui_pic` `n:1`
is a 1600x1200 PNG, an unknown picture and `pics off` get no answer, `steps
off` likewise; `thumbs c1`; `ui_effort` high/xhigh/auto/ultracode change
`meta` and add a divider turn, and are ignored while busy; `bg c1 off|on`;
`ui_send` with 7 files (a photo, bad mime, bad base64, a seventh) gives
`i: 1`, `ims` `""` then filled, `fl` with the three good files, `ui_pic` of
the photo; 64 001 characters → `empty`; `nack big|readonly`; with
`fake_up.sh` also a view-only app's `ui_send` answered `readonly` by the
companion (that app is unpaired again).

`--terminal`: `t1`'s replay (colours, BEL, CJK, emoji, links) reaches only
the connection that attached, and a second connection's replay only it;
`t2`'s replay is 65 536 bytes starting inside a character; `t4`'s ends with
the mode restore, has `redraw: true` and a frame follows, not twice within a
second, never with `redraw: false`; typing in `t1` echoes and `ls` runs,
`^C` is logged as `b'\x03'`, `resize` is logged with the hold; `tail t1 on`
reaches both connections in chunks cut inside a character; after `detach`
the second connection gets no more output and the fake hears nothing (the
first one still shows `t1`), after the first one's `detach` (the last) the
fake logs `cover lifted`;
`split t1`; `t4` redraws at 60x20 and logs mouse, paste and keys; `flood t2
100` keeps the ring at 64 KiB; a connection that closes lets go of the
terminals it showed (the fake logs `cover lifted` for the one it resized).

Both expect a fake that was just started (the base checks always run first
and do not get in the way). Together with `--pair --sessions` in one run they
pass too: `--sessions` starts the fake again before them.

### Waves 4 and 5 checks

```sh
python3 tests/ws_check.py "$(cat $D/port)" "$(cat $D/token)" "$D" --files --meters
```

Both pair a full and a view-only app through `fake_up.sh`'s `ctl` (and
unpair them at the end) and need a companion from this tree (S-C10: it
passes `git_status`, `stat`, `limits` and `agent_login` on). `--files`: the
fixture's marks and branch, `list_dir`, the tree's skip list, `stat`, read
errors, `edit` then a conflict and a forced save, `git_head_content`, a
picture, search, create/rename/delete/import rules, `fs_watch` (a host
change within 1 s with `root`, a plain watch replaces, `keep` adds up to 8,
`fs_unwatch` with and without `path`, `{watching}` answers), the view-only
rules. `--meters`: `sys_sample` (null first, `meter`, `pressure`),
`top_processes` (by, limit, first `cpu` null, `procs`), `kill_process`
errors and Force on `stuck-worker`, `agent_providers`, `agent_meters`,
`limits`, `codex`, `agent_login`, `meta.ctx`/`t0`. `--files` changes files
in `proj`: run it on a fresh folder.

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

`tests/pair_auto.sh` plays the person at the computer for one pairing:

```sh
tests/pair_auto.sh $D            # approve with full access (default)
tests/pair_auto.sh $D view       # approve, look only
tests/pair_auto.sh $D deny       # the app shows "declined"
tests/pair_auto.sh $D cancel     # pairing closes while the app waits: "cancelled"
tests/pair_auto.sh $D none       # no answer: after 2 minutes the app shows "timeout"
```

It opens pairing and prints `code`, `link` (the QR's `playdown://pair?…`),
`addrs` and `name`; waits for the app to ask (up to `PAIR_WAIT` seconds,
default 300) and prints `pid`, `device`, `via` and `confirm` (the digits the
app must show, as `123 456`); answers; then prints `end` (`approved`,
`denied`, `cancelled`, `timeout`, or `left` when the app pressed Cancel) and,
when approved, the new `deviceId` and `access`. It closes pairing afterwards
(except with `none`, where the window stays open until it runs out). Exit 0
when the request ended as the mode asked, else 1. For a wrong code, type any
other code in the app: it gets `invalid_or_expired` and no `request` line
appears.

### What the companion tells an app (proto 4)

These come from the real companion, so the fake setup shows them as they are:

- `addrs: [{"addr","kind"}]` in `hello`, in the `/pair` answer and in
  `/info?dt=<token>`. Locally the kinds are `lan` (and `tailscale` when this
  computer is on Tailscale); `https` appears only with `--https`, which the
  fake setup does not use.
- `{"ev":"bye","why":"revoked"}` before a removed device's connection closes,
  `{"ev":"bye","why":"access","access":"view"|"full"}` after an access change,
  `{"ev":"bye","why":"unpaired"}` after the app forgot itself.
- `POST /unpair` (`{"dt":"<token>"}`) and `{"op":"unpair"}`: the app removes
  itself; `devices.json` and the `devices` line no longer list it.

```sh
grep '"event":"devices"' $D/out.jsonl | tail -1               # the deviceId is in here
echo '{"cmd":"revoke","id":"<deviceId>"}' >> $D/ctl            # bye revoked, then 401
echo '{"cmd":"access","id":"<deviceId>","access":"view"}' >> $D/ctl   # bye access view, back in view only
```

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

```sh
echo 'status t1 blocked' > $D/cmd   # idle|working|blocked|done; a chat to be blocked gets a Bash request
echo 'pend c1 question'  > $D/cmd   # bash|question|question2|plan|clear: c1 waits for that now
echo 'wf c2 on'          > $D/cmd   # a running workflow (row field wf: phase 3 of 7); next | off
echo 'history off'       > $D/cmd   # ui_history unanswered (the app times out); history on
echo '!close win-2'      > $D/cmd   # that window was closed
```

```sh
echo 'edit proj/src/list.ts // from the host' > $D/cmd   # the file changes: the app's next save conflicts
echo 'meter 70 25'      > $D/cmd   # sys_sample: 70 % CPU, 25 GiB used; meter auto to drift again
echo 'pressure null'    > $D/cmd   # normal|warn|critical|null
echo 'procs unsupported' > $D/cmd  # top_processes {supported:false}; procs supported
echo 'limits 90 50'     > $D/cmd   # Claude 5-hour 90 %, weekly 50 %; limits off|on
echo 'codex on'         > $D/cmd   # limits: Codex logged in; codex off
```

`ui_allow`/`ui_deny` act only on the request id that is waiting (`req`;
logged as `UI ui_allow req=p1 …`); after an allow the chat works for 1.5 s
and is then `done`. `ui_interrupt` stops c2 mid-turn.

Playdown goes away and comes back (the companion tells apps
`{"ev":"playdown","up":false|true}`):

```sh
kill $(cat $D/fake.pid)                                         # Playdown closed
python3 tests/fake_bridge.py $D/b.sock >> $D/fake.log 2>&1 &    # back (fresh state)
echo $! > $D/fake.pid
```

`FAKE_BUSY=1` starts with the busy switch on.
