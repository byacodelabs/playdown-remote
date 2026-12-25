//! The companion's controls: what a supervisor (Playdown's Settings) or
//! someone at the terminal can ask for, and every line said in answer.
//!
//! A supervisor writes one JSON object per line to our stdin and reads one
//! event per line from our stdout. At a terminal the same things are typed as
//! words and answered as text.

use crate::devices::{self, Access, DeviceInfo, Devices, Kind};
use crate::https;
use crate::pairing::{self, Check, Pairing};
use serde_json::{json, Value};
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::oneshot;

#[derive(Debug, PartialEq)]
pub enum Command {
    /// Say everything again (Settings was just opened).
    State,
    /// Open or close pairing mode.
    Pair(bool),
    Revoke(String),
    Rename { id: String, name: String },
    /// What a device may do from now on.
    Access { id: String, access: Access },
    /// The answer to an app that asks to be let in. `pid` says which request;
    /// at a terminal there is none to type, and it is the one that waits.
    Decide { pid: Option<u64>, approve: bool, access: Access },
    // Typed at a terminal only:
    List,
    RevokeNth(usize),
    Help,
}

/// A line a supervisor wrote. Anything that is not a known command is ignored.
pub fn parse_json(line: &str) -> Option<Command> {
    if line.len() > 4096 {
        return None;
    }
    let v: Value = serde_json::from_str(line).ok()?;
    let id = || v["id"].as_str().filter(|i| !i.is_empty() && i.len() <= 64).map(str::to_string);
    match v["cmd"].as_str()? {
        "state" => Some(Command::State),
        "pair" => Some(Command::Pair(v["open"].as_bool()?)),
        "revoke" => Some(Command::Revoke(id()?)),
        "rename" => Some(Command::Rename { id: id()?, name: v["name"].as_str()?.to_string() }),
        "access" => Some(Command::Access { id: id()?, access: Access::chosen(v["access"].as_str()?) }),
        // Without a plain "full" a device that is let in may only look.
        "decide" => Some(Command::Decide {
            pid: Some(v["pid"].as_u64()?),
            approve: v["approve"].as_bool()?,
            access: Access::chosen(v["access"].as_str().unwrap_or("")),
        }),
        _ => None,
    }
}

/// A line typed at the terminal.
pub fn parse_typed(line: &str) -> Option<Command> {
    let mut words = line.split_whitespace();
    let command = match words.next()?.to_ascii_lowercase().as_str() {
        "approve" => {
            let access = match words.next().map(str::to_ascii_lowercase).as_deref() {
                None => Access::Full,
                Some("view") => Access::View,
                Some(_) => return None,
            };
            Command::Decide { pid: None, approve: true, access }
        }
        "deny" => Command::Decide { pid: None, approve: false, access: Access::View },
        "pair" => Command::Pair(true),
        "done" => Command::Pair(false),
        "devices" => Command::List,
        "revoke" => Command::RevokeNth(words.next()?.parse().ok().filter(|n| *n >= 1)?),
        "help" | "?" => Command::Help,
        _ => return None,
    };
    // A word too many is a typo, not a command.
    words.next().is_none().then_some(command)
}

/// The link that opens the pairing screen with the code filled in.
fn pair_url(base: &str, code: &str) -> String {
    format!("{base}#pair={code}")
}

/// `text` as one value of a link's query: everything but letters, digits and
/// `-._~` is written as `%XX`.
fn percent(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `host:port` of an HTTPS address as `https::State::Ready` has it
/// ("https://mac.tail1234.ts.net/" is "mac.tail1234.ts.net:443").
fn https_host(url: &str) -> Option<String> {
    let host = url.strip_prefix("https://")?.trim_end_matches('/');
    if host.is_empty() || host.contains('/') {
        return None;
    }
    Some(if host.contains(':') { host.to_string() } else { format!("{host}:443") })
}

/// What an app needs to find this computer and ask to be let in.
#[derive(Clone, Debug, PartialEq)]
pub struct Invite {
    /// `ip:port` and "tailscale" | "lan", the Tailscale ones first: an app
    /// tries them in this order.
    pub addrs: Vec<(String, &'static str)>,
    /// This computer's name, for the app's list of computers.
    pub name: String,
}

impl Invite {
    /// The link the QR for an app holds:
    /// `playdown://pair?c=K7Q2-9XMF&a=100.88.14.7%3A7423&a=192.168.1.20%3A7423&n=My%20Mac`.
    fn link(&self, code: &str) -> String {
        let addrs: String = self.addrs.iter().map(|(addr, _)| format!("&a={}", percent(addr))).collect();
        format!("playdown://pair?c={}{addrs}&n={}", percent(code), percent(&self.name))
    }
}

/// `base`: the HTTPS address, when there is one. The six digits and their
/// link are for the page and of no use without it, so they are left out then.
fn pairing_open_event(open: &pairing::Open, base: Option<&str>, invite: &Invite) -> Value {
    let link = invite.link(&open.app_code);
    let mut event = json!({
        "event": "pairing",
        "open": true,
        "expires": open.expires,
        "app": {
            "code": open.app_code,
            "qr": crate::qr_art(&link),
            "link": link,
            "addrs": invite.addrs.iter().map(|(addr, kind)| json!({ "addr": addr, "kind": kind })).collect::<Vec<_>>(),
            "name": invite.name,
        },
    });
    if let Some(base) = base {
        let url = pair_url(base, &open.code);
        event["code"] = json!(open.code);
        event["qr"] = json!(crate::qr_art(&url));
        event["url"] = json!(url);
    }
    event
}

/// `reason`: "closed" | "expired" | "locked".
fn pairing_closed_event(reason: &str) -> Value {
    json!({ "event": "pairing", "open": false, "reason": reason })
}

/// How a request of an app ended: "approved" | "denied" | "timeout" |
/// "cancelled" (the window closed) | "left" (the app stopped waiting) |
/// "full" (no room in the list).
fn request_end_event(pid: u64, end: &str) -> Value {
    json!({ "event": "request", "pid": pid, "end": end })
}

/// `123456` as it is read out: `123 456`.
fn spaced(digits: &str) -> String {
    if digits.len() == 6 {
        format!("{} {}", &digits[..3], &digits[3..])
    } else {
        digits.to_string()
    }
}

/// `unsaved`: why the list is not in the file, when it is not. A supervisor
/// should show that: until it is saved, a restart undoes what was done.
fn devices_event(list: &[DeviceInfo], unsaved: Option<&str>) -> Value {
    let mut event = json!({
        "event": "devices",
        "devices": list.iter().map(DeviceInfo::to_json).collect::<Vec<_>>(),
        "saved": unsaved.is_none(),
    });
    if let Some(why) = unsaved {
        event["error"] = json!(why);
    }
    event
}

/// How often the device file is looked at while a device is connected or a
/// write is waiting to be tried again.
const LOOK_EVERY: Duration = Duration::from_secs(3);

/// An event as the line a supervisor reads. A Playdown from before this
/// feature takes every line with `"urls"` in it for the list of addresses,
/// and a device may be named just that: the word is written with an escape,
/// which reads back as the same text.
fn event_line(event: &Value) -> String {
    event.to_string().replace("\"urls\"", "\"\\u0075rls\"")
}

fn unsaved_warning(why: &str) -> String {
    format!(
        "  The device list is not saved: {why}.\n  \
         Until it is, a restart brings back the list as the file has it: a device removed now would be let in again."
    )
}

/// How trying a code went.
#[derive(Debug, PartialEq)]
pub enum Paired {
    Ok { device: DeviceInfo, cookie: String },
    Wrong { left: u32 },
    Closed,
    Full,
}

/// What the person on the computer said to an app that asked to be let in.
#[derive(Debug, PartialEq)]
pub enum Decision {
    Approve(Access),
    Deny,
    /// Nobody said anything: the pairing window closed first.
    Cancelled,
}

/// What an app that asks to be let in is told at once.
pub enum Asked {
    /// Not the code, or no window is open. One answer for both.
    Refused,
    /// Another app is waiting for its answer.
    Busy,
    /// No room in the list.
    Full,
    /// A person is being asked. `answer` resolves when they have decided.
    Wait { pid: u64, answer: oneshot::Receiver<Decision> },
}

/// An app that waits for a person's answer.
struct Pending {
    pid: u64,
    /// How it was announced, to say it again when a supervisor asks.
    event: Value,
    /// Taken when the answer is given. The request itself stays until its
    /// app has been told.
    answer: Option<oneshot::Sender<Decision>>,
}

pub struct Control {
    json: bool,
    /// Words can be typed to us.
    typed: bool,
    token: String,
    /// The port we answer on, for the addresses an app is given.
    port: u16,
    pub devices: Arc<Devices>,
    pub pairing: Pairing,
    https: Mutex<https::State>,
    request: Mutex<Option<Pending>>,
    next_pid: AtomicU64,
}

impl Control {
    pub fn new(
        json: bool,
        typed: bool,
        token: String,
        port: u16,
        devices: Arc<Devices>,
        https: https::State,
    ) -> Arc<Control> {
        Arc::new(Control {
            json,
            typed,
            token,
            port,
            devices,
            pairing: Pairing::default(),
            https: Mutex::new(https),
            request: Mutex::new(None),
            next_pid: AtomicU64::new(0),
        })
    }

    fn invite(&self) -> Invite {
        Invite { addrs: crate::app_addrs(self.port), name: crate::computer_name() }
    }

    /// Not println!: it panics when the pipe to a supervisor is gone.
    fn say(&self, text: &str) {
        let _ = writeln!(std::io::stdout(), "{text}");
    }

    fn event(&self, event: Value) {
        self.say(&event_line(&event));
    }

    fn https_url(&self) -> Option<String> {
        match &*self.https.lock().unwrap() {
            https::State::Ready { url } => Some(url.clone()),
            _ => None,
        }
    }

    /// Where a paired app finds this computer right now, as
    /// `[{"addr","kind"}]`: the addresses of the pairing link (`ip:port`,
    /// kind `tailscale` or `lan`, Tailscale first), then the HTTPS address
    /// while it is up (`host:port`, kind `https`: reached with `https://` and
    /// `wss://`). Six at most. An app keeps these over the ones it was paired
    /// with, which go stale when the network hands out a new address.
    pub fn reach(&self) -> Value {
        let mut addrs: Vec<(String, &str)> = crate::app_addrs(self.port);
        if let Some(host) = self.https_url().as_deref().and_then(https_host) {
            if addrs.len() == 6 {
                addrs.pop();
            }
            addrs.push((host, "https"));
        }
        addrs.into_iter().map(|(addr, kind)| json!({ "addr": addr, "kind": kind })).collect()
    }

    /// An app removed itself ("Forget" on the phone).
    pub fn unpaired(&self, device: &DeviceInfo) {
        if self.devices.unpair(&device.id).is_some() && !self.json {
            self.say(&format!("  {} forgot this computer and was removed.", device.name));
        }
    }

    /// The HTTPS address changed: keep it, and say so.
    pub fn set_https(&self, state: https::State) {
        *self.https.lock().unwrap() = state.clone();
        self.announce_https(&state);
        // An open window now has a link for the page, or lost it.
        if self.json {
            if let Some(open) = self.pairing.status(devices::now()) {
                self.event(pairing_open_event(&open, self.https_url().as_deref(), &self.invite()));
            }
        }
    }

    fn announce_https(&self, state: &https::State) {
        if self.json {
            return self.event(state.to_event());
        }
        match state {
            https::State::Ready { url } => {
                let link = format!("{url}#t={}", self.token);
                self.say(&format!("\n  {link}  (tailscale https)"));
                if let Some(art) = crate::qr_art(&link) {
                    self.say(&format!("\n  ▼ TAILSCALE HTTPS (works anywhere)\n{art}"));
                }
                self.say(
                    "  The very first time this address is opened it can take up to a minute:\n  \
                     Tailscale gets its certificate then.",
                );
                if self.typed {
                    self.say("\n  Type pair to let a phone in for good, without a link each time. help lists the rest.");
                }
            }
            https::State::Error { error, hint } => self.say(&format!("\n  HTTPS address: {error}\n  {hint}")),
            https::State::Off | https::State::Starting => {}
        }
    }

    /// Open pairing mode and show the codes. It closes by itself.
    pub fn open_pairing(self: &Arc<Self>) {
        // An app that was asking belonged to the window this one replaces.
        self.cancel_request();
        let open = self.pairing.open(devices::now());
        self.announce_open(&open);
        // Say so when it runs out. The clock on the wall decides, checked in
        // short steps: a timer alone stands still while the computer sleeps.
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                let now = devices::now();
                if me.pairing.expire(open.serial, now) {
                    me.cancel_request();
                    return me.announce_closed("expired");
                }
                if me.pairing.is_over(open.serial) {
                    return; // closed or replaced: whoever did that said so
                }
                tokio::time::sleep(Duration::from_secs(open.expires.saturating_sub(now).clamp(1, 15))).await;
            }
        });
    }

    pub fn close_pairing(&self) {
        self.cancel_request();
        // Said even when none was open: the supervisor asked, and gets its answer.
        self.pairing.close();
        self.announce_closed("closed");
    }

    fn announce_open(&self, open: &pairing::Open) {
        let (base, invite) = (self.https_url(), self.invite());
        if self.json {
            return self.event(pairing_open_event(open, base.as_deref(), &invite));
        }
        self.say(&format!("\n  Pairing is open for {} minutes.", pairing::OPEN_FOR / 60));
        match base {
            Some(base) => {
                let url = pair_url(&base, &open.code);
                self.say(&format!("\n  ▼ IN A BROWSER  code {}\n  {url}", open.code));
                if let Some(art) = crate::qr_art(&url) {
                    self.say(&art);
                }
            }
            None => self.say("\n  In a browser: needs the HTTPS address (start with --https)."),
        }
        let addrs: Vec<&str> = invite.addrs.iter().map(|(addr, _)| addr.as_str()).collect();
        self.say(&format!("\n  ▼ IN THE PLAYDOWN APP  code {}  at {}", open.app_code, addrs.join(" or ")));
        if let Some(art) = crate::qr_art(&invite.link(&open.app_code)) {
            self.say(&art);
        }
        self.say("  An app is let in only after you say so here. Type done to close pairing.");
    }

    fn announce_closed(&self, reason: &str) {
        if self.json {
            return self.event(pairing_closed_event(reason));
        }
        self.say(match reason {
            "expired" => "  Pairing ran out.",
            "locked" => "  Pairing closed: too many wrong codes.",
            _ => "  Pairing closed.",
        });
    }

    fn announce_devices(&self) {
        let list = self.devices.snapshot();
        let unsaved = self.devices.unsaved();
        if self.json {
            return self.event(devices_event(&list, unsaved.as_deref()));
        }
        if list.is_empty() {
            self.say("  No device is paired.");
        }
        for (n, d) in list.iter().enumerate() {
            let mut facts = vec![if d.kind == Kind::App { "app" } else { "browser" }];
            if d.access == Access::View {
                facts.push("may look only");
            }
            facts.push(if d.online { "online" } else { "offline" });
            self.say(&format!("  {}. {}  ({})", n + 1, d.name, facts.join(", ")));
        }
        if let Some(why) = unsaved {
            self.say(&unsaved_warning(&why));
        }
    }

    /// A device typed a code.
    pub fn pair(&self, code: &str, name: &str) -> Paired {
        match self.pairing.check(code, devices::now()) {
            Check::Closed => Paired::Closed,
            Check::Wrong { left } => {
                if left == 0 {
                    self.cancel_request();
                    self.announce_closed("locked");
                }
                Paired::Wrong { left }
            }
            Check::Ok => match self.devices.add(name) {
                Ok((device, cookie)) => {
                    if !self.json {
                        self.say(&format!("  Paired: {}", device.name));
                    }
                    Paired::Ok { device, cookie }
                }
                Err(devices::Full) => Paired::Full,
            },
        }
    }

    /// An app asks to be let in, with the code it read from the QR. `nonce`:
    /// a number it picked, so that its digits to compare are its own. `via`:
    /// how it reached us ("https" | "tailscale" | "lan").
    pub fn ask(&self, code: &str, name: &str, platform: &str, nonce: &str, via: &str) -> Asked {
        let now = devices::now();
        let open = match self.pairing.check_app(code, now) {
            Check::Ok => self.pairing.status(now),
            Check::Wrong { left } => {
                if left == 0 {
                    self.cancel_request();
                    self.announce_closed("locked");
                }
                None
            }
            Check::Closed => None,
        };
        let Some(open) = open else { return Asked::Refused };
        // Before anyone is asked: a yes that cannot be kept is worse than a no.
        if self.devices.snapshot().len() >= devices::MAX_DEVICES {
            return Asked::Full;
        }
        let mut slot = self.request.lock().unwrap();
        if slot.is_some() {
            return Asked::Busy;
        }
        let pid = self.next_pid.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, answer) = oneshot::channel();
        let (name, platform) = (devices::clean_name(name), devices::clean_platform(platform));
        let confirm = pairing::confirm_code(&open.app_code, nonce);
        let encrypted = via != "lan";
        let event = json!({
            "event": "request",
            "pid": pid,
            "name": name,
            "platform": platform,
            "via": via,
            "encrypted": encrypted,
            "confirm": confirm,
        });
        *slot = Some(Pending { pid, event: event.clone(), answer: Some(tx) });
        drop(slot);
        if self.json {
            self.event(event);
        } else {
            let on = if platform.is_empty() { String::new() } else { format!(" ({platform})") };
            let how = match via {
                "lan" => "over Wi-Fi, which is not encrypted: anyone on this network can read what it sends",
                _ => "over Tailscale",
            };
            self.say(&format!(
                "\n  \"{name}\"{on} asks to be let in, {how}.\n  \
                 If it shows {}, type approve (or approve view, to let it look only). Otherwise type deny.",
                spaced(&confirm)
            ));
        }
        Asked::Wait { pid, answer }
    }

    /// The person's answer to the app that is asking.
    fn decide(&self, pid: Option<u64>, approve: bool, access: Access) {
        let mut slot = self.request.lock().unwrap();
        let waiting = slot.as_mut().filter(|p| pid.is_none_or(|n| n == p.pid)).and_then(|p| p.answer.take());
        drop(slot);
        match waiting {
            Some(answer) => {
                let _ = answer.send(if approve { Decision::Approve(access) } else { Decision::Deny });
            }
            None if !self.json => self.say("  No app is asking to be let in."),
            None => {}
        }
    }

    /// The window an app was asking in is gone: it gets its answer now.
    fn cancel_request(&self) {
        let waiting = self.request.lock().unwrap().as_mut().and_then(|p| p.answer.take());
        if let Some(answer) = waiting {
            let _ = answer.send(Decision::Cancelled);
        }
    }

    /// The app of request `pid` has its answer, or stopped waiting for one.
    /// `end` as in the `request` event.
    pub fn finish(&self, pid: u64, end: &str) {
        let mut slot = self.request.lock().unwrap();
        if slot.as_ref().is_none_or(|p| p.pid != pid) {
            return;
        }
        *slot = None;
        drop(slot);
        if self.json {
            return self.event(request_end_event(pid, end));
        }
        match end {
            "approved" | "denied" => {}
            "left" => self.say("  The app stopped waiting."),
            "timeout" => self.say("  Nobody answered in time: the app was turned away."),
            "full" => self.say(&format!("  The list is full ({} devices): remove one first.", devices::MAX_DEVICES)),
            _ => self.say("  Pairing closed before the app had an answer."),
        }
    }

    /// Let an app in that a person approved. Returns it and its token.
    pub fn admit(&self, name: &str, platform: &str, access: Access) -> Result<(DeviceInfo, String), devices::Full> {
        let (device, token) = self.devices.add_app(name, platform, access)?;
        if !self.json {
            let only = if access == Access::View { " (may look only)" } else { "" };
            self.say(&format!("  Paired: {}{only}", device.name));
        }
        Ok((device, token))
    }

    pub fn run(self: &Arc<Self>, command: Command) {
        match command {
            Command::State => {
                let https = self.https.lock().unwrap().clone();
                self.event(https.to_event());
                match self.pairing.status(devices::now()) {
                    Some(open) => self.event(pairing_open_event(&open, self.https_url().as_deref(), &self.invite())),
                    None => self.event(pairing_closed_event("closed")),
                }
                let asking = self.request.lock().unwrap().as_ref().filter(|p| p.answer.is_some()).map(|p| p.event.clone());
                if let Some(event) = asking {
                    self.event(event);
                }
                self.event(devices_event(&self.devices.snapshot(), self.devices.unsaved().as_deref()));
            }
            Command::Pair(true) => self.open_pairing(),
            Command::Pair(false) => self.close_pairing(),
            Command::Decide { pid, approve, access } => self.decide(pid, approve, access),
            Command::Access { id, access } => {
                self.devices.set_access(&id, access);
            }
            // The list that follows is the answer: it goes out when it changes.
            Command::Revoke(id) => {
                self.devices.revoke(&id);
            }
            Command::Rename { id, name } => {
                self.devices.rename(&id, &name);
            }
            Command::List => self.announce_devices(),
            Command::RevokeNth(n) => {
                let removed = self.devices.snapshot().get(n - 1).and_then(|d| self.devices.revoke(&d.id));
                match removed {
                    Some(d) => self.say(&format!("  Removed {}.", d.name)),
                    None => self.say(&format!("  There is no device {n}. Type devices to see the list.")),
                }
            }
            Command::Help => self.say(
                "  pair              let a device in: shows the codes and QRs for 10 minutes\n  \
                 done              close pairing\n  \
                 approve           let the app in that is asking (approve view: it may look only)\n  \
                 deny              turn that app away\n  \
                 devices           list the paired devices\n  \
                 revoke <number>   remove a device (its number in the list)",
            ),
        }
    }

    /// Listen for commands, tell a supervisor when the devices change, and
    /// tell anyone when the device list cannot be saved.
    pub fn start(self: &Arc<Self>) {
        let me = self.clone();
        tokio::spawn(async move {
            let mut unsaved: Option<String> = None;
            loop {
                tokio::select! {
                    _ = me.devices.changed() => {}
                    // The file may have changed under us (a second companion),
                    // or a write that failed is due for another try.
                    _ = tokio::time::sleep(LOOK_EVERY) => {
                        me.devices.poll();
                        continue;
                    }
                }
                if me.json {
                    me.announce_devices();
                    continue;
                }
                // At a terminal the list is shown on request; only this is news.
                let now = me.devices.unsaved();
                if now != unsaved {
                    match &now {
                        Some(why) => me.say(&unsaved_warning(why)),
                        None => me.say("  The device list is saved again."),
                    }
                    unsaved = now;
                }
            }
        });
        if !self.json && !self.typed {
            return; // nobody is there to ask anything
        }
        if self.typed {
            // A job in the background (`playdown-remote &`, or Ctrl+Z and
            // `bg`) is stopped by the system the moment it reads the
            // terminal, and the server would stop answering with it. With the
            // signal ignored the read fails instead, and we just try later.
            // SAFETY: this only sets a signal to "ignore"; no handler runs.
            unsafe { libc::signal(libc::SIGTTIN, libc::SIG_IGN) };
        }
        // Reading stdin blocks, so it has a thread of its own. It ends when
        // stdin does: a supervisor that gives us no stdin costs nothing.
        let (lines_tx, mut lines) = tokio::sync::mpsc::unbounded_channel::<String>();
        std::thread::spawn(move || {
            let mut input = std::io::stdin().lines();
            loop {
                match input.next() {
                    Some(Ok(line)) => {
                        if lines_tx.send(line).is_err() {
                            break;
                        }
                    }
                    // Not ours to read right now (we are in the background):
                    // look again later, in case we are brought to the front.
                    Some(Err(_)) => std::thread::sleep(Duration::from_secs(2)),
                    None => break,
                }
            }
        });
        let me = self.clone();
        tokio::spawn(async move {
            while let Some(line) = lines.recv().await {
                let command = if me.json { parse_json(&line) } else { parse_typed(&line) };
                match command {
                    Some(command) => me.run(command),
                    None if !me.json && !line.trim().is_empty() => me.say("  Not a command. Type help."),
                    None => {}
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_supervisor_line_becomes_a_command() {
        assert_eq!(parse_json(r#"{"cmd":"state"}"#), Some(Command::State));
        assert_eq!(parse_json(r#"{"cmd":"pair","open":true}"#), Some(Command::Pair(true)));
        assert_eq!(parse_json(r#"{"cmd":"pair","open":false}"#), Some(Command::Pair(false)));
        assert_eq!(parse_json(r#"{"cmd":"revoke","id":"9f2c41d07ab3e615"}"#), Some(Command::Revoke("9f2c41d07ab3e615".into())));
        assert_eq!(
            parse_json(r#"{"cmd":"rename","id":"9f2c41d07ab3e615","name":"Work phone"}"#),
            Some(Command::Rename { id: "9f2c41d07ab3e615".into(), name: "Work phone".into() })
        );
        assert_eq!(
            parse_json(r#"{"cmd":"access","id":"9f2c41d07ab3e615","access":"view"}"#),
            Some(Command::Access { id: "9f2c41d07ab3e615".into(), access: Access::View })
        );
        assert_eq!(
            parse_json(r#"{"cmd":"decide","pid":7,"approve":true,"access":"full"}"#),
            Some(Command::Decide { pid: Some(7), approve: true, access: Access::Full })
        );
        assert_eq!(
            parse_json(r#"{"cmd":"decide","pid":7,"approve":false}"#),
            Some(Command::Decide { pid: Some(7), approve: false, access: Access::View })
        );
    }

    #[test]
    fn a_yes_without_a_plain_full_lets_a_device_look_only() {
        for line in [
            r#"{"cmd":"decide","pid":7,"approve":true}"#,
            r#"{"cmd":"decide","pid":7,"approve":true,"access":"FULL"}"#,
            r#"{"cmd":"decide","pid":7,"approve":true,"access":"admin"}"#,
            r#"{"cmd":"decide","pid":7,"approve":true,"access":true}"#,
        ] {
            assert_eq!(parse_json(line), Some(Command::Decide { pid: Some(7), approve: true, access: Access::View }), "{line}");
        }
        assert_eq!(
            parse_json(r#"{"cmd":"access","id":"9f2c41d07ab3e615","access":"everything"}"#),
            Some(Command::Access { id: "9f2c41d07ab3e615".into(), access: Access::View })
        );
    }

    #[test]
    fn anything_else_from_a_supervisor_is_ignored() {
        for line in [
            "",
            "not json",
            "[]",
            r#"{"cmd":"reboot"}"#,
            r#"{"cmd":"pair"}"#,
            r#"{"cmd":"pair","open":"yes"}"#,
            r#"{"cmd":"revoke"}"#,
            r#"{"cmd":"revoke","id":""}"#,
            r#"{"cmd":"rename","id":"9f2c41d07ab3e615"}"#,
            r#"{"cmd":"access","id":"9f2c41d07ab3e615"}"#,
            r#"{"cmd":"access","access":"full"}"#,
            r#"{"cmd":"decide","approve":true,"access":"full"}"#,
            r#"{"cmd":"decide","pid":"7","approve":true}"#,
            r#"{"cmd":"decide","pid":7}"#,
            r#"{"cmd":"list"}"#,
        ] {
            assert_eq!(parse_json(line), None, "for {line:?}");
        }
        let long = format!(r#"{{"cmd":"state","pad":"{}"}}"#, "x".repeat(5000));
        assert_eq!(parse_json(&long), None);
    }

    #[test]
    fn typed_words_become_commands() {
        assert_eq!(parse_typed("pair"), Some(Command::Pair(true)));
        assert_eq!(parse_typed("  PAIR  "), Some(Command::Pair(true)));
        assert_eq!(parse_typed("done"), Some(Command::Pair(false)));
        assert_eq!(parse_typed("devices"), Some(Command::List));
        assert_eq!(parse_typed("revoke 2"), Some(Command::RevokeNth(2)));
        assert_eq!(parse_typed("help"), Some(Command::Help));
        assert_eq!(parse_typed("approve"), Some(Command::Decide { pid: None, approve: true, access: Access::Full }));
        assert_eq!(parse_typed("Approve View"), Some(Command::Decide { pid: None, approve: true, access: Access::View }));
        assert_eq!(parse_typed("deny"), Some(Command::Decide { pid: None, approve: false, access: Access::View }));
        for line in ["", "revoke", "revoke 0", "revoke x", "revoke 1 2", "pair now", "ls", "approve all", "approve view now", "deny it"] {
            assert_eq!(parse_typed(line), None, "for {line:?}");
        }
    }

    #[test]
    fn events_have_the_shape_settings_reads() {
        let open = pairing::Open { code: "048213".into(), app_code: "K7Q2-9XMF".into(), expires: 1766480600, serial: 1 };
        let ev = pairing_open_event(&open, Some("https://mac.tail1234.ts.net/"), &invite());
        assert_eq!(ev["event"], "pairing");
        assert_eq!(ev["open"], true);
        assert_eq!(ev["code"], "048213");
        assert_eq!(ev["expires"], 1766480600u64);
        assert_eq!(ev["url"], "https://mac.tail1234.ts.net/#pair=048213");
        assert!(ev["qr"].as_str().is_some_and(|art| art.lines().count() > 10));
        // The part for an app, with the link exactly as the app reads it.
        assert_eq!(ev["app"]["code"], "K7Q2-9XMF");
        assert_eq!(ev["app"]["link"], "playdown://pair?c=K7Q2-9XMF&a=100.88.14.7%3A7423&a=192.168.1.20%3A7423&n=Zico%27s%20Mac");
        assert_eq!(
            ev["app"]["addrs"],
            json!([{ "addr": "100.88.14.7:7423", "kind": "tailscale" }, { "addr": "192.168.1.20:7423", "kind": "lan" }])
        );
        assert_eq!(ev["app"]["name"], "Zico's Mac");
        assert!(ev["app"]["qr"].as_str().is_some_and(|art| art.lines().count() > 10));
        // Without the HTTPS address the page has nowhere to type its digits:
        // they are left out, and the part for an app stays.
        let ev = pairing_open_event(&open, None, &invite());
        assert_eq!(ev["open"], true);
        for absent in ["code", "url", "qr"] {
            assert!(ev.get(absent).is_none(), "{absent}");
        }
        assert_eq!(ev["app"]["code"], "K7Q2-9XMF");
        assert_eq!(pairing_closed_event("locked"), json!({ "event": "pairing", "open": false, "reason": "locked" }));
        assert_eq!(request_end_event(7, "denied"), json!({ "event": "request", "pid": 7, "end": "denied" }));

        let phone = device("iPhone", true);
        assert_eq!(
            devices_event(&[phone], None),
            json!({ "event": "devices", "saved": true, "devices": [{
                "id": "9f2c41d07ab3e615", "name": "iPhone", "created": 5, "seen": 9, "online": true,
                "kind": "app", "access": "view", "platform": "Android 14", "via": "lan",
            }] })
        );
        assert_eq!(devices_event(&[], None), json!({ "event": "devices", "devices": [], "saved": true }));
        assert_eq!(
            devices_event(&[], Some("could not write the file")),
            json!({ "event": "devices", "devices": [], "saved": false, "error": "could not write the file" })
        );
    }

    fn invite() -> Invite {
        Invite {
            addrs: vec![("100.88.14.7:7423".into(), "tailscale"), ("192.168.1.20:7423".into(), "lan")],
            name: "Zico's Mac".into(),
        }
    }

    fn device(name: &str, online: bool) -> DeviceInfo {
        DeviceInfo {
            id: "9f2c41d07ab3e615".into(),
            name: name.into(),
            created: 5,
            seen: 9,
            online,
            kind: Kind::App,
            access: Access::View,
            platform: "Android 14".into(),
            via: "lan",
        }
    }

    #[test]
    fn a_link_for_an_app_keeps_odd_names_and_addresses_whole() {
        assert_eq!(percent("abc-XYZ_0.9~"), "abc-XYZ_0.9~");
        assert_eq!(percent("a b&c=d#e?f/g:h"), "a%20b%26c%3Dd%23e%3Ff%2Fg%3Ah");
        assert_eq!(percent("Büro"), "B%C3%BCro");
        let odd = Invite { addrs: vec![("10.0.0.2:7423".into(), "lan")], name: "R&D #1 = \"lab\"".into() };
        assert_eq!(odd.link("ABCD-2345"), "playdown://pair?c=ABCD-2345&a=10.0.0.2%3A7423&n=R%26D%20%231%20%3D%20%22lab%22");
    }

    #[test]
    fn no_event_line_looks_like_the_address_list() {
        let named = |name: &str| device(name, false);
        for name in ["urls", "\"urls\"", "my urls", "iPhone"] {
            let event = devices_event(&[named(name)], None);
            let line = event_line(&event);
            assert!(!line.contains("\"urls\""), "{line}");
            // It still reads back as the same event.
            assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), event);
        }
        let open = pairing::Open { code: "048213".into(), app_code: "K7Q2-9XMF".into(), expires: 1, serial: 1 };
        let named_urls = Invite { addrs: vec![], name: "urls".into() };
        assert!(!event_line(&pairing_open_event(&open, Some("https://mac.tail1234.ts.net/"), &named_urls)).contains("\"urls\""));
    }

    /// A control with its device list in a temporary folder of its own.
    fn control(https: https::State) -> (Arc<Control>, std::path::PathBuf) {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("playdown-remote-test-control-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let devices = Devices::load(dir.join("remote-devices.json"));
        (Control::new(true, false, "token".into(), 7423, devices, https), dir)
    }

    fn ready() -> https::State {
        https::State::Ready { url: "https://mac.tail1234.ts.net/".into() }
    }

    #[test]
    fn the_https_address_is_given_to_an_app_as_host_and_port() {
        assert_eq!(https_host("https://mac.tail1234.ts.net/").as_deref(), Some("mac.tail1234.ts.net:443"));
        assert_eq!(https_host("https://mac.tail1234.ts.net:8443/").as_deref(), Some("mac.tail1234.ts.net:8443"));
        assert_eq!(https_host("https://mac.tail1234.ts.net").as_deref(), Some("mac.tail1234.ts.net:443"));
        for not_one in ["http://mac.tail1234.ts.net/", "https://", "https:///", "https://a/b", ""] {
            assert_eq!(https_host(not_one), None, "{not_one}");
        }
    }

    #[test]
    fn an_app_is_told_every_address_and_the_https_one_while_it_is_up() {
        let (with, dir) = control(ready());
        let addrs = with.reach();
        let list = addrs.as_array().unwrap();
        assert!(list.len() <= 6);
        assert_eq!(list.last().unwrap(), &json!({ "addr": "mac.tail1234.ts.net:443", "kind": "https" }));
        // The others are the ones of the pairing link, in its order.
        let invite: Vec<Value> = with.invite().addrs.iter().map(|(a, k)| json!({ "addr": a, "kind": k })).collect();
        assert_eq!(list[..list.len() - 1], invite[..list.len() - 1]);
        let _ = std::fs::remove_dir_all(dir);
        let (without, dir) = control(https::State::Off);
        assert!(without.reach().as_array().unwrap().iter().all(|a| a["kind"] != "https"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn an_app_that_forgets_itself_leaves_the_list() {
        let (ctl, dir) = control(ready());
        let (device, token) = ctl.admit("Pixel 8", "Android 14", Access::View).unwrap();
        let mut removals = ctl.devices.removals();
        ctl.unpaired(&device);
        assert_eq!(removals.try_recv().ok(), Some(device.id.clone()));
        assert!(ctl.devices.snapshot().is_empty());
        assert_eq!(ctl.devices.verify(&token), None);
        assert_eq!(ctl.devices.standing(&device.id), devices::Standing::Unpaired);
        // Again: nothing more happens.
        ctl.unpaired(&device);
        assert!(removals.try_recv().is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_code_pairs_a_device_only_while_pairing_is_open() {
        let (ctl, dir) = control(ready());
        assert_eq!(ctl.pair("123456", "iPhone"), Paired::Closed);
        ctl.open_pairing();
        let code = ctl.pairing.status(devices::now()).unwrap().code;
        let Paired::Ok { device, cookie } = ctl.pair(&code, "iPhone") else { panic!("the right code was refused") };
        assert_eq!(device.name, "iPhone");
        assert_eq!(ctl.devices.verify(&cookie).map(|d| d.id), Some(device.id));
        // The same code lets a second device in (the home screen app).
        assert!(matches!(ctl.pair(&code, "iPhone app"), Paired::Ok { .. }));
        ctl.close_pairing();
        assert_eq!(ctl.pair(&code, "iPad"), Paired::Closed);
        assert_eq!(ctl.devices.snapshot().len(), 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn wrong_codes_count_down_and_then_lock() {
        let (ctl, dir) = control(ready());
        ctl.open_pairing();
        let code = ctl.pairing.status(devices::now()).unwrap().code;
        let wrong = if code == "000000" { "000001" } else { "000000" };
        for left in [4, 3, 2, 1, 0] {
            assert_eq!(ctl.pair(wrong, "x"), Paired::Wrong { left });
        }
        assert_eq!(ctl.pair(&code, "x"), Paired::Closed);
        assert!(ctl.devices.snapshot().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn pairing_opens_without_the_https_address_for_an_app() {
        for state in [https::State::Off, https::State::Starting, https::State::Error { error: "e".into(), hint: "h".into() }] {
            let (ctl, dir) = control(state);
            ctl.open_pairing();
            let open = ctl.pairing.status(devices::now()).expect("an app needs no HTTPS address");
            assert!(matches!(ctl.ask(&open.app_code, "Pixel 8", "Android 14", "0123456789abcdef", "lan"), Asked::Wait { .. }));
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// An app asks with the right code and a person answers: what the app is told.
    async fn asked_and_answered(ctl: &Arc<Control>, answer: Command) -> (u64, Decision) {
        let open = ctl.pairing.status(devices::now()).unwrap();
        let Asked::Wait { pid, answer: told } = ctl.ask(&open.app_code, "Pixel 8", "Android 14", "0123456789abcdef", "lan") else {
            panic!("the right code was refused")
        };
        let answer = match answer {
            Command::Decide { approve, access, .. } => Command::Decide { pid: Some(pid), approve, access },
            other => other,
        };
        ctl.run(answer);
        (pid, told.await.unwrap())
    }

    #[tokio::test]
    async fn an_app_is_let_in_only_after_a_person_says_yes() {
        let (ctl, dir) = control(https::State::Off);
        // No window: the same answer as a wrong code.
        assert!(matches!(ctl.ask("K7Q2-9XMF", "Pixel 8", "Android 14", "0123456789abcdef", "lan"), Asked::Refused));
        ctl.open_pairing();
        // The code alone lets nobody in.
        let (pid, said) = asked_and_answered(&ctl, Command::Decide { pid: None, approve: false, access: Access::Full }).await;
        assert_eq!(said, Decision::Deny);
        ctl.finish(pid, "denied");
        assert!(ctl.devices.snapshot().is_empty());
        // Yes, and what it may do.
        let (pid, said) = asked_and_answered(&ctl, Command::Decide { pid: None, approve: true, access: Access::View }).await;
        assert_eq!(said, Decision::Approve(Access::View));
        let (device, token) = ctl.admit("Pixel 8", "Android 14", Access::View).unwrap();
        ctl.finish(pid, "approved");
        assert_eq!((device.kind, device.access, device.platform.as_str()), (Kind::App, Access::View, "Android 14"));
        assert_eq!(ctl.devices.verify(&token).map(|d| d.id), Some(device.id));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn an_answer_for_another_request_reaches_nobody() {
        let (ctl, dir) = control(https::State::Off);
        ctl.open_pairing();
        let open = ctl.pairing.status(devices::now()).unwrap();
        let Asked::Wait { pid, answer: mut told } = ctl.ask(&open.app_code, "Pixel 8", "", "0123456789abcdef", "lan") else { panic!() };
        ctl.run(Command::Decide { pid: Some(pid + 1), approve: true, access: Access::Full });
        assert!(told.try_recv().is_err(), "a yes for another request let this one in");
        // One at a time: a second app is told to wait its turn, and uses no try.
        assert!(matches!(ctl.ask(&open.app_code, "Tablet", "", "fedcba9876543210", "lan"), Asked::Busy));
        ctl.run(Command::Decide { pid: Some(pid), approve: true, access: Access::Full });
        assert_eq!(told.await.unwrap(), Decision::Approve(Access::Full));
        // Answered, but its app has not been told yet: still not free.
        assert!(matches!(ctl.ask(&open.app_code, "Tablet", "", "fedcba9876543210", "lan"), Asked::Busy));
        ctl.finish(pid + 1, "left"); // not this request: nothing happens
        assert!(matches!(ctl.ask(&open.app_code, "Tablet", "", "fedcba9876543210", "lan"), Asked::Busy));
        ctl.finish(pid, "approved");
        assert!(matches!(ctl.ask(&open.app_code, "Tablet", "", "fedcba9876543210", "lan"), Asked::Wait { .. }));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn an_app_that_is_asking_is_turned_away_when_the_window_closes() {
        for close in ["close", "reopen", "lock"] {
            let (ctl, dir) = control(ready());
            ctl.open_pairing();
            let open = ctl.pairing.status(devices::now()).unwrap();
            let Asked::Wait { answer: told, .. } = ctl.ask(&open.app_code, "Pixel 8", "", "0123456789abcdef", "lan") else { panic!() };
            match close {
                "close" => ctl.close_pairing(),
                "reopen" => ctl.open_pairing(),
                _ => {
                    for _ in 0..pairing::TRIES {
                        ctl.pair("x", "x");
                    }
                }
            }
            assert_eq!(told.await.unwrap(), Decision::Cancelled, "{close}");
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[tokio::test]
    async fn wrong_app_codes_lock_the_window_and_a_full_list_asks_nobody() {
        let (ctl, dir) = control(https::State::Off);
        ctl.open_pairing();
        let open = ctl.pairing.status(devices::now()).unwrap();
        for _ in 0..pairing::TRIES {
            assert!(matches!(ctl.ask("AAAA-AAAA", "x", "", "0123456789abcdef", "lan"), Asked::Refused));
        }
        assert!(matches!(ctl.ask(&open.app_code, "x", "", "0123456789abcdef", "lan"), Asked::Refused));
        for n in 0..devices::MAX_DEVICES {
            ctl.devices.add(&format!("Device {n}")).unwrap();
        }
        ctl.open_pairing();
        let open = ctl.pairing.status(devices::now()).unwrap();
        assert!(matches!(ctl.ask(&open.app_code, "x", "", "0123456789abcdef", "lan"), Asked::Full));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_full_list_refuses_a_right_code_without_using_a_try() {
        let (ctl, dir) = control(ready());
        for n in 0..devices::MAX_DEVICES {
            ctl.devices.add(&format!("Device {n}")).unwrap();
        }
        ctl.open_pairing();
        let code = ctl.pairing.status(devices::now()).unwrap().code;
        assert_eq!(ctl.pair(&code, "One too many"), Paired::Full);
        let first = ctl.devices.snapshot()[0].id.clone();
        ctl.run(Command::Revoke(first));
        assert!(matches!(ctl.pair(&code, "Fits now"), Paired::Ok { .. }));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn commands_change_the_list() {
        let (ctl, dir) = control(ready());
        let (a, _) = ctl.devices.add("iPhone").unwrap();
        let (b, _) = ctl.devices.add("iPad").unwrap();
        ctl.run(Command::Rename { id: a.id.clone(), name: "Work phone".into() });
        // The number is the place in the list as `devices` prints it.
        let place_of_b = ctl.devices.snapshot().iter().position(|d| d.id == b.id).unwrap() + 1;
        ctl.run(Command::RevokeNth(place_of_b));
        ctl.run(Command::RevokeNth(7)); // no such device: nothing happens
        ctl.run(Command::Revoke("0000000000000000".into()));
        let left = ctl.devices.snapshot();
        assert_eq!(left.len(), 1);
        assert_eq!((left[0].id.as_str(), left[0].name.as_str()), (a.id.as_str(), "Work phone"));
        assert_eq!(left[0].access, Access::Full);
        ctl.run(Command::Access { id: a.id.clone(), access: Access::View });
        assert_eq!(ctl.devices.snapshot()[0].access, Access::View);
        let _ = std::fs::remove_dir_all(dir);
    }
}
