//! The companion's controls: what a supervisor (Playdown's Settings) or
//! someone at the terminal can ask for, and every line said in answer.
//!
//! A supervisor writes one JSON object per line to our stdin and reads one
//! event per line from our stdout. At a terminal the same things are typed as
//! words and answered as text.

use crate::devices::{self, DeviceInfo, Devices};
use crate::https;
use crate::pairing::{self, Check, Pairing};
use serde_json::{json, Value};
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Debug, PartialEq)]
pub enum Command {
    /// Say everything again (Settings was just opened).
    State,
    /// Open or close pairing mode.
    Pair(bool),
    Revoke(String),
    Rename { id: String, name: String },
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
        _ => None,
    }
}

/// A line typed at the terminal.
pub fn parse_typed(line: &str) -> Option<Command> {
    let mut words = line.split_whitespace();
    let command = match words.next()?.to_ascii_lowercase().as_str() {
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

fn pairing_open_event(open: &pairing::Open, base: &str) -> Value {
    let url = pair_url(base, &open.code);
    json!({
        "event": "pairing",
        "open": true,
        "code": open.code,
        "expires": open.expires,
        "qr": crate::qr_art(&url),
        "url": url,
    })
}

/// `reason`: "closed" | "expired" | "locked" | "no_https".
fn pairing_closed_event(reason: &str) -> Value {
    json!({ "event": "pairing", "open": false, "reason": reason })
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

pub struct Control {
    json: bool,
    /// Words can be typed to us.
    typed: bool,
    token: String,
    pub devices: Arc<Devices>,
    pub pairing: Pairing,
    https: Mutex<https::State>,
}

impl Control {
    pub fn new(json: bool, typed: bool, token: String, devices: Arc<Devices>, https: https::State) -> Arc<Control> {
        Arc::new(Control { json, typed, token, devices, pairing: Pairing::default(), https: Mutex::new(https) })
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

    /// The HTTPS address changed: keep it, and say so.
    pub fn set_https(&self, state: https::State) {
        *self.https.lock().unwrap() = state.clone();
        self.announce_https(&state);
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

    /// Open pairing mode and show the code. It closes by itself.
    pub fn open_pairing(self: &Arc<Self>) {
        // A code is of no use without the address it is typed at.
        let Some(base) = self.https_url() else {
            if self.json {
                self.event(pairing_closed_event("no_https"));
            } else {
                self.say("  Pairing needs the HTTPS address: start with --https (if it failed, the reason is above).");
            }
            return;
        };
        let open = self.pairing.open(devices::now());
        self.announce_open(&open, &base);
        // Say so when it runs out. The clock on the wall decides, checked in
        // short steps: a timer alone stands still while the computer sleeps.
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                let now = devices::now();
                if me.pairing.expire(open.serial, now) {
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
        // Said even when none was open: the supervisor asked, and gets its answer.
        self.pairing.close();
        self.announce_closed("closed");
    }

    fn announce_open(&self, open: &pairing::Open, base: &str) {
        if self.json {
            return self.event(pairing_open_event(open, base));
        }
        let url = pair_url(base, &open.code);
        self.say(&format!("\n  Pairing is open for {} minutes. Code: {}\n  {url}", pairing::OPEN_FOR / 60, open.code));
        if let Some(art) = crate::qr_art(&url) {
            self.say(&art);
        }
        self.say("  Type done to close it.");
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
            self.say(&format!("  {}. {}  ({})", n + 1, d.name, if d.online { "online" } else { "offline" }));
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

    pub fn run(self: &Arc<Self>, command: Command) {
        match command {
            Command::State => {
                let https = self.https.lock().unwrap().clone();
                self.event(https.to_event());
                match (self.pairing.status(devices::now()), self.https_url()) {
                    (Some(open), Some(base)) => self.event(pairing_open_event(&open, &base)),
                    _ => self.event(pairing_closed_event("closed")),
                }
                self.event(devices_event(&self.devices.snapshot(), self.devices.unsaved().as_deref()));
            }
            Command::Pair(true) => self.open_pairing(),
            Command::Pair(false) => self.close_pairing(),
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
                "  pair              let a device in: shows a code and a QR for 10 minutes\n  \
                 done              close pairing\n  \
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
        for line in ["", "revoke", "revoke 0", "revoke x", "revoke 1 2", "pair now", "ls"] {
            assert_eq!(parse_typed(line), None, "for {line:?}");
        }
    }

    #[test]
    fn events_have_the_shape_settings_reads() {
        let open = pairing::Open { code: "048213".into(), expires: 1766480600, serial: 1 };
        let ev = pairing_open_event(&open, "https://mac.tail1234.ts.net/");
        assert_eq!(ev["event"], "pairing");
        assert_eq!(ev["open"], true);
        assert_eq!(ev["code"], "048213");
        assert_eq!(ev["expires"], 1766480600u64);
        assert_eq!(ev["url"], "https://mac.tail1234.ts.net/#pair=048213");
        assert!(ev["qr"].as_str().is_some_and(|art| art.lines().count() > 10));
        assert_eq!(pairing_closed_event("locked"), json!({ "event": "pairing", "open": false, "reason": "locked" }));

        let phone = DeviceInfo { id: "9f2c41d07ab3e615".into(), name: "iPhone".into(), created: 5, seen: 9, online: true };
        assert_eq!(
            devices_event(&[phone], None),
            json!({ "event": "devices", "saved": true, "devices": [
                { "id": "9f2c41d07ab3e615", "name": "iPhone", "created": 5, "seen": 9, "online": true }
            ] })
        );
        assert_eq!(devices_event(&[], None), json!({ "event": "devices", "devices": [], "saved": true }));
        assert_eq!(
            devices_event(&[], Some("could not write the file")),
            json!({ "event": "devices", "devices": [], "saved": false, "error": "could not write the file" })
        );
    }

    #[test]
    fn no_event_line_looks_like_the_address_list() {
        let named = |name: &str| DeviceInfo { id: "9f2c41d07ab3e615".into(), name: name.into(), created: 5, seen: 9, online: false };
        for name in ["urls", "\"urls\"", "my urls", "iPhone"] {
            let event = devices_event(&[named(name)], None);
            let line = event_line(&event);
            assert!(!line.contains("\"urls\""), "{line}");
            // It still reads back as the same event.
            assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), event);
        }
        let open = pairing::Open { code: "048213".into(), expires: 1, serial: 1 };
        assert!(!event_line(&pairing_open_event(&open, "https://mac.tail1234.ts.net/")).contains("\"urls\""));
    }

    /// A control with its device list in a temporary folder of its own.
    fn control(https: https::State) -> (Arc<Control>, std::path::PathBuf) {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("playdown-remote-test-control-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let devices = Devices::load(dir.join("remote-devices.json"));
        (Control::new(true, false, "token".into(), devices, https), dir)
    }

    fn ready() -> https::State {
        https::State::Ready { url: "https://mac.tail1234.ts.net/".into() }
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
    async fn pairing_does_not_open_without_the_https_address() {
        for state in [https::State::Off, https::State::Starting, https::State::Error { error: "e".into(), hint: "h".into() }] {
            let (ctl, dir) = control(state);
            ctl.open_pairing();
            assert_eq!(ctl.pairing.status(devices::now()), None);
            let _ = std::fs::remove_dir_all(dir);
        }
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
        let _ = std::fs::remove_dir_all(dir);
    }
}
