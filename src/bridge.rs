//! Client for Playdown's bridge socket (BRIDGE_PROTOCOL.md, v1, with the
//! additions of chat sync v2: `ui_attach` with `have`, `ui_page`, `ui_ack`).
//!
//! One connection is shared by every web client: lines FROM Playdown fan out
//! on a broadcast channel; lines TO Playdown funnel through an mpsc queue.
//! Reconnects with backoff if Playdown restarts.
//!
//! One kind of line does not fan out: the answer to something an app asked
//! (`rpc_result`, and the `fs_change` of a folder it watches). It goes to the
//! connection that asked and to no other.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::{broadcast, mpsc, Notify};

pub struct Hub {
    /// JSON lines to forward to Playdown (input/attach/sessions requests).
    pub to_bridge: mpsc::Sender<String>,
    /// JSON lines received from Playdown (output/sessions/scrollback events).
    pub events: broadcast::Sender<String>,
    /// Last `sessions` event — replayed to newly connected web clients.
    pub last_sessions: Mutex<Option<String>>,
    /// Last `workspaces` event (one entry per Playdown window): replayed too.
    pub last_workspaces: Mutex<Option<String>>,
    /// Whether the bridge connection is currently up.
    pub connected: Mutex<bool>,
    /// Devices currently on the web UI, reported to Playdown so it can show
    /// (and drop) what is attached.
    pub viewers: AtomicU32,
    /// Which chat-UI sessions phones watch. Playdown builds updates only for
    /// those: the bridge task tells it when a session gains its first phone,
    /// loses its last one, or a phone needs the whole chat again.
    pub(crate) ui: Mutex<UiWatches>,
    /// Wakes the bridge task when `ui` changed.
    pub(crate) ui_changed: Notify,
    /// The app connections that may ask Playdown for something (`rpc`), by
    /// the id we gave each: where its answers go.
    pub(crate) askers: Mutex<HashMap<u64, mpsc::Sender<String>>>,
    /// Terminal id → the connections (any kind: page, link, app) showing it.
    /// Playdown covers a terminal a device sized ("in use on another
    /// device"); it is told `detach` (S-C8) when the last connection here
    /// that shows the terminal lets go of it, as BRIDGE_PROTOCOL.md asks.
    pub(crate) viewing: Mutex<HashMap<String, HashSet<u64>>>,
}

/// One app connection that may ask Playdown for something. Held for as long
/// as the connection lives: dropping it stops the answers and tells Playdown
/// the device left, so the folder it watched is let go.
pub struct Asker {
    hub: Arc<Hub>,
    pub cid: u64,
}

impl Drop for Asker {
    fn drop(&mut self) {
        self.hub.askers.lock().unwrap().remove(&self.cid);
        let _ = self.hub.to_bridge.try_send(serde_json::json!({ "op": "client_gone", "cid": self.cid }).to_string());
    }
}

/// Answers waiting for one app. More than this and the newest are dropped:
/// a device that does not read must not hold up the others.
const ANSWERS_WAITING: usize = 64;

/// The device an answer is for: `rpc_result` and `fs_change` carry the `cid`
/// we put on the request. `None`: a line for everyone. `Some(None)`: an
/// answer that does not say whose it is, which nobody gets.
fn for_one_device(line: &str) -> Option<Option<u64>> {
    // Inside a JSON string a quote is escaped, so a file's text or a chat
    // cannot make a line look like one of these.
    if !(line.contains("\"ev\":\"rpc_result\"") || line.contains("\"ev\":\"fs_change\"")) {
        return None;
    }
    // Playdown writes its keys in order, `cid` first: read it there without
    // taking a whole file apart. Any other shape goes the slow way.
    let first = line.strip_prefix("{\"cid\":").and_then(|rest| {
        let end = rest.find(|c: char| !c.is_ascii_digit())?;
        rest[..end].parse::<u64>().ok()
    });
    Some(first.or_else(|| serde_json::from_str::<serde_json::Value>(line).ok()?["cid"].as_u64()))
}

/// Playdown's greeting on a new bridge connection (`{"ev":"hello","app":
/// "playdown","version",..}`). It is for the companion, not the apps: passed
/// on, an app took it for the companion's own `hello` and lost `proto`,
/// `home`, `playdown` and the companion version every time Playdown started
/// again while it was connected. Same escape argument as [`for_one_device`].
fn is_playdown_greeting(line: &str) -> bool {
    line.contains("\"ev\":\"hello\"")
}

/// Whether Playdown's greeting lists `detach` in its `caps` (S-D8). An older
/// Playdown lists nothing and answers `detach` with `{"ev":"error","msg":
/// "unknown op"}`, which would go to every app: so it is never sent one.
fn greeting_has_detach(line: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(line)
        .ok()
        .and_then(|v| v["caps"].as_array().map(|caps| caps.iter().any(|c| c == "detach")))
        .unwrap_or(false)
}

/// The line that tells Playdown a device let go of terminal `id`.
pub(crate) fn detach_line(id: &str) -> String {
    serde_json::json!({ "op": "detach", "id": id }).to_string()
}

/// Is this line, on its way to Playdown, a `detach`? Only the companion
/// makes those ([`detach_line`]); an app's own `detach` is never passed on
/// as it came. Parsed only when the word is there at all.
fn is_detach(line: &str) -> bool {
    line.contains("\"detach\"")
        && serde_json::from_str::<serde_json::Value>(line).is_ok_and(|v| v["op"] == "detach")
}

/// What the phones want from Playdown's chat-UI sessions. This is the state,
/// not a queue of requests: the bridge task compares it with what Playdown was
/// told on the current connection and sends the difference, so a busy queue
/// cannot drop a request and requests cannot arrive in the wrong order.
#[derive(Default)]
pub(crate) struct UiWatches {
    /// How many phones watch each session.
    count: HashMap<String, u32>,
    /// How many of those are older phones (no `have`, chat sync v1). They
    /// read every `ui` line as "replace from `from` on", so a reply that holds
    /// only what another phone lacks would cut their chat short.
    plain: HashMap<String, u32>,
    /// Sessions a phone needs whole: just opened, or it fell behind.
    reask: HashSet<String>,
    /// Attach lines of newer phones, waiting to go to Playdown as they are:
    /// each says which turns that phone already has, so Playdown sends only
    /// the rest. Several phones may wait on one session; past a few they are
    /// asked whole instead, which answers every one of them.
    lines: HashMap<String, Vec<String>>,
}

/// Attach lines kept for one session until the bridge task runs. More than
/// this many phones opening one chat at once get the whole window instead.
const LINES_WAITING: usize = 4;

impl UiWatches {
    /// Ask for `id` again: whole (`None`), or with a newer phone's own line.
    fn ask(&mut self, id: &str, line: Option<String>) {
        let Some(line) = line else {
            self.reask.insert(id.to_string());
            return;
        };
        let waiting = self.lines.entry(id.to_string()).or_default();
        if waiting.contains(&line) {
            return;
        }
        if waiting.len() >= LINES_WAITING {
            self.lines.remove(id);
            self.reask.insert(id.to_string());
            return;
        }
        waiting.push(line);
    }
}

impl Hub {
    /// A new app connection that may ask: its answers arrive on the receiver.
    pub fn asker(self: &Arc<Self>) -> (Asker, mpsc::Receiver<String>) {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let cid = NEXT.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel(ANSWERS_WAITING);
        self.askers.lock().unwrap().insert(cid, tx);
        (Asker { hub: self.clone(), cid }, rx)
    }

    /// The bridge to Playdown came up or went down. Apps are told
    /// (`{"ev":"playdown","up"}`), and on the way down the lists of the last
    /// connection are dropped: they describe a Playdown that is gone, and a
    /// newcomer must not be shown them as if they were live.
    ///
    /// Done under the `connected` lock, as `subscribe` is: a connection either
    /// reads the old state and then gets this line, or reads the new one.
    pub(crate) fn set_up(&self, up: bool) {
        let mut connected = self.connected.lock().unwrap();
        if *connected == up {
            return;
        }
        *connected = up;
        if !up {
            *self.last_sessions.lock().unwrap() = None;
            *self.last_workspaces.lock().unwrap() = None;
        }
        let _ = self.events.send(format!("{{\"ev\":\"playdown\",\"up\":{up}}}"));
    }

    /// Whether Playdown is there now, and the lines from it from this moment
    /// on: read together, so a change in between is never missed.
    pub fn subscribe(&self) -> (bool, broadcast::Receiver<String>) {
        let connected = self.connected.lock().unwrap();
        (*connected, self.events.subscribe())
    }

    /// Hand an answer to the connection that asked. Gone by now: dropped.
    fn answer(&self, cid: u64, line: String) {
        if let Some(to) = self.askers.lock().unwrap().get(&cid) {
            let _ = to.try_send(line);
        }
    }

    /// Connection `conn` shows terminal `id` now (`attach`).
    pub fn term_shown(&self, conn: u64, id: &str) {
        self.viewing.lock().unwrap().entry(id.to_string()).or_default().insert(conn);
    }

    /// Connection `conn` no longer shows terminal `id` (it said `detach`,
    /// opened too many, or left). When nobody here shows it any more,
    /// Playdown is told, so the cover over it goes if a device of ours sized
    /// it (S-C8). While another device still shows it, the cover stays: it
    /// is still in use on another device.
    pub fn term_left(&self, conn: u64, id: &str) {
        let mut viewing = self.viewing.lock().unwrap();
        let Some(conns) = viewing.get_mut(id) else { return };
        if !conns.remove(&conn) || !conns.is_empty() {
            return;
        }
        viewing.remove(id);
        drop(viewing);
        let _ = self.to_bridge.try_send(detach_line(id));
    }

    /// Tell Playdown how many devices we are serving. Called whenever a phone
    /// connects or drops; harmless when the bridge is down.
    pub fn report_viewers(&self) {
        let n = self.viewers.load(Ordering::Relaxed);
        let _ = self
            .to_bridge
            .try_send(format!("{{\"op\":\"status\",\"viewers\":{n}}}"));
    }

    /// A phone opened chat-UI session `id`. Always asked again, so a second
    /// phone gets the conversation, not just what changes next. `line`: the
    /// phone's own `ui_attach` with what it already has (chat sync v2), sent
    /// to Playdown as it is; `None`: an older phone, which needs it whole.
    pub fn ui_attach(&self, id: &str, line: Option<String>) {
        {
            let mut w = self.ui.lock().unwrap();
            *w.count.entry(id.to_string()).or_insert(0) += 1;
            if line.is_none() {
                *w.plain.entry(id.to_string()).or_insert(0) += 1;
            }
            w.ask(id, line);
        }
        self.ui_changed.notify_one();
    }

    /// A phone that already watches `id` needs it again: it reopened it
    /// (`line` as for `ui_attach`), or it fell behind on updates (`None`:
    /// whole, since it cannot tell what it missed).
    pub fn ui_reask(&self, id: &str, line: Option<String>) {
        {
            let mut w = self.ui.lock().unwrap();
            if !w.count.contains_key(id) {
                return;
            }
            w.ask(id, line);
        }
        self.ui_changed.notify_one();
    }

    /// A phone left (or closed the page on) `id`. `plain`: it was an older
    /// phone, as it said when it attached.
    pub fn ui_detach(&self, id: &str, plain: bool) {
        {
            let mut w = self.ui.lock().unwrap();
            match w.count.get_mut(id) {
                Some(n) if *n > 1 => *n -= 1,
                Some(_) => {
                    w.count.remove(id);
                    w.reask.remove(id);
                    w.lines.remove(id);
                    // Nobody left: no older phone either, whatever was counted.
                    w.plain.remove(id);
                }
                None => return,
            }
            if plain {
                match w.plain.get_mut(id) {
                    Some(n) if *n > 1 => *n -= 1,
                    Some(_) => {
                        w.plain.remove(id);
                    }
                    None => {}
                }
            }
        }
        self.ui_changed.notify_one();
    }

    /// The lines that bring Playdown in step with the phones, given what it was
    /// told on this connection (`told`, updated): stop the sessions nobody
    /// watches now, then start the new ones and resend the ones asked again.
    fn ui_sync(&self, told: &mut HashSet<String>) -> String {
        let mut guard = self.ui.lock().unwrap();
        let w = &mut *guard;
        let mut out = String::new();
        told.retain(|id| {
            let keep = w.count.contains_key(id);
            if !keep {
                out.push_str(&ui_op("ui_detach", id));
                out.push('\n');
            }
            keep
        });
        for id in w.count.keys() {
            let new = told.insert(id.clone());
            let lines = w.lines.get(id).map(Vec::as_slice).unwrap_or_default();
            // Whole: someone needs all of it, or an older phone watches too
            // and would take a reply with only some turns for the whole chat.
            // The whole window answers a newer phone just as well.
            let whole = w.reask.contains(id) || (new && lines.is_empty()) || (!lines.is_empty() && w.plain.contains_key(id));
            if whole {
                out.push_str(&ui_op("ui_attach", id));
                out.push('\n');
            } else {
                for line in lines {
                    out.push_str(line);
                    out.push('\n');
                }
            }
        }
        w.reask.clear();
        w.lines.clear();
        out
    }
}

fn ui_op(op: &str, id: &str) -> String {
    serde_json::json!({ "op": op, "id": id }).to_string()
}

/// `view_only`: this companion lets nobody write. Said in `hello`, so
/// Playdown refuses every write of an `rpc` on its side as well.
pub fn start(socket_path: String, view_only: bool) -> Arc<Hub> {
    let (to_tx, mut to_rx) = mpsc::channel::<String>(256);
    let hub = Arc::new(Hub {
        to_bridge: to_tx,
        events: broadcast::channel(512).0,
        last_sessions: Mutex::new(None),
        last_workspaces: Mutex::new(None),
        connected: Mutex::new(false),
        viewers: AtomicU32::new(0),
        ui: Mutex::new(Default::default()),
        ui_changed: Notify::new(),
        askers: Mutex::new(HashMap::new()),
        viewing: Mutex::new(HashMap::new()),
    });

    let hub2 = hub.clone();
    tokio::spawn(async move {
        loop {
            match UnixStream::connect(&socket_path).await {
                Ok(stream) => {
                    hub2.set_up(true);
                    eprintln!("[bridge] connected");
                    let (read_half, mut write) = stream.into_split();
                    // Introduce ourselves so Playdown's Settings can name this
                    // connection, and re-report viewers after a reconnect.
                    // `rpc`: apps behind us may run Playdown's file and meter
                    // commands. `view_only`: none of them may write.
                    let hello = format!(
                        "{{\"op\":\"hello\",\"v\":1,\"name\":\"playdown-remote\",\"version\":\"{}\",\"pid\":{},\"caps\":[\"claude-ui\",\"rpc\"],\"view_only\":{}}}",
                        env!("CARGO_PKG_VERSION"),
                        std::process::id(),
                        view_only
                    );
                    let _ = write.write_all(format!("{hello}\n").as_bytes()).await;
                    hub2.report_viewers();
                    // A new connection knows nothing: every watched chat is
                    // asked for again (Playdown restarted, or the bridge was off).
                    let mut told = HashSet::new();
                    let ui = hub2.ui_sync(&mut told);
                    let _ = write.write_all(ui.as_bytes()).await;
                    let mut lines = BufReader::new(read_half).lines();
                    // Whether this Playdown knows `detach` (its greeting says
                    // so). Until it has greeted us, it is taken not to.
                    let mut playdown_detaches = false;
                    loop {
                        tokio::select! {
                            line = lines.next_line() => {
                                match line {
                                    Ok(Some(line)) => {
                                        // Playdown dropped us on purpose (the user
                                        // hit Disconnect): stop, don't reconnect -
                                        // that is the whole point of the button.
                                        if line.contains("\"ev\":\"bye\"") {
                                            use std::io::Write;
                                            let _ = writeln!(
                                                std::io::stderr(),
                                                "[bridge] disconnected by Playdown - exiting"
                                            );
                                            std::process::exit(0);
                                        }
                                        // Playdown saying hello to us: not for the apps.
                                        if is_playdown_greeting(&line) {
                                            playdown_detaches = greeting_has_detach(&line);
                                            continue;
                                        }
                                        // An answer to one app: for it alone.
                                        if let Some(whose) = for_one_device(&line) {
                                            if let Some(cid) = whose {
                                                hub2.answer(cid, line);
                                            }
                                            continue;
                                        }
                                        if line.contains("\"ev\":\"sessions\"") {
                                            *hub2.last_sessions.lock().unwrap() = Some(line.clone());
                                        }
                                        if line.contains("\"ev\":\"workspaces\"") {
                                            *hub2.last_workspaces.lock().unwrap() = Some(line.clone());
                                        }
                                        let _ = hub2.events.send(line);
                                    }
                                    _ => break, // Playdown closed / bridge off
                                }
                            }
                            out = to_rx.recv() => {
                                let Some(msg) = out else { return };
                                // An older Playdown would answer it with an
                                // error for every app: it has no cover to lift.
                                if !playdown_detaches && is_detach(&msg) {
                                    continue;
                                }
                                if write.write_all(format!("{msg}\n").as_bytes()).await.is_err() {
                                    break;
                                }
                            }
                            _ = hub2.ui_changed.notified() => {
                                let ui = hub2.ui_sync(&mut told);
                                if !ui.is_empty() && write.write_all(ui.as_bytes()).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                    hub2.set_up(false);
                    eprintln!("[bridge] disconnected — retrying");
                }
                Err(_) => { /* Playdown not running or bridge off */ }
            }
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
    });

    hub
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hub() -> Hub {
        Hub {
            to_bridge: mpsc::channel(1).0,
            events: broadcast::channel(4).0,
            last_sessions: Mutex::new(None),
            last_workspaces: Mutex::new(None),
            connected: Mutex::new(false),
            viewers: AtomicU32::new(0),
            ui: Mutex::new(Default::default()),
            ui_changed: Notify::new(),
            askers: Mutex::new(HashMap::new()),
            viewing: Mutex::new(HashMap::new()),
        }
    }

    fn lines(ops: &[(&str, &str)]) -> String {
        ops.iter().map(|(op, id)| ui_op(op, id) + "\n").collect()
    }

    #[test]
    fn playdown_says_in_its_greeting_whether_it_knows_detach() {
        assert!(greeting_has_detach(r#"{"ev":"hello","v":1,"app":"playdown","version":"2","caps":["detach","redraw"]}"#));
        assert!(!greeting_has_detach(r#"{"ev":"hello","v":1,"app":"playdown","version":"1"}"#));
        assert!(!greeting_has_detach(r#"{"ev":"hello","caps":["redraw"]}"#));
        assert!(!greeting_has_detach(r#"{"ev":"hello","caps":"detach"}"#));
    }

    #[test]
    fn only_a_detach_is_held_back_from_an_older_playdown() {
        assert!(is_detach(&detach_line("t1")));
        assert!(is_detach(r#"{"op":"detach","id":"detach"}"#));
        assert!(!is_detach(r#"{"op":"ui_detach","id":"s1"}"#));
        assert!(!is_detach(r#"{"op":"ui_detach","id":"detach"}"#));
        assert!(!is_detach(r#"{"op":"input","id":"t1","data":"ZGV0YWNo"}"#));
    }

    #[test]
    fn playdown_hears_of_a_terminal_let_go_when_nobody_here_shows_it() {
        let (tx, mut rx) = mpsc::channel(8);
        let h = Hub { to_bridge: tx, ..hub() };
        h.term_left(1, "t1"); // never shown: nothing to say
        h.term_shown(1, "t1");
        h.term_shown(2, "t1");
        h.term_shown(2, "t1"); // attached again: still one
        h.term_left(1, "t1");
        assert!(rx.try_recv().is_err(), "another device still shows it");
        h.term_left(3, "t1"); // a connection that never showed it
        assert!(rx.try_recv().is_err());
        h.term_left(2, "t1");
        assert_eq!(rx.try_recv().unwrap(), r#"{"id":"t1","op":"detach"}"#);
        h.term_left(2, "t1"); // once
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn apps_hear_when_playdown_comes_and_goes_and_its_lists_go_with_it() {
        let h = hub();
        let (up, mut rx) = h.subscribe();
        assert!(!up);
        h.set_up(true);
        h.set_up(true); // no change: nothing to say
        *h.last_sessions.lock().unwrap() = Some(r#"{"ev":"sessions","sessions":[]}"#.into());
        *h.last_workspaces.lock().unwrap() = Some(r#"{"ev":"workspaces","workspaces":[]}"#.into());
        let (up, mut later) = h.subscribe();
        assert!(up);
        h.set_up(false);
        assert_eq!(rx.try_recv().unwrap(), r#"{"ev":"playdown","up":true}"#);
        assert_eq!(rx.try_recv().unwrap(), r#"{"ev":"playdown","up":false}"#);
        assert!(rx.try_recv().is_err());
        assert_eq!(later.try_recv().unwrap(), r#"{"ev":"playdown","up":false}"#);
        assert!(h.last_sessions.lock().unwrap().is_none() && h.last_workspaces.lock().unwrap().is_none());
    }

    #[test]
    fn an_answer_names_the_one_device_it_is_for() {
        // As Playdown writes them: `cid` first.
        assert_eq!(for_one_device(r#"{"cid":4,"ev":"rpc_result","ok":true,"result":"x","rid":9}"#), Some(Some(4)));
        assert_eq!(for_one_device(r#"{"cid":12,"ev":"fs_change","paths":["/p/a"]}"#), Some(Some(12)));
        // In another order.
        assert_eq!(for_one_device(r#"{"ev":"rpc_result","rid":9,"cid":4,"ok":true,"result":1}"#), Some(Some(4)));
        // For one device, but nobody is named: nobody gets it.
        assert_eq!(for_one_device(r#"{"ev":"rpc_result","ok":true,"result":1}"#), Some(None));
        assert_eq!(for_one_device(r#"{"cid":"4","ev":"rpc_result","ok":true}"#), Some(None));
        // Everything else is for everyone.
        assert_eq!(for_one_device(r#"{"ev":"sessions","sessions":[]}"#), None);
        // Playdown's greeting stays with the companion; a chat quoting one does not.
        assert!(is_playdown_greeting(r#"{"app":"playdown","ev":"hello","v":3,"version":"1.4.0"}"#));
        assert!(!is_playdown_greeting(r#"{"ev":"ui","id":"c1","text":"{\"ev\":\"hello\"}"}"#));
        assert!(!is_playdown_greeting(r#"{"ev":"sessions","sessions":[]}"#));
        assert_eq!(for_one_device(r#"{"data":"aGk=","ev":"output","id":"t1"}"#), None);
        // A file that holds these very words: inside a text a quote is escaped.
        let file = serde_json::json!({ "ev": "ui", "id": "c1", "text": r#"{"cid":4,"ev":"rpc_result"}"# }).to_string();
        assert_eq!(for_one_device(&file), None);
    }

    #[tokio::test]
    async fn answers_reach_the_connection_that_asked_until_it_leaves() {
        let (to_bridge, mut said) = mpsc::channel(8);
        let hub = Arc::new(Hub { to_bridge, ..hub() });
        let (one, mut for_one) = hub.asker();
        let (two, mut for_two) = hub.asker();
        assert_ne!(one.cid, two.cid);
        hub.answer(one.cid, "a".into());
        assert_eq!(for_one.try_recv().ok().as_deref(), Some("a"));
        assert!(for_two.try_recv().is_err());
        // More than fit are dropped, not waited for.
        for _ in 0..ANSWERS_WAITING + 5 {
            hub.answer(two.cid, "b".into());
        }
        let cid = one.cid;
        drop(one);
        assert_eq!(said.recv().await.unwrap(), format!(r#"{{"cid":{cid},"op":"client_gone"}}"#));
        hub.answer(cid, "late".into());
        assert!(for_one.try_recv().is_err(), "gone: nothing is kept for it");
        drop(two);
    }

    #[test]
    fn playdown_stops_building_updates_only_when_the_last_phone_leaves() {
        let h = hub();
        let mut told = HashSet::new();
        h.ui_attach("s1", None); // phone A
        assert_eq!(h.ui_sync(&mut told), lines(&[("ui_attach", "s1")]));
        h.ui_attach("s1", None); // phone B: asked again, so B gets the whole chat
        assert_eq!(h.ui_sync(&mut told), lines(&[("ui_attach", "s1")]));
        assert_eq!(h.ui_sync(&mut told), "", "nothing changed: nothing to say");
        h.ui_detach("s1", true); // A leaves, B still watching
        assert_eq!(h.ui_sync(&mut told), "");
        h.ui_detach("s1", true);
        assert_eq!(h.ui_sync(&mut told), lines(&[("ui_detach", "s1")]));
        h.ui_detach("s1", true); // nobody left: nothing to say
        assert_eq!(h.ui_sync(&mut told), "");
        assert!(told.is_empty());
    }

    #[test]
    fn a_phone_that_fell_behind_gets_the_whole_chat_again() {
        let h = hub();
        let mut told = HashSet::new();
        h.ui_reask("s1", None); // not watched: ignored
        h.ui_attach("s1", None);
        h.ui_sync(&mut told);
        h.ui_reask("s1", None);
        assert_eq!(h.ui_sync(&mut told), lines(&[("ui_attach", "s1")]));
    }

    #[test]
    fn leaving_and_reopening_before_the_bridge_runs_still_ends_watched() {
        // The old queue could deliver these as attach, then detach: Playdown
        // would stop updating a chat a phone is looking at.
        let h = hub();
        let mut told = HashSet::new();
        h.ui_attach("s1", None);
        h.ui_sync(&mut told);
        h.ui_detach("s1", true); // phone B leaves...
        h.ui_attach("s1", None); // ...as phone A opens it
        assert_eq!(h.ui_sync(&mut told), lines(&[("ui_attach", "s1")]));
        assert!(told.contains("s1"));
    }

    #[test]
    fn a_new_bridge_connection_is_told_every_watched_chat() {
        let h = hub();
        h.ui_attach("s1", None);
        h.ui_sync(&mut HashSet::new());
        let mut fresh = HashSet::new(); // Playdown restarted
        assert_eq!(h.ui_sync(&mut fresh), lines(&[("ui_attach", "s1")]));
    }

    /// A newer phone's attach, as web.rs passes it on.
    fn v2(id: &str, have: &[(u64, &str)]) -> String {
        serde_json::json!({ "op": "ui_attach", "id": id, "v": 2, "have": have }).to_string()
    }

    #[test]
    fn a_newer_phone_s_own_attach_goes_to_playdown_first_time_and_again() {
        let h = hub();
        let mut told = HashSet::new();
        let first = v2("s1", &[(0, "a"), (1, "b")]);
        h.ui_attach("s1", Some(first.clone()));
        assert_eq!(h.ui_sync(&mut told), format!("{first}\n"), "not a bare attach: Playdown sends only what it lacks");
        assert!(told.contains("s1"));
        let again = v2("s1", &[(0, "a"), (1, "b"), (2, "c")]);
        h.ui_reask("s1", Some(again.clone()));
        assert_eq!(h.ui_sync(&mut told), format!("{again}\n"));
        assert_eq!(h.ui_sync(&mut told), "");
        // It fell behind: it cannot say what it missed, so the whole chat.
        h.ui_reask("s1", None);
        assert_eq!(h.ui_sync(&mut told), lines(&[("ui_attach", "s1")]));
        h.ui_detach("s1", false);
        assert_eq!(h.ui_sync(&mut told), lines(&[("ui_detach", "s1")]));
    }

    #[test]
    fn two_newer_phones_each_get_what_they_lack_and_the_same_line_goes_once() {
        let h = hub();
        let mut told = HashSet::new();
        let a = v2("s1", &[(0, "a")]);
        let b = v2("s1", &[]);
        h.ui_attach("s1", Some(a.clone()));
        h.ui_attach("s1", Some(b.clone()));
        h.ui_reask("s1", Some(a.clone()));
        assert_eq!(h.ui_sync(&mut told), format!("{a}\n{b}\n"));
        // Many at once: one whole window answers them all.
        for n in 0..=LINES_WAITING as u64 {
            h.ui_reask("s1", Some(v2("s1", &[(n, "x")])));
        }
        assert_eq!(h.ui_sync(&mut told), lines(&[("ui_attach", "s1")]));
    }

    #[test]
    fn with_an_older_phone_on_the_same_chat_playdown_sends_it_whole() {
        // An older phone takes every `ui` line as "the chat from `from` on":
        // a reply with only the turns another phone lacks would cut its chat
        // short, so as long as it watches, everyone is asked whole.
        let h = hub();
        let mut told = HashSet::new();
        h.ui_attach("s1", None); // the page
        h.ui_sync(&mut told);
        h.ui_attach("s1", Some(v2("s1", &[(0, "a")])));
        assert_eq!(h.ui_sync(&mut told), lines(&[("ui_attach", "s1")]));
        h.ui_reask("s1", Some(v2("s1", &[(0, "a")])));
        assert_eq!(h.ui_sync(&mut told), lines(&[("ui_attach", "s1")]));
        // The page leaves: the newer phone's own line goes again.
        h.ui_detach("s1", true);
        let line = v2("s1", &[(0, "a"), (1, "b")]);
        h.ui_reask("s1", Some(line.clone()));
        assert_eq!(h.ui_sync(&mut told), format!("{line}\n"));
        // A chat the page does not watch is not held back by it.
        h.ui_attach("s2", None);
        let other = v2("s3", &[]);
        h.ui_attach("s3", Some(other.clone()));
        let said = h.ui_sync(&mut told);
        assert!(said.contains(&other) && said.contains(&ui_op("ui_attach", "s2")), "{said}");
        assert!(!said.contains(&ui_op("ui_attach", "s3")), "{said}");
    }

    #[test]
    fn a_newer_phone_is_asked_whole_after_playdown_restarts() {
        let h = hub();
        h.ui_attach("s1", Some(v2("s1", &[(0, "a")])));
        h.ui_sync(&mut HashSet::new());
        // Its line was for the old connection: a new one starts whole.
        assert_eq!(h.ui_sync(&mut HashSet::new()), lines(&[("ui_attach", "s1")]));
    }
}
