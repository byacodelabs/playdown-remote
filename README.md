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

A paired device opens the HTTPS address and is in: no link, no QR, also after
the companion or Playdown restarts.

1. With the companion running in a terminal (`playdown-remote --https`), type
   `pair`. It shows a 6-digit code and a QR, good for 10 minutes.
2. On the phone, scan that QR, or open the HTTPS address and type the code.
3. The code works for several devices while pairing is open. Type `done` to
   close it early. Five wrong codes close it too.

`devices` lists what is paired and `revoke <number>` removes one: it is cut off
at once and its pairing is void. On the phone, **Forget** under the session
list does the same for that device. Up to 12 devices can be paired, and one
that has not come back for 400 days is forgotten.

If the list cannot be saved (a full disk, a folder that cannot be written), the
companion says so and tries again every 30 seconds. A removed device stays out
while the companion runs, but until the list is saved a restart would let it
in again.

Pairing only exists on the HTTPS address. On the plain `http://` addresses the
page takes the link of the current run, as before.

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
  computer. Links the agent marks as links (OSC 8, as Claude Code does) can
  also be tapped right in the terminal. A phone that connected over the LAN
  also gets the Tailscale address of each `localhost` link, for servers that
  listen only on `localhost` and Tailscale. A server that listens only on
  `localhost` still can't be reached from the phone. **Show output as text**
  gives selectable text for anything else.
- **Browsers**: Safari 12 (iOS 12) and newer. The xterm.js files in `assets/`
  are xterm 5.5.0, addon-fit 0.10.0 and addon-webgl 0.18.0, lowered with
  `esbuild --target=safari12 --minify` so older Safari can parse them. Safari
  12 can't report the keyboard's size, so while you type in the terminal the
  page makes room for the size those iPads and iPhones are known to have.
  With a hardware keyboard that room stays empty.
  Safari before 16 can't run the GPU renderer either: there the terminal's
  rows slide as one block, and only rows that came in are drawn.

## Claude chat on the phone

A session marked **UI** opens as a chat instead of a terminal:

- **Conversation**: your messages, Claude's replies (basic Markdown), and tool
  cards you can tap open (commands and their output, diffs, to-do lists,
  subagents nested inside their parent).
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
- **+ Claude chat** in the list starts a new chat session on the computer.
  Chat sessions run on the computer only, and are not shown in Telegram.
- **`--view-only`**: you can read the chat but not send, answer or change
  anything.

All of the text comes from a model, so the page only ever shows it as text.
Playdown builds the chat for the phone only while a phone has it open. The
details are in Playdown's `BRIDGE_PROTOCOL.md` ("Chat-UI sessions").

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
- **Pairing** needs the 6-digit code, which exists only while you opened
  pairing on the computer: 10 minutes, five tries, and only reachable from
  inside your tailnet.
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
| `{"event":"ready","version","port","view_only","urls","features","https"}` | Once, at start. `urls` as below, `features` is `["https","pairing"]`, `https` is the `https` line without `event` |
| `{"event":"urls","urls":[{"url","kind","qr"}]}` | The addresses changed. `kind` is `lan` or `tailscale`, `qr` is the QR as text |
| `{"event":"https","state"}` | The HTTPS address changed. `state` is `off`, `starting`, `ready` (with `url`) or `error` (with `error` and `hint`) |
| `{"event":"pairing","open":true,"code","expires","url","qr"}` | Pairing opened. `expires` is in Unix seconds, `url` carries the code |
| `{"event":"pairing","open":false,"reason"}` | Pairing ended or could not open. `reason` is `closed`, `expired`, `locked` (five wrong codes) or `no_https` |
| `{"event":"devices","devices":[{"id","name","created","seen","online"}],"saved"}` | The paired devices changed. Times are in Unix seconds. `saved` is `false` (with `error`) while the list could not be written to its file |

Read from stdin, one JSON object per line of at most 4096 bytes. Anything else
is ignored, and a closed stdin is fine:

| Line | Does |
|---|---|
| `{"cmd":"state"}` | Prints the `https`, `pairing` and `devices` lines again |
| `{"cmd":"pair","open":true}` | Opens pairing (`false` closes it) |
| `{"cmd":"revoke","id":"<device id>"}` | Removes a device and cuts its connections |
| `{"cmd":"rename","id":"<device id>","name":"<name>"}` | Renames a device |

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
