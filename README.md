# playdown-remote

Remote access companion for [Playdown](https://github.com/z-alamsyah/playdown) —
supervise your terminal sessions and the coding agents running in them from a
phone browser or Telegram. It **remotes the terminal, not the harness** — so it
works with any coding agent (Claude Code, Cursor CLI, aider, opencode, …) or
any plain TUI, unmodified.

- 📱 **Web terminal** — every Playdown session as a tab, with the same agent
  status at a glance (working / blocked / done), live output, full input
  (approve a Claude Code permission from your couch, or `vim` a file).
- ⚡ **Direct connection, no relay** — your phone talks straight to your
  laptop over LAN or [Tailscale](https://tailscale.com). Keystroke latency is
  your network RTT, nothing more.
- 🔒 **Token-gated** — a fresh token per run, shown as a QR code in the
  terminal. Scan → connected. No accounts, no cloud, no telemetry.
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
```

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
  12 can't report the keyboard's size, so there the page scrolls up while
  the keyboard is open instead of shrinking to fit above it.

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
- `--view-only` for read-only monitoring.

## How it works

```
phone browser ── WS (token) ──► playdown-remote ── unix socket ──► Playdown
   xterm.js                        (this binary)   BRIDGE_PROTOCOL     PTYs
```

See [`BRIDGE_PROTOCOL.md`](https://github.com/z-alamsyah/playdown/blob/main/BRIDGE_PROTOCOL.md)
for the socket contract — you can build your own companions on it.

## Install

One-liner (macOS arm64/x64, Linux x64/arm64 — Jetson included):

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
[Releases](https://github.com/z-alamsyah/playdown-remote/releases/latest), then:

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
