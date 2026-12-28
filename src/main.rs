//! playdown-remote — remote access companion for Playdown.
//!
//! Connects to Playdown's local bridge socket (see BRIDGE_PROTOCOL.md in the
//! playdown repo) and serves a mobile web terminal on your LAN/Tailscale:
//! session tabs with agent status, live output, and input — protected by a
//! per-run token (QR printed on startup).

mod bridge;
mod control;
mod devices;
mod download;
mod listing;
mod https;
mod pairing;
mod parts;
mod redact;
mod telegram;
mod proxy;
mod quiet;
mod shape;
mod tunnel;
mod web;
mod webmarks;
mod webtab;

use rand::RngCore;

fn help() -> ! {
    println!(
        "playdown-remote — phone access to your Playdown terminal sessions\n\n\
         USAGE: playdown-remote [OPTIONS]\n\n\
         OPTIONS:\n  \
         --port <PORT>           HTTP port (default: 7423)\n  \
         --socket <PATH>         Playdown bridge socket (default: ~/.playdown/bridge.sock)\n  \
         --view-only             Disable input from remote clients\n  \
         --telegram <TOKEN>      Enable the Telegram bot (or env TELEGRAM_BOT_TOKEN)\n  \
         --telegram-chat <ID>    Allowlisted chat id (or env TELEGRAM_CHAT_ID);\n                          \
         without it the bot only replies with pairing instructions\n  \
         --no-redact             Send terminal snippets to Telegram as they are\n                          \
         (by default API keys, tokens and passwords are masked)\n  \
         --https                 Also answer on https://<machine>.<tailnet>.ts.net, set up\n                          \
         through Tailscale Serve (it stays set up after exit)\n  \
         --https-off             Remove that HTTPS address from Tailscale, then exit\n  \
         --devices <PATH>        Paired devices file (default: ~/.playdown/remote-devices.json)\n  \
         --name <TEXT>           The name apps list this computer under (default: the\n                          \
         host name without its domain)\n  \
         --json                  Print a machine-readable ready line (for supervisors),\n                          \
         then one whenever the addresses, the HTTPS address, pairing\n                          \
         or the paired devices change; commands are read from stdin\n  \
         --parent-pid <PID>      Exit when that process dies (supervised mode)\n  \
         --help                  Show this help\n\n\
         Enable the bridge first: Playdown → Settings → Terminal & agents → Remote bridge."
    );
    std::process::exit(0);
}

/// Every address the web UI answers on right now, as (url, kind) with kind
/// "lan" | "tailscale".
fn addresses(port: u16, token: &str) -> Vec<(String, String)> {
    let mut urls: Vec<(String, String)> = Vec::new();
    if let Ok(ip) = local_ip_address::local_ip() {
        urls.push((format!("http://{ip}:{port}/#t={token}"), "lan".into()));
    }
    // Tailscale interfaces (100.x.y.z) get their own entry.
    for ip in tailscale_ips() {
        urls.push((format!("http://{ip}:{port}/#t={token}"), "tailscale".into()));
    }
    urls.dedup();
    urls
}

/// Where an app finds this computer, as (`ip:port`, "tailscale" | "lan").
/// Tailscale first: it works away from home too, and an app tries them in
/// this order.
pub(crate) fn app_addrs(port: u16) -> Vec<(String, &'static str)> {
    let mut addrs: Vec<(String, &'static str)> =
        tailscale_ips().into_iter().map(|ip| (format!("{ip}:{port}"), "tailscale")).collect();
    if let Ok(ip) = local_ip_address::local_ip() {
        let addr = format!("{ip}:{port}");
        if ip.is_ipv4() && !addrs.iter().any(|(known, _)| *known == addr) {
            addrs.push((addr, "lan"));
        }
    }
    addrs.truncate(6);
    addrs
}

/// The name given with `--name`, kept as `computer_name` gives it out.
static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// This computer's name, as an app lists it: the one given with `--name`, or
/// else the host name without its domain ("zicos-mac" for "zicos-mac.local").
pub(crate) fn computer_name() -> String {
    if let Some(name) = NAME.get() {
        return name.clone();
    }
    host_name()
}

/// What `--name` gives: cleaned as a device name is (one line, 40 characters
/// at most). `None` for a name with nothing left once cleaned: the host name
/// is used then.
fn given_name(raw: &str) -> Option<String> {
    let plain: String = raw.chars().filter(|c| !c.is_control()).collect();
    (!plain.trim().is_empty()).then(|| devices::clean_name(raw))
}

fn host_name() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: the buffer is ours and its length is passed along; the name is
    // cut off (and may then lack its final zero) when it does not fit.
    let ok = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0;
    let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    let full = if ok { String::from_utf8_lossy(&buf[..end]).into_owned() } else { String::new() };
    let short = devices::clean_name(full.split('.').next().unwrap_or(""));
    if short == "Device" {
        "Computer".to_string()
    } else {
        short
    }
}

/// This machine's Tailscale IPv4 addresses (100.x.y.z), if any.
pub(crate) fn tailscale_ips() -> Vec<std::net::IpAddr> {
    local_ip_address::list_afinet_netifas()
        .map(|ifaces| {
            ifaces
                .into_iter()
                .map(|(_, ip)| ip)
                .filter(|ip| ip.is_ipv4() && ip.to_string().starts_with("100."))
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn qr_art(url: &str) -> Option<String> {
    qrcode::QrCode::new(url.as_bytes()).ok().map(|code| {
        code.render::<qrcode::render::unicode::Dense1x2>()
            .quiet_zone(true)
            .build()
    })
}

fn urls_json(urls: &[(String, String)]) -> serde_json::Value {
    urls.iter()
        .map(|(u, kind)| serde_json::json!({ "url": u, "kind": kind, "qr": qr_art(u) }))
        .collect()
}

fn print_urls(urls: &[(String, String)]) {
    println!();
    for (u, kind) in urls {
        let suffix = if kind == "tailscale" { "  (tailscale)" } else { "" };
        println!("  {u}{suffix}");
    }
    // One QR per URL: the LAN address only works on the same network, the
    // Tailscale one works anywhere — scan whichever fits.
    for (u, kind) in urls {
        let label = if kind == "tailscale" { "TAILSCALE (works anywhere)" } else { "LAN (same wifi only)" };
        if let Some(art) = qr_art(u) {
            println!("\n  ▼ {label}\n{art}");
        }
    }
}

/// Set the HTTPS address up and say how it went. A failure is tried again
/// when `tailscale_up` fires: Tailscale can start after we do.
async fn keep_https(port: u16, ctl: std::sync::Arc<control::Control>, tailscale_up: std::sync::Arc<tokio::sync::Notify>) {
    loop {
        let mut state = https::ensure(port).await;
        // Tailscale has its address a moment before it says that it runs.
        for _ in 0..5 {
            if !state.tailscale_down() || tailscale_ips().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            state = https::ensure(port).await;
        }
        let failed = matches!(state, https::State::Error { .. });
        ctl.set_https(state);
        if !failed {
            return;
        }
        tailscale_up.notified().await;
        ctl.set_https(https::State::Starting);
    }
}

#[tokio::main]
async fn main() {
    let mut port: u16 = 7423;
    let mut socket: Option<String> = None;
    let mut view_only = false;
    let mut redact = true;
    let mut json_mode = false;
    let mut https_on = false;
    let mut https_off = false;
    let mut devices_path: Option<String> = None;
    let mut parent_pid: Option<u32> = None;
    let mut tg_token = std::env::var("TELEGRAM_BOT_TOKEN").ok();
    let mut tg_chat = std::env::var("TELEGRAM_CHAT_ID").ok();

    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--port" => port = args.next().and_then(|v| v.parse().ok()).unwrap_or(7423),
            "--socket" => socket = args.next(),
            "--view-only" => view_only = true,
            "--no-redact" => redact = false,
            "--json" => json_mode = true,
            "--https" => https_on = true,
            "--https-off" => https_off = true,
            "--devices" => devices_path = args.next(),
            "--name" => {
                if let Some(name) = args.next().as_deref().and_then(given_name) {
                    let _ = NAME.set(name);
                }
            }
            "--parent-pid" => parent_pid = args.next().and_then(|v| v.parse().ok()),
            "--telegram" => tg_token = args.next(),
            "--telegram-chat" => tg_chat = args.next(),
            "--help" | "-h" => help(),
            _ => {}
        }
    }

    // One job, then exit: take our HTTPS address out of Tailscale again. It
    // needs no bridge, so it also works while Playdown is closed.
    if https_off {
        use std::io::Write;
        match https::off(port).await {
            Ok(done) => {
                let _ = writeln!(std::io::stdout(), "{done}");
                std::process::exit(0);
            }
            Err(why) => {
                let _ = writeln!(std::io::stderr(), "{why}");
                std::process::exit(1);
            }
        }
    }

    // Supervised mode (Playdown spawns us): exit when the parent dies, so a
    // crashed or force-quit Playdown never leaves an orphaned server behind.
    if let Some(pid) = parent_pid {
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                let alive = std::process::Command::new("kill")
                    .args(["-0", &pid.to_string()])
                    .stderr(std::process::Stdio::null())
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false);
                if !alive {
                    // The parent dying usually breaks our stdout/stderr pipes
                    // too, and eprintln! PANICS on a failed write - which
                    // killed this task before it could exit, leaving an
                    // orphaned server behind. Write defensively, then leave.
                    use std::io::Write;
                    let _ = writeln!(std::io::stderr(), "[supervise] parent {pid} gone - exiting");
                    // A tailscale command still waiting would be left with nobody to end it.
                    https::stop_running();
                    std::process::exit(0);
                }
            }
        });
    }

    let socket_path = socket.unwrap_or_else(|| {
        let home = std::env::var("HOME").unwrap_or_default();
        format!("{home}/.playdown/bridge.sock")
    });

    if !std::path::Path::new(&socket_path).exists() {
        eprintln!(
            "Bridge socket not found at {socket_path}.\n\
             Open Playdown → Settings → Terminal & agents → Remote bridge: On."
        );
        std::process::exit(1);
    }

    let mut token_bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut token_bytes);
    let token: String = token_bytes.iter().map(|b| format!("{b:02x}")).collect();

    // Bind BEFORE printing URLs/QR — otherwise a port conflict surfaces after
    // a full page of output that looks like a successful start.
    let listener = web::bind(port).await;

    let hub = bridge::start(socket_path.clone(), view_only);

    if let Some(token) = tg_token.filter(|t| !t.is_empty()) {
        telegram::start(
            telegram::Config { token, chat_id: tg_chat.filter(|c| !c.is_empty()), view_only, redact },
            hub.clone(),
        );
    }

    // Paired devices and the controls for them. Words can be typed to us only
    // at a real terminal; a supervisor writes JSON lines instead.
    let devices_path = devices_path.map(std::path::PathBuf::from).unwrap_or_else(|| {
        std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".playdown/remote-devices.json")
    });
    let https_at_start = if https_on { https::State::Starting } else { https::State::Off };
    let typed = !json_mode && std::io::IsTerminal::is_terminal(&std::io::stdin());
    let ctl = control::Control::new(
        json_mode,
        typed,
        token.clone(),
        port,
        devices::Devices::load(devices_path),
        https_at_start.clone(),
    );

    let urls = addresses(port, &token);
    if json_mode {
        // Machine-readable handshake for supervisors (Playdown's Settings UI):
        // one JSON line on stdout, then we keep serving. Logs stay on stderr.
        let info = serde_json::json!({
            "event": "ready",
            "version": env!("CARGO_PKG_VERSION"),
            "port": port,
            // The name apps list this computer under (`--name`, or the host name).
            "name": computer_name(),
            "view_only": view_only,
            "urls": urls_json(&urls),
            // What this version can do, so a supervisor knows what to offer.
            // "pairing": the page, by code and cookie on the HTTPS address.
            // "apps": an app, by token, after a person said yes; and what a
            // device may do is kept per device.
            "features": ["https", "pairing", "apps"],
            "https": https_at_start.to_json(),
        });
        println!("{info}");
    } else {
        println!("playdown-remote v{}", env!("CARGO_PKG_VERSION"));
        println!("bridge: {socket_path}");
        if view_only {
            println!("mode:   VIEW ONLY (remote input disabled)");
        }
        print_urls(&urls);
        println!("\nOpen the URL on your phone (same LAN or Tailscale). Ctrl+C to stop.");
    }

    // Tailscale (or Wi-Fi) can come up after we start. Re-read the addresses
    // and announce changes, so the QR a supervisor shows (or this terminal)
    // never lacks the address the phone needs.
    let tailscale_up = std::sync::Arc::new(tokio::sync::Notify::new());
    {
        let token = token.clone();
        let tailscale_up = tailscale_up.clone();
        let mut known = urls;
        tokio::spawn(async move {
            let on_tailscale = |urls: &[(String, String)]| urls.iter().any(|(_, kind)| kind == "tailscale");
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                let now = addresses(port, &token);
                if now == known {
                    continue;
                }
                // Tailscale came up after us: the HTTPS address can be set up now.
                if !on_tailscale(&known) && on_tailscale(&now) {
                    tailscale_up.notify_one();
                }
                if json_mode {
                    let ev = serde_json::json!({ "event": "urls", "urls": urls_json(&now) });
                    // Not println!: it panics if the supervisor's pipe is gone.
                    use std::io::Write;
                    let _ = writeln!(std::io::stdout(), "{ev}");
                } else {
                    println!("\n  addresses changed:");
                    print_urls(&now);
                }
                known = now;
            }
        });
    }

    // After the ready line: a supervisor reads that one first.
    ctl.start();
    if https_on {
        tokio::spawn(keep_https(port, ctl.clone(), tailscale_up));
    }

    // The page's Web tab: nothing runs until a phone opens an address in it.
    let web = webtab::WebTab::new(
        std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".playdown/web-profile"),
        std::env::var_os("PLAYDOWN_REMOTE_CHROME").filter(|v| !v.is_empty()).map(std::path::PathBuf::from),
    );
    web::serve(listener, token, hub, view_only, ctl, web).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_given_name_is_cleaned_and_an_empty_one_is_no_name() {
        assert_eq!(given_name("Office Mac").as_deref(), Some("Office Mac"));
        assert_eq!(given_name("  Studio\n").as_deref(), Some("Studio"));
        assert_eq!(given_name(&"x".repeat(60)).map(|n| n.chars().count()), Some(40));
        assert_eq!(given_name("Device").as_deref(), Some("Device"));
        for nothing in ["", "   ", "\n\t"] {
            assert_eq!(given_name(nothing), None, "{nothing:?}");
        }
    }
}
