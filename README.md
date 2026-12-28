# playdown-remote

Remote access companion for [Playdown](https://github.com/z-alamsyah/playdown) —
supervise your terminal sessions and the coding agents running in them from a
phone browser or Telegram. It **remotes the terminal, not the harness** — so it
works with any coding agent (Claude Code, Cursor CLI, aider, opencode, …) or
any plain TUI, unmodified.

- 📱 **Web terminal** — every Playdown session as a tab, with the same agent
  status at a glance (working / blocked / done), live output, full input
  (approve a Claude Code permission from your couch, or `vim` a file).
- 💬 **Claude chat sessions** — a Playdown tab that runs as a chat view
  (badge **UI**) shows up on the phone as a chat too: read the conversation,
  send messages, answer permission and question cards, stop a turn, and
  change the mode, model and effort. Needs a Playdown that has Claude chat
  sessions; older versions just keep showing terminals.
- ⚡ **Direct connection, no relay** — your phone talks straight to your
  laptop over LAN or [Tailscale](https://tailscale.com). Keystroke latency is
  your network RTT, nothing more.
- 🔒 **Token-gated** — a fresh token per run, shown as a QR code in the
  terminal. Scan → connected. No accounts, no cloud, no telemetry.
- **An app on the home screen** - over Tailscale HTTPS a phone is paired once
  and the page can be kept as an app: no link to scan again, also after
  restarts.
- 🪶 **One small binary** — xterm.js is embedded; the page makes zero
  external requests.
- 🤖 **Telegram bot (optional)** — your own bot pings you when an agent
  blocks or finishes, with inline keys to answer without opening anything.

## Setup

1. In Playdown: **Settings → Terminal & agents → Remote bridge: On**
   (this exposes a same-user local socket at `~/.playdown/bridge.sock`).
2. Run the companion on the same machine:

   ```bash
   playdown-remote
   ```

3. Scan the QR (or open the printed URL) on your phone — same Wi-Fi, or any
   network if both devices are on Tailscale.

```
USAGE: playdown-remote [OPTIONS]
  --port <PORT>           HTTP port (default: 7423)
  --socket <PATH>         Playdown bridge socket (default: ~/.playdown/bridge.sock)
  --view-only             Disable input from remote clients
  --telegram <TOKEN>      Enable the Telegram bot (or env TELEGRAM_BOT_TOKEN)
  --telegram-chat <ID>    Allowlisted chat id (or env TELEGRAM_CHAT_ID)
  --no-redact             Send terminal snippets to Telegram as they are
  --https                 Also answer on https://<machine>.<tailnet>.ts.net (Tailscale Serve)
  --https-off             Remove that HTTPS address from Tailscale, then exit
  --devices <PATH>        Paired devices file (default: ~/.playdown/remote-devices.json)
  --name <TEXT>           The name apps list this computer under (default: the host name)
```

## HTTPS address through Tailscale (optional)

```bash
playdown-remote --https
```

With `--https` the companion also answers on `https://<machine>.<tailnet>.ts.net`:
one address that stays the same at home, away, and across restarts. It asks
[Tailscale Serve](https://tailscale.com/docs/features/tailscale-serve) on this
computer to pass that address on to its own port. Nothing is opened to the
internet: the address only works from devices in your tailnet.

It needs:

- Tailscale running on this computer and on the phone.
- **MagicDNS** and **HTTPS Certificates** turned on for the tailnet (DNS page of
  the Tailscale admin console, see
  [Enabling HTTPS](https://tailscale.com/docs/how-to/set-up-https-certificates)).
- On the phone: **Use Tailscale DNS settings** on (it is by default). Without
  it the phone cannot look the name up.

Good to know:

- **The machine name becomes public.** A certificate writes
  `<machine>.<tailnet>.ts.net` to the public certificate logs, for good. Only
  the name is listed, and the address still answers inside your tailnet only.
  Rename the machine in Tailscale first if its name should stay private.
- The very first time the address is opened it can take up to a minute:
  Tailscale gets the certificate then.
- The address stays set up in Tailscale after the companion exits, so it is the
  same next time. While the companion is not running it answers with an error.
  Remove it with `playdown-remote --https-off` (add `--port` if you started
  with another port).
- Port 443 is used when it is free, otherwise 8443 or 10000. A Serve setup that
  points somewhere else is never changed, and an address that Tailscale Funnel
  opens to the internet is refused.
- The address belongs to the companion's `--port`. Before changing that port,
  remove the old address (`playdown-remote --port <old port> --https-off`), or
  it stays behind and keeps one of the three ports.
- The printed `https://...#t=` link works like the others, for this run. To
  come back without a link, pair the device (next section).
- If Tailscale starts after the companion, the address is set up by itself
  once Tailscale is up.
- On Linux, Tailscale may need `sudo tailscale set --operator=$USER` once, so
  the companion can change the Serve setup without root.

### Pair a device

A paired device is in without a link and without a QR, also after the
companion or Playdown restarts. There are two kinds:

- **A browser** on a phone or tablet. It opens the HTTPS address, so it needs
  `--https`.
- **An app** that speaks the protocol under [For apps](#for-apps). It connects
  by address, over Tailscale or over Wi-Fi.

1. With the companion running in a terminal, type `pair`. For 10 minutes it
   shows a 6-digit code and a QR for a browser (only while the HTTPS address
   is up), and an 8-character code and a QR for an app.
2. **Browser:** scan the first QR, or open the HTTPS address and type the 6
   digits.
3. **App:** scan the second QR, or type the 8 characters and the address in
   the app. The terminal then says who asks, how it came in, and 6 digits. If
   the app shows the same digits, type `approve`, or `approve view` to let it
   look only. Otherwise type `deny`. One app is asked about at a time, and it
   waits up to 2 minutes for the answer.
4. The codes work for several devices while pairing is open. Type `done` to
   close it early. Five wrong codes, of either kind, close it too.

`devices` lists what is paired and `revoke <number>` removes one: it is cut off
at once and its pairing is void. On the phone, **Forget** under the session
list does the same for that browser, and the app's **Forget** for that app
(see "For apps"). Up to 12 devices can be paired, and one
that has not come back for 400 days is forgotten.

Each device is let in to do everything or to look only. Playdown sets that
under Settings; from the terminal, remove the device and pair it again.

> **An app over Wi-Fi is not encrypted.** Its key travels as plain text, so
> anyone on the same network can read it and use it until you remove the
> device. The companion says how an app came in before you approve it. Use
> Tailscale on networks you do not own.

If the list cannot be saved (a full disk, a folder that cannot be written), the
companion says so and tries again every 30 seconds. A removed device stays out
while the companion runs, but until the list is saved a restart would let it
in again.

A browser is paired on the HTTPS address only. On the plain `http://`
addresses the page takes the link of the current run, as before.

### Use it as an app

On the HTTPS address the page can be put on the home screen. It then opens
like an app: full screen, its own icon, no address to remember and no tab to
close by accident. A paired device that is still in the browser is told so
once, at the top of the session list.

- **iPhone and iPad** (Safari): tap **Share**, then **Add to Home Screen**.
  Open the app from the home screen. If it asks for a code, pair it once more:
  on iOS the app does not always share what Safari stored. Type the code in the
  app, because the QR opens Safari and not the app.
- **Android** (Chrome): press **Install app** in the tip the page shows after
  pairing, or pick **Install app** / **Add to Home screen** in the browser's
  menu. Other browsers usually have such an entry in their menu too.

What the app does:

- It always opens on the session list.
- It needs Tailscale on, also at home: the HTTPS address only exists there.
- While the computer cannot be reached (asleep, Tailscale off, Playdown
  closed) it says so and keeps trying, and comes back by itself. A computer
  that falls asleep says nothing, so an app that has heard nothing for 15
  seconds asks it; no answer twice, and the app says so.
- After the companion was updated, the app loads the new page by itself.

For that the browser keeps a copy of the page and its scripts on the phone and
uses it when the computer does not answer within 3 seconds. The computer
always comes first, and nothing else is kept. On the plain `http://` addresses
none of this exists: nothing is kept, and the page does not offer itself as an
app. Put on the home screen from there it is a bookmark that opens the
browser.

## On the phone

- **Four tabs** at the bottom, gone while a terminal, a chat or a file is
  open. **Terminals** is the list of sessions; a red dot on it says that one
  needs you. **Folders** shows the folders open in Playdown: look through them
  and read text, Markdown and pictures. Nothing can be changed there.
  **Meters** looks like Playdown's own: CPU and memory, the CPU of the last two
  minutes, the top processes (to look at, not to end), what is left of your
  Claude Code and Codex limits (connect those once in Playdown's Meters) with a
  mark for the time left, and how full the context of each Claude Code terminal
  is. It asks only while it is on screen. Folders and Meters need Playdown v0.38.0.
  **Web** opens web pages with your computer's network, see
  [The Web tab](#the-web-tab).
- **Quick actions button** (terminal view, for one-handed use): tap it to
  fan out a ring of choices around it, or hold it and slide your finger to a
  choice and let go. Up to 4 template commands such as `/lavish`, typed with
  or without Enter; voice input; show or hide the keyboard; links; and
  settings for the button's position and size. Settings stay in that browser,
  per address.
- **Voice** opens a text box for the mic key on your phone keyboard. The
  browser's own speech recognition only works over https, so on this plain
  http page it is offered only when the browser allows it.
- **Paste**: hold your finger still on the terminal for half a second and tap
  **Paste**, or tap **paste** on the key bar. Over https the clipboard goes in
  directly. On this plain http page a browser may not read the clipboard, so
  a box opens instead: hold in it, tap your phone's own Paste, and the text
  goes to the terminal at once, without Enter. In a chat session the message
  box is a normal text box, so holding in it gives the phone's Paste as usual.
- **Links**: the terminal is drawn on a canvas, so plain text URLs can't be
  tapped. Links lists the URLs in recent output as real links, re-joins URLs
  the agent wrapped across lines, and points `localhost` links at your
  computer. Each has a **Copy** button, and one that opens it in the
  [Web tab](#the-web-tab). In a chat, addresses can be tapped right
  in the text, and a link button at the bottom right lists them with **Copy**,
  those in messages before those in the output of tools; it is there only while
  the chat has links. Links the agent marks as links (OSC 8, as Claude Code does) can
  also be tapped right in the terminal. A phone that connected over the LAN
  also gets the Tailscale address of each `localhost` link, for servers that
  listen only on `localhost` and Tailscale. A server that listens only on
  `localhost` can be reached in the Web tab only. **Show output as text**
  gives selectable text for anything else.
- **Browsers**: Safari 12 (iOS 12) and newer. The xterm.js files in `assets/`
  are xterm 5.5.0, addon-fit 0.10.0 and addon-webgl 0.18.0, lowered with
  `esbuild --target=safari12 --minify` so older Safari can parse them. Safari
  12 can't report the keyboard's size, so while you type in the terminal the
  page makes room for the size those iPads and iPhones are known to have.
  With a hardware keyboard that room stays empty.
  Safari before 16 can't run the GPU renderer either: there the terminal's
  rows slide as one block, and only rows that came in are drawn.

### The Web tab

For a link that only your computer can open: a merge request behind its VPN, a
page on `localhost`. A phone's browser cannot go through another computer's
network, so the page is opened **by a browser on the computer**, without a
window. The phone shows pictures of it and sends your touches and typing back:
tap, scroll, zoom with two fingers, type, go back. Type an address in the tab,
or tap **Web tab** next to a link of a terminal or a chat: it gets a tab of its
own, or the one that has it open already.

Only this tab reaches those sites. The same link in any other tab of the phone
stays closed: the page goes to the phone over the connection of the tab, and
there is no address that could be opened elsewhere.

- **Needed on the computer**: Google Chrome, Brave, Microsoft Edge or Chromium.
  The first one found is used, or the program named in the environment variable
  `PLAYDOWN_REMOTE_CHROME`.
- **Logins**: it has a profile of its own, in `~/.playdown/web-profile`. The
  browser you use on the computer is not touched and its logins are not used,
  so log in once in the tab. **Clear logins and history** is behind the three
  dots.
- **Tabs**: behind the button with their number. A page that opens another one
  gets a tab next to it, and going back in that one closes it.
- **Bookmarks**: a new tab shows them as cards. Add the page you are on from
  the three dots (or the star, on a wide screen), or any address with **Add**.
  They are kept on the computer, in `~/.playdown/web-bookmarks.json`, so all
  your devices have the same ones, and clearing the logins leaves them alone.
- **Typing**: tap a text field of the page and type. What you type goes into
  the page at once; the keys at the top select everything, paste, erase, go to
  the next field or press Enter. A field the page chose by itself waits for a
  tap on **Type**: an iPhone or iPad opens its keyboard for nothing else.
- **Memory**: it runs on the computer, not on the phone, which only keeps the
  picture on screen. It starts with the first page you open and takes from a
  few hundred MB to about 1 GB. At most 6 pages are open at once: with more
  tabs, the ones you did not look at for longest sleep, and are loaded again
  when you go back to them (what was typed there and not sent is lost). All of
  it closes 5 minutes after you leave the tab, or at once with **Close all
  tabs**. Come back later and your tabs are there, still logged in.
- **Who may use it**: only who may do everything, not a look-only device or
  `--view-only`; and only over HTTPS or Tailscale. On the plain `http://` Wi-Fi
  address it is refused, because passwords would travel unencrypted.
- **One device at a time**: opened on a second one, the first one stops.
- **What it does not do**: download or upload files, play sound, or open
  anything but `http://` and `https://` addresses. It is a stream of pictures,
  so it takes more data than the page itself. When the connection is slow the
  pictures get coarser and fewer.

## Claude chat on the phone

A session marked **UI** opens as a chat instead of a terminal:

- **Conversation**: your messages, Claude's replies (basic Markdown), and tool
  cards you can tap open (commands and their output, diffs, to-do lists,
  subagents nested inside their parent). It opens with the newest messages;
  scroll up, or tap **Show earlier messages**, for the ones before. Of a very
  long reply the first steps are left out until you tap **Show N earlier
  steps**.
- **Needs you**: a permission card (Yes, Yes and don't ask again, or No with
  an optional reason), a question card, or a plan to approve. The session
  shows up under **NEEDS YOU** in the list, like a blocked terminal.
- **Composer**: **↑** sends, **■** stops the turn while Claude is working.
  The pills above it switch the permission mode (the red **Bypass** asks
  first) and the model, effort and Ultracode.
- **Photos and files**: the **+** button adds a photo (camera or gallery) or
  any file. Photos are shrunk on the phone and go to Claude as images; other
  files (up to 5 MB each, 6 per message) are saved in a private temp folder
  on the computer and their path is added to the message, so Claude can read
  them. In default mode Claude asks before reading a file outside the project.
- **Resume a Claude session**: the button in the list shows the past Claude
  sessions of the folder Playdown has open (search, newest first). Tap one to
  continue it as a chat, or the terminal button to resume it in a terminal.
  A session that is already open just opens.
- Pictures and files on a message show as thumbnails and chips; tap a
  picture to see it full size (a screen-sized copy is fetched when you tap).
- **Workflows**: a running workflow shows as one card: the phase it is in
  (tap for every phase), its agents with what each is doing now, and their
  latest steps. **Show all N steps** fetches the whole list of one agent.
- **Background work**: a bar above the composer shows the agents, workflows
  and commands that are running, what they do and for how long; tap it for the
  list, and a row there to jump to its card. Background tasks that end show as
  one line (`Agent "…" finished`, `Command "…" Exit code 1`).
- **Fork**: under each of your messages, opens a new chat that keeps everything
  before that message, with the message back in the text box to change and send
  again. The chat you are in stays as it is. Needs Playdown v0.41.0.
- **+ Claude chat** in the list starts a new chat session on the computer.
  Chat sessions run on the computer only, and are not shown in Telegram.
- **`--view-only`**: you can read the chat but not send, answer or change
  anything.

All of the text comes from a model, so the page only ever shows it as text.
Playdown builds the chat for the phone only while a phone has it open, and of a
reply that is being written only what changed is sent (with an older Playdown
the whole reply, several times a second). The
details are in Playdown's `BRIDGE_PROTOCOL.md` ("Chat-UI sessions"); what an
app adds to keep its own copy of a chat (chat sync v2) is under
[For apps](#for-apps). To try an app without Playdown, see
[`tests/README-fake-bridge.md`](tests/README-fake-bridge.md).

## Telegram bot (optional)

Get pinged the moment an agent needs you — no relay, long polling against
`api.telegram.org` with **your own bot**:

1. Message [@BotFather](https://t.me/BotFather) → `/newbot` → copy the token.
2. First run (pairing): `playdown-remote --telegram <token>`, then message
   your bot anything — it replies with your chat id.
3. Real run:

   ```bash
   playdown-remote --telegram <token> --telegram-chat <chat_id>
   # or: TELEGRAM_BOT_TOKEN=… TELEGRAM_CHAT_ID=… playdown-remote
   ```

You get: 🔴 *"session needs you"* alerts with the last lines of output and
inline **Enter / Esc / 1 / 2 / 3 / ^C** keys, 🟢 done notifications, plus
`/status`, `/send <n> <text>`, and `/tail <n>`. Only the allowlisted chat id
can interact — every other chat is ignored. With `--view-only` the bot only
notifies; it can't type.

**Secrets are masked before a snippet leaves your machine.** The lines the bot
sends (alerts and `/tail`) pass through a filter that hides API keys and
tokens (Anthropic, OpenAI, GitHub, GitLab, Slack, AWS, Google, SendGrid,
Hugging Face, npm, Telegram, JWTs), `Bearer`/`Basic` headers, `name=value`
pairs for names like `api_key`, `secret`, `token` and `password`, passwords
inside URLs, and PEM private keys. A key with a known prefix keeps its first 4
characters (`ghp_****`); anything else becomes `****`. Pass `--no-redact` to
send text unchanged.

This is pattern matching, not a guarantee:

- A secret with an unusual shape is not caught.
- A token that the terminal app wraps onto two lines is masked on the first
  line only.
- The phone web page is not filtered: it shows your terminal as it is, over
  your own LAN or Tailscale.

## Security model

- The bridge socket is same-user only (`0600`); this program re-exposes it
  over HTTP **guarded by a per-run random token** (128-bit, in the URL
  fragment — it never appears in server logs).
- Traffic is plain HTTP on your LAN. On networks you don't own, use
  **Tailscale** (WireGuard-encrypted, peer-to-peer) — don't port-forward this
  to the open internet.
- `--https` adds an encrypted address with a real certificate, reachable from
  your tailnet only. The token link works there too.
- **A paired device** holds a random secret in a cookie that page scripts
  cannot read and that the browser sends over HTTPS only. The computer keeps
  just its SHA-256, in `~/.playdown/remote-devices.json` (`0600`). The cookie is
  accepted only from requests that came through Tailscale Serve on this
  computer and from the companion's own page, so it is of no use on the LAN
  port or to another site open in the phone's browser.
- **Pairing a browser** needs the 6-digit code, which exists only while you
  opened pairing on the computer: 10 minutes, five tries, and only reachable
  from inside your tailnet.
- **A paired app** holds a random key of its own, of which the computer keeps
  just the SHA-256, in the same file. The key is not a cookie and a cookie is
  not a key: neither is accepted in the other's place.
- **Pairing an app** needs the 8-character code and then your yes on the
  computer. Both sides show 6 digits made from the code and a random value of
  the app; they differ when something in between changed the request. This
  does not make Wi-Fi safe: there the code, the answer and the key travel as
  plain text, so someone on the same network can read the key, and someone who
  can change the traffic can take it. Over Tailscale all of it is encrypted.
- **What a device may do** is kept per device. One that may look only gets the
  page without keys and its input is refused by the companion, not just hidden.
- **Files and meters for an app** (`rpc`): an app can ask Playdown for a fixed
  list of commands: list and read files, save them, search, meters and
  processes. An app that may look only cannot write, and reads only inside the
  folders that are open in Playdown; both the companion and Playdown check. An
  app that may do everything is not held to those folders: it can type in a terminal, which
  reaches every file anyway. So on Wi-Fi, where the key can be read by others
  on the network, pair an app to look only or not at all.
- **Files and meters for a browser**, on the link or as a paired device: only
  what its tabs show, so listing a folder, reading a file, the computer's load
  and the plan limits. It never writes, and it is always held to the folders
  open in Playdown, also when it may type in a terminal. A device that may
  look only can read everything in those folders, a `.env` file too. On plain
  `http://` over Wi-Fi the files travel unencrypted, like the terminals.
- **Files to keep** (`/file`): an app can copy a file to the phone, but only
  one it could read already. One that may look only gets files inside the
  folders open in Playdown, by where a path really leads. Removing the device,
  or changing what it may do, stops a file on its way. A list of a folder's
  files (`/files`) follows the same rule.
- **The computer's network for an app** (`/tunnel`): an app with full access
  can open connections from this computer, to its VPN and to `localhost` too,
  so a site only this computer reaches opens on the phone. It gives nothing a
  terminal does not already give. An app that may look only, a browser and the
  link of a run cannot. HTTPS stays encrypted between the phone and the site;
  `http://` sites are plain text on Wi-Fi like the rest, and encrypted over
  Tailscale. Removing the device, or changing what it may do, cuts what it has
  open.
- **The computer's network for a browser** (the Web tab): on the link or as a
  paired device with full access, over HTTPS, Tailscale or on the computer
  itself; refused on plain `http://` over Wi-Fi. No proxy is opened and no
  address is made: the browser on the computer is driven over a pipe that no
  other program can reach, never over a port, and only its pictures leave the
  computer. It opens `http://` and `https://` only, no files of the computer.
  Its logins are in `~/.playdown/web-profile`, a folder only your user can open.
  Removing the device, or changing what it may do, cuts the tab. The browser
  ends with the companion, also when that is killed.
- **A device that went silent** is let go after 45 seconds: it no longer
  counts as connected and frees the terminal it last sized.
- **The app's copy on the phone** holds the page and its scripts, the same for
  everyone: no key, no session list, no terminal output. It exists on the
  HTTPS address only.
- `--view-only` for read-only monitoring.

## Supervisor protocol

Playdown starts the companion with `--json --parent-pid <pid>` and talks to it
in JSON lines. Your own tool can do the same.

- `--json`: one JSON object per line on stdout. Logs go to stderr.
- `--parent-pid <PID>`: exit when that process is gone.

Printed on stdout:

| Line | When |
|---|---|
| `{"event":"ready","version","port","name","view_only","urls","features","https"}` | Once, at start. `name` is the name apps list this computer under (`--name`, or the host name), `urls` as below, `features` is `["https","pairing","apps"]`, `https` is the `https` line without `event` |
| `{"event":"urls","urls":[{"url","kind","qr"}]}` | The addresses changed. `kind` is `lan` or `tailscale`, `qr` is the QR as text |
| `{"event":"https","state"}` | The HTTPS address changed. `state` is `off`, `starting`, `ready` (with `url`) or `error` (with `error` and `hint`) |
| `{"event":"pairing","open":true,"expires","app":{"code","link","qr","addrs":[{"addr","kind"}],"name"}}` | Pairing opened, or the HTTPS address changed while it was open. `expires` is in Unix seconds. `app` is for an app: its code, the `playdown://pair` link and that link as a QR, the addresses it may try (`kind` is `tailscale` or `lan`) and this computer's name. While the HTTPS address is up there is also `code`, `url` and `qr` for a browser; `url` carries the code |
| `{"event":"pairing","open":false,"reason"}` | Pairing ended. `reason` is `closed`, `expired` or `locked` (five wrong codes) |
| `{"event":"request","pid","name","platform","via","encrypted","confirm"}` | An app asks to be let in. `via` is `tailscale` or `lan`, `encrypted` is `false` over Wi-Fi, `confirm` is the 6 digits the app shows too. Answer with `decide` |
| `{"event":"request","pid","end"}` | That request is over. `end` is `approved`, `denied`, `timeout` (no answer in 2 minutes), `cancelled` (pairing closed), `left` (the app stopped waiting) or `full` (12 devices are paired) |
| `{"event":"devices","devices":[{"id","name","created","seen","online","kind","access","platform","via"}],"saved"}` | The paired devices changed. Times are in Unix seconds. `kind` is `browser` or `app`, `access` is `full` or `view`, `via` is how it last came in (`https`, `tailscale`, `lan`, or empty). `saved` is `false` (with `error`) while the list could not be written to its file |

Read from stdin, one JSON object per line of at most 4096 bytes. Anything else
is ignored, and a closed stdin is fine:

| Line | Does |
|---|---|
| `{"cmd":"state"}` | Prints the `https`, `pairing` and `devices` lines again, and the `request` line of an app that is waiting |
| `{"cmd":"pair","open":true}` | Opens pairing (`false` closes it). It opens without the HTTPS address too, for an app |
| `{"cmd":"decide","pid":<pid>,"approve":true,"access":"full"}` | Answers the request with that `pid`. Without `"access":"full"` the app may look only. `"approve":false` turns it away |
| `{"cmd":"access","id":"<device id>","access":"view"}` | Sets what a device may do, `full` or `view`. Its connections are closed, so it comes back in the new mode |
| `{"cmd":"revoke","id":"<device id>"}` | Removes a device and cuts its connections |
| `{"cmd":"rename","id":"<device id>","name":"<name>"}` | Renames a device |

## For apps

What a native app needs to pair and to connect. The port is the companion's
(`7423` by default), on any of its addresses, over plain HTTP.

**`GET /info`** needs no key and tells nothing secret:

```json
{ "name": "my-mac", "proto": 12, "version": "0.12.1", "pairing": true }
```

`name` is the computer's host name without its domain, or the name given with
`--name`. `pairing` is `true` while pairing is open. `proto` is the protocol
number of the WebSocket below: 1 has terminals and Claude chats as the page
uses them, 2 adds `rpc`, `workspaces`, and terminal output only for attached
sessions, 3 adds chat sync v2 (`ui_attach` with `have`, `ui_page`, `ui_ack`;
see "Chats" below), 4 adds `addrs`, `bye` and the app's own removal
(`/unpair`, `{"op":"unpair"}`), 5 adds `playdown` and `home` in `hello`, the
`{"ev":"playdown","up"}` line, `rpc` `list_dir` and the view-only rule for
`ui_history` with `cwd`, 6 adds `{"op":"detach"}` for terminals and sends a
terminal's replay only to the connection that asked for it, all below. Every addition is optional for an
app: an older companion lacks the field, or answers `/unpair` with 404, and the
app goes on without it.

`GET /info?dt=<token>` with a paired app's token adds where to find this
computer now (`addrs`, as in `hello` below). Without a token, or with one that
is not a paired app's, the answer is the one above: the Tailscale address is
shown only to those let in.

**`POST /pair`** asks to be let in. The body is JSON of at most 4096 bytes:

```json
{ "code": "K7Q2-9XMF", "deviceName": "Pixel 8", "platform": "Android 14", "nonce": "0123456789abcdef0123456789abcdef" }
```

The code is the 8 characters, with or without the dash, in any case. The
nonce is a new random value for each request: 8 to 64 letters, digits, `-` or
`_` (32 hex digits are a good choice). The answer comes when a person on the computer decided, so wait for it up to 135
seconds on one connection, and close that connection to stop asking.

| Status | Body | Meaning |
|---|---|---|
| 200 | `{"token","access","deviceId","computerName","addrs"}` | Let in. Keep `token`: it is shown once. `access` is `full` or `view`. `addrs` (proto 4) as in `hello` below |
| 400 | `{"error":"bad_request"}` | The body is not as above |
| 403 | `{"error":"invalid_or_expired"}` | Wrong code, or pairing is not open |
| 403 | `{"error":"declined"}` | The person said no |
| 408 | `{"error":"timeout"}` | Nobody answered in 2 minutes |
| 409 | `{"error":"cancelled"}` | Pairing was closed while waiting |
| 409 | `{"error":"full"}` | 12 devices are paired: one has to be removed first |
| 429 | `{"error":"busy"}` | Another app is waiting for its answer |

While waiting, show the person 6 digits to compare with the computer: the
first 4 bytes of `SHA-256("<code>:<nonce>")` as a big-endian number, modulo
1,000,000, written with 6 digits. `<code>` is the 8 characters in upper case
without the dash. For the request above that is `302636`.

**The QR** holds a link with the code, the addresses to try in that order
(Tailscale first) and the computer's name:

```
playdown://pair?c=K7Q2-9XMF&a=100.88.14.7%3A7423&a=192.168.1.20%3A7423&n=my-mac
```

**`GET /ws?dt=<token>`** opens the WebSocket of the [bridge
protocol](https://github.com/z-alamsyah/playdown/blob/main/BRIDGE_PROTOCOL.md),
as the page uses it. Status 401 means the device was removed: pair again, do
not retry. `GET /auth?dt=<token>` asks the same without opening anything:
204 for a paired app, 401 for a removed one. The first frame is `hello`, which
carries `proto`, `version` and `view_only` for this device. When what the
device may do is changed on the computer, its connection is closed: connect
again and read `hello`.

From proto 4 on:

- **Where to find this computer.** `hello` (and the answer to `/pair`, and
  `/info?dt=`) carries `addrs`, the addresses this computer answers on now,
  in the order to try them (six at most):

  ```json
  { "ev": "hello", "tailscale": "100.88.14.7", "version": "0.7.0", "proto": 4, "view_only": false, "device": "Pixel 8",
    "addrs": [ { "addr": "100.88.14.7:7423", "kind": "tailscale" },
               { "addr": "192.168.1.20:7423", "kind": "lan" },
               { "addr": "my-mac.tail1234.ts.net:443", "kind": "https" } ] }
  ```

  `kind` `tailscale` and `lan` are plain `http://` and `ws://` (as in the
  QR); `https` is the HTTPS address (only while it is up, see
  "HTTPS address through Tailscale"), reached with `https://` and `wss://`.
  Keep these over the ones the app was paired with: a network can hand out a
  new address, and Tailscale may come up after pairing.
- **Why the connection closes.** Right before the companion closes a paired
  device's connection it says why:

  | Frame | Meaning |
  |---|---|
  | `{"ev":"bye","why":"revoked"}` | Removed on the computer. The token is of no use: pair again, do not retry |
  | `{"ev":"bye","why":"access","access":"view"}` | What the device may do changed (`view` or `full`). Connect again: the new `hello` says `view_only` |
  | `{"ev":"bye","why":"unpaired"}` | The device removed itself (below), here or on another of its connections |

  Ignore a `why` you do not know. A connection can still close without a
  `bye` (a network that drops, a companion that stops): `/auth?dt=` tells
  "removed" from "unreachable" as before.
- **Forget this computer.** An app removes itself from the computer's list,
  which frees its place and makes its token useless:
  `POST /unpair` with the body `{"dt":"<token>"}` (or `POST /unpair?dt=<token>`),
  on any address, no cookie and no origin needed. 204: removed. 401
  `{"error":"not_paired"}`: the token is not (or no longer) paired, which is
  done too. 400 `{"error":"bad_request"}`: no token. On an open connection
  `{"op":"unpair"}` does the same: answered `{"ev":"bye","why":"unpaired"}`,
  then closed. A device that may look only may do both. On a companion older
  than proto 4 (`/unpair` answers 404, the op is ignored), forget the computer
  on the phone only.

- **Stay heard.** Send something at least every 15 seconds:
  `{"op":"ping"}` is answered with `{"ev":"pong"}`, and a WebSocket ping
  frame counts too. A connection that sent nothing for 45 seconds is closed.
  No `pong` for a while means the computer is asleep or out of reach.
- **Lists.** After `hello` come the latest `sessions` and `workspaces` (one
  entry per Playdown window), and again whenever they change.
- **Terminals.** `output` and `scrollback` of a session arrive only after
  `{"op":"attach","id"}` on this connection, so attach again after
  reconnecting (proto 6: `detach` and one replay per attach, below). `{"op":"rename","id","name"}` names a tab; like typing, it is
  refused for a device that may look only.
- **Files and meters.** `{"op":"rpc","rid","cmd","args"}` runs one of
  Playdown's commands for a device (the list is in the bridge protocol, under
  "Commands for a device"). The answer is
  `{"ev":"rpc_result","rid","ok":true,"result"}` or
  `{"ev":"rpc_result","rid","ok":false,"error"}`, and it comes to this
  connection only, as do the `fs_change` lines of a folder it watches with
  `fs_watch`. A request can be 16 MiB at most. The companion sets which
  device asks and whether it may write; `cid` and `ro` in a request are
  overwritten. Errors to expect: `this device is view-only`,
  `outside the folders open in Playdown` (a look-only device, see the
  security model), `not available remotely` (not on the list),
  `Playdown is not running`.
  Passed on as reads (a device that may look only may ask): `git_status`
  `{"root"}` (git marks and branch of a folder), `stat` `{"path"}` (size,
  time and kind of a file before opening it), `limits` (the agents' 5-hour
  and weekly limits), besides `list_dir`, `fs_watch` and `fs_unwatch`. Passed
  on as a write: `agent_login` `{"provider"}` (a terminal on the computer
  runs the agent's login). Their answers are Playdown's; an older Playdown
  answers `not available remotely: <cmd>`, and an older companion
  `not available remotely`, so an app falls back on either text.
- **Chats** (chat sync v2, proto 3). The chat ops of the bridge protocol
  pass through, with these additions; the companion stores nothing:
  - `{"op":"ui_attach","id","v":2,"have":[[ix,h],…]}` goes to Playdown as
    the app sent it, rebuilt from `id` and at most 50 pairs (the highest
    `ix` if there are more; a pair that is not a number and a hash of at
    most 16 characters is left out), so Playdown answers with only the turns
    the app lacks. That holds for the first attach and for every attach
    again. Without `v:2` or `have`, or over 8 KiB, it is the old attach and
    the whole window comes back. While an older app or page watches the
    same chat, every attach is sent whole: those read each `ui` event as
    "the chat from `from` on" and would lose turns to a reply with only some.
    After a missed update (the connection fell behind) the chat is sent
    whole as well.
  - `{"op":"ui_page","id","before","n","have"}` asks for older turns. It
    only reads, so a device that may look only may ask. 8 KiB at most, and
    rebuilt like the attach: `before` must be a whole number ≥ 0 (otherwise
    nothing is sent), `n` is held to 1 … 100 (50 when missing), `have` to
    100 pairs.
  - `ui_send` may carry `cid` (the app's own id for the message: 1 to 64 of
    `A-Z a-z 0-9 . _ : -`, a UUID fits); it passes through unchanged. A
    message with any other `cid` is not sent at all, since a retry could not
    be told from it. One that cannot go is answered at once, to this
    connection only, with `{"ev":"ui_ack","id","cid","ok":false,"why"}`:
    `readonly` (a device that may look only) or `big` (over 16 MiB). Playdown
    answers the rest (`busy`, `starting`, `empty`, `gone`); treat any
    `ok:false` as "not sent".
  - Check `proto` (≥ 3) before using `ui_page`: an older companion drops it
    without an answer.
  - The `ui_page` and `ui_ack` events go to every connection, as `ui`
    events do: keep the ones for the chat you show (`id`), and ignore events
    you do not know. Older apps do.

From proto 5 on:

- **Is Playdown there?** `hello` carries `playdown` (`true` while Playdown
  runs with its bridge on) and `home` (the home folder of the person on the
  computer, without a trailing `/`; `null` when the companion cannot tell):

  ```json
  { "ev": "hello", "proto": 5, "view_only": false, "device": "Pixel 8", "addrs": [ … ],
    "playdown": true, "home": "/Users/me" }
  ```

  When the bridge goes down or comes up, every connection gets
  `{"ev":"playdown","up":false}` or `{"ev":"playdown","up":true}`. While it
  is down there are no lists: show "Playdown is closed" instead of the last
  `sessions`, which are no longer replayed to a connection that comes in
  then. After `up:true` the new `sessions` and `workspaces` follow. Without
  `playdown` in `hello` (proto 4 and older), there is no such signal: the
  last lists stay as they were.
- **A folder browser.** `rpc` `list_dir` `{"path"}` (an absolute path)
  answers one level of that folder, from Playdown:
  `[{"name","path","is_dir","size","mtime","items"?}]`, folders first, `mtime`
  in ms, `items` (folders only) the number of entries inside, left out where
  counting would make macOS ask for access (the home folder). A device that
  may look only gets `outside the folders open in Playdown` for a folder
  outside the open windows. An older Playdown answers
  `not available remotely`: offer a typed absolute path instead.
- **History of a folder with no window.** `ui_history` may name a folder
  with `cwd` (Playdown's side of this is in the bridge protocol). That reaches
  past the open windows, so for a device that may look only the companion
  answers it at once, to that connection alone, and Playdown never sees it:

  ```json
  { "ev": "ui_history", "q": "h1", "cwd": "/Users/me/code/x", "sessions": [], "error": "this device is view-only" }
  ```

  (`q` and `ws` are the request's, when it had them.) `ui_history` with `ws`,
  or with neither, only reads and passes for every device, as before.

From proto 6 on:

- **Letting go of a terminal.** `{"op":"detach","id":"t1"}` says this
  connection no longer shows that terminal: its `output` stops coming here
  at once (the next `attach` starts it again, with a replay). When no
  connection to this companion shows that terminal any more, Playdown is told
  `{"op":"detach","id":"t1"}`, so the "in use on another device" cover over it
  in Playdown's window goes (when a device sized it) and the terminal takes
  the window's size again. While another device still shows it, the cover
  stays. A connection that goes away lets go of every terminal it showed in
  the same way. No answer. A device that may look only may detach. Older
  companions ignore the op (the output keeps coming until the connection
  closes), so an app can send it to any companion. A Playdown that does not
  list `detach` in its greeting (`caps`) is never sent it: it would answer
  `unknown op` to every app.
- **One replay per attach.** The `scrollback` Playdown answers an `attach`
  with goes only to the connection whose `attach` asked for it, once.
  Another device opening the same terminal no longer replays it on this one,
  so an app can treat every `scrollback` as "reset, then write this". Live
  `output` still goes to every connection showing that terminal.
- **Redraw.** `attach` may carry `"redraw": true|false`; it goes to Playdown
  as it came. A Playdown with S-D9 then has a full-screen program draw itself
  again after the replay (by default when the terminal is on the alternate
  screen) and marks that replay `"redraw": true`; what it draws arrives as
  `output`. An older Playdown ignores the field.

  ```json
  → { "op": "attach", "id": "t1", "redraw": true }
  ← { "ev": "scrollback", "id": "t1", "data": "<base64>", "redraw": true }
  → { "op": "resize", "id": "t1", "cols": 100, "rows": 30 }
  → { "op": "detach", "id": "t1" }
  ```

From proto 7 on:

- **The computer's network.** `GET /tunnel?dt=<token>&to=<host>:<port>`, a
  WebSocket, is one TCP connection made by the computer: it looks the name up
  and connects first, and only then accepts the WebSocket. When the computer's
  network settings name a proxy (HTTP, SOCKS or a configuration file; on Linux
  `https_proxy` and the like), it goes through that, as a browser there would.
  Add `&plain=1` when the connection carries one `http://` request.

  Once it is open, binary frames are the bytes, in both directions, cut
  anywhere; text frames mean nothing. When either side closes, so does the other. An IPv6 address goes in
  brackets (`[::1]:3000`). One WebSocket for each connection; the app puts an
  HTTP proxy of its own in front to use it for a browser. When it cannot:

  | Status | Why |
  |---|---|
  | 400 | `to` is not `<host>:<port>` |
  | 401 | Not a paired app (a browser's cookie and the token of a run do not count) |
  | 403 | The device may look only, or `--view-only` |
  | 404 | The computer does not know that name (check `proto` first: an older companion has no `/tunnel`) |
  | 407 | The computer's proxy wants a password, which is not supported for system settings |
  | 502 | The other end refused, or could not be reached |
  | 503 | 96 connections are open already |
  | 504 | No answer in time |

From proto 8 on:

- **A file to keep.** `GET /file?dt=<token>&path=<full path>` answers with the
  file as it is, any kind and any size (`Content-Length` says how much). It is
  read from the disk by the companion, so Playdown need not be open. To go on
  after a break send `Range: bytes=<from>-` and `If-Range: <the ETag>`: 206
  with the rest, or 200 with the whole file when it changed since. 400 not a
  full path, or not a file; 401 not a paired app; 403 not allowed (the text
  says why); 404 no such file; 503 sixteen files are on their way already.

From proto 9 on:

- **The files of a project.** `GET /files?dt=<token>&root=<full path>` answers
  `{"files": [["src/a.rs", <size>, <written, ns>], …], "bytes": <all>,
  "skipped": <names that are not UTF-8>}`, for an app that keeps a copy and
  gets only what changed. Size and time are the two halves of the ETag of
  `/file` (there in hex). Left out: what git ignores, `.git`, `node_modules`
  and the other folders Playdown's file tree leaves out. 400 not a folder,
  or the home folder or one around it (no project, and on a Mac going through
  it brings up the system's questions about Desktop, Documents and Downloads);
  401 not a paired app; 403 not allowed; 404 no such folder; 413 more than 100,000
  files; 503 two lists are being made already.

From proto 10 on:

- **A chat in parts.** The page does this too. An app that adds `"first":<1 … 50>` to its v2
  `ui_attach` gets less of a chat, made by the companion from what Playdown
  sends, so any Playdown with chat sync v2 will do. Without `first` nothing
  changes, also for other connections that show the same chat.

  ```json
  → { "op": "ui_attach", "id": "s1", "v": 2, "first": 10, "have": [[41,"1x9f"],[42,"k2p0",120]] }
  ← { "ev": "ui", "id": "s1", "part": true, "n": 43, "win": [[33,"…"], …, [42,"…"]], "turns": [ … ], "meta": { … } }
  ```

  - The first answer has only the newest `first` turns (those `have` does not
    name with the same hash), and `win` names only turns from there on. Older
    ones are asked for with `ui_page`.
  - `cut` in a turn: it is very long, and so many of its first rows were left
    out. In `have`, a third number says how many rows the app's copy lacks.
    `{"op":"ui_page","id","before":<ix + 1>,"n":1,"have":[],"whole":true}`
    brings that turn with all of them; its answer carries `"whole":true`.
  - A page or a first answer stops at about 300 KB, always with one turn at
    least, so it can hold fewer turns than asked for.
  - After that a turn that changed comes as
    `{"ix","h","b","c"?,"p":[[path, step, value], …]}`: the steps `p` turn the
    version with hash `b` into the one with hash `h` (`c`: its `cut`). `path`
    is a list of keys and positions; the steps are 0 set, 1 append to the
    text, 2 shorten the list to so many, 3 remove the key, 4 drop so many
    from the start of the list. `mp` is the same for the last `meta`.
    `pending` and `cmds` come only when they changed. When `b` is not the
    version the app has, it leaves the change out and asks again with
    `ui_attach`.

From proto 11 on:

- **A large request in parts.** Any request of an app may be cut into pieces
  of its JSON text: `{"op":"part","k":<name>,"i":<0 …>,"n":<how many>,"d":<text>}`,
  in order. Each is answered with `{"ev":"part","k","i"}`, so the app sees how
  far it is, keeps only a few on their way, and other requests go between
  them. With the last one the request is handled as if it had come at once.
  `{"ev":"part","k","ok":false}`: a part was missing or there is too much
  (20 MB); it may start again at 0.
- **Asking less often.** `{"op":"ping","every":<seconds>}` says how often the
  app asks. The connection counts as gone after three times that (45 seconds
  at least, 15 minutes at most), so an app off screen need not keep the
  phone's radio awake. The price: a phone that vanished without a goodbye
  (no signal, battery empty) stays `online` in the list of devices, and in the
  number of viewers, for that long. With `every` 120 that is 6 minutes.

From proto 12 on:

- **Off screen.** With `"quiet":true` in `ping` the connection gets a
  `sessions` list only, and at once, when a session starts to wait
  (`blocked`), waits for another request than before (`pv.r`), stops waiting,
  or finishes (`working` → `done`); a changed
  `workspaces` list goes just before it. The app may have missed that the
  session was at work, so a list with a finished one carries
  `"was":{"<id>":"working"}`. The other lists are held. A `ping` without
  `quiet` ends it: the newest held lists follow, then the `pong`. The first
  list of a connection, and one asked for with `{"op":"sessions"}`, always
  go out.

## How it works

```
phone browser ── WS (token) ──► playdown-remote ── unix socket ──► Playdown
   xterm.js                        (this binary)   BRIDGE_PROTOCOL     PTYs
```

See [`BRIDGE_PROTOCOL.md`](https://github.com/z-alamsyah/playdown/blob/main/BRIDGE_PROTOCOL.md)
for the socket contract — you can build your own companions on it.

## Install

One-liner (macOS, Linux x64/arm64 — Jetson included). Not every release has a
binary for Intel Macs: there you get the newest one that does.

```bash
curl -fsSL https://raw.githubusercontent.com/z-alamsyah/playdown-remote/main/install.sh | sh
```

Puts the binary in `/usr/local/bin` (or `~/.local/bin` if not writable).
Then just run:

```bash
playdown-remote
```

<details>
<summary>Manual install / build from source</summary>

Download the tarball for your platform from
[Releases](https://github.com/z-alamsyah/playdown-remote/releases), then:

```bash
tar xzf playdown-remote-v*-<platform>.tar.gz
sudo mv playdown-remote /usr/local/bin/   # or anywhere on your PATH
playdown-remote
```

Or build from source:

```bash
cargo build --release   # → target/release/playdown-remote
```
</details>

## License

MIT — see [LICENSE](LICENSE). "Playdown" name & logo are trademarks of
z-alamsyah; see the main repo's NOTICE.
