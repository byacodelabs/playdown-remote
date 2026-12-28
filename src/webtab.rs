//! The page's Web tab: a browser that runs on this computer, seen and used
//! from the phone.
//!
//! A web page in a phone's browser cannot send that browser through another
//! computer's network, as the app does with `tunnel.rs`. So the browser itself
//! runs here: a Chrome without a window, with a profile of its own. The phone
//! gets pictures of the page and sends touches and typing back. It is this
//! computer that opens the page, so whatever it reaches opens: a site behind
//! its VPN, a server on `localhost`. No address is made that another tab of
//! the phone, or anyone else, could open: there is only this WebSocket.
//!
//! Chrome is driven over a pair of pipes that nothing else on this computer
//! can reach (`--remote-debugging-pipe`), never over a port. When this program
//! ends in any way the pipe closes, and Chrome ends by itself.
//!
//! One Chrome for all devices, started by the first address that is opened,
//! shown to one device at a time, and closed some minutes after the last one
//! left. Who may use it is decided in `web.rs`: only who may do everything,
//! and never over a network that carries it unencrypted.

use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket};
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use crate::webmarks::Marks;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::unix::pipe;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::time::Instant;

/// Runs in every page (see the file itself).
const SCRIPT: &str = include_str!("webtab.js");
/// The name of the world it runs in, and of the function it reports with.
const WORLD: &str = "playdown";
const TELL: &str = "playdownTell";

/// Chrome stays this long after the last phone left: long enough to look at
/// a terminal and come back, short enough not to hold memory for nothing.
const KEEP: Duration = Duration::from_secs(5 * 60);
/// The first start with a new profile takes a few seconds, more on a busy
/// computer.
const START_WITHIN: Duration = Duration::from_secs(30);
const ANSWER_WITHIN: Duration = Duration::from_secs(10);
const END_WITHIN: Duration = Duration::from_secs(5);
/// A phone that sent nothing for this long is gone (it asks "still there?"
/// every 10 seconds, as on `/ws`).
const SILENT: Duration = Duration::from_secs(45);
/// Changes of address, title and progress come in bunches: said together.
const SAY_AFTER: Duration = Duration::from_millis(60);
/// Pages open at once. Every one holds memory of the computer, so with more
/// tabs than this the ones not looked at for longest are put to sleep: only
/// their address stays, and it is opened again when the tab is shown.
const MOST_PAGES: usize = 6;
/// Tabs, asleep or not. The oldest one goes when there are more.
const MOST_TABS: usize = 30;
/// Text fields of a page the phone is told of.
const MOST_FIELDS: usize = 60;
/// Largest message taken from a phone.
pub const MOST_FROM_PHONE: usize = 256 * 1024;
/// One message of Chrome: a picture, at most a few MB.
const MOST_FROM_CHROME: usize = 64 * 1024 * 1024;
/// Pictures sent to the phone that it did not draw yet. With two, the next one
/// is there already when the first is done.
const ON_THE_WAY: usize = 2;
/// How good the pictures are (JPEG): on a good connection, and on one where a
/// picture takes longer than `SLOW` to be drawn on the phone. In between
/// nothing changes.
const FINE: u32 = 70;
const COARSE: u32 = 35;
const SLOW: Duration = Duration::from_millis(280);
const QUICK: Duration = Duration::from_millis(110);
/// Room a finger needs around it when Chrome zooms, see `pinch`.
const FINGER: f64 = 70.0;
/// What a new page is until it goes where it was asked to.
const BLANK: &str = "about:blank";

const ARGS: &[&str] = &[
    "--headless=new",
    "--remote-debugging-pipe",
    "--no-first-run",
    "--no-default-browser-check",
    "--no-startup-window",
    // Pictures come in the pixels of the screen Chrome believes it has: on a
    // plain one, text would be a blur on a phone.
    "--force-device-scale-factor=2",
    // Nothing it was not asked for: no updates of its parts, no sync, no
    // experiments, no sound, and no question it cannot show.
    "--disable-background-networking",
    "--disable-component-update",
    "--disable-sync",
    "--disable-breakpad",
    "--mute-audio",
    "--deny-permission-prompts",
];

const NO_BROWSER: &str = "This tab needs Google Chrome, Brave, Microsoft Edge or Chromium on your computer. None of them was found there.";

/// What a person typed or tapped, as an address to open. Only the web: no
/// files of this computer and none of Chrome's own pages. `None` when it is
/// not an address.
pub fn address(typed: &str) -> Option<String> {
    let typed = typed.trim();
    if typed.is_empty() || typed.len() > 8192 || typed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let lower = typed.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("http://").or_else(|| lower.strip_prefix("https://")) {
        return (!rest.is_empty() && !rest.starts_with('/')).then(|| typed.to_string());
    }
    // `host`, `host:port`, `[v6]:port`, each with a path or without.
    let authority = typed.split(['/', '?', '#']).next().unwrap_or("");
    let (host, port) = match authority.strip_prefix('[') {
        Some(v6) => {
            let (v6, after) = v6.split_once(']')?;
            v6.parse::<std::net::Ipv6Addr>().ok()?;
            (authority, after.strip_prefix(':'))
        }
        None => match authority.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        },
    };
    // `javascript:…`, `file:…`, `mailto:…`: a port is a number.
    if port.is_some_and(|p| p.parse::<u16>().map_or(true, |p| p == 0)) {
        return None;
    }
    let v6 = host.starts_with('[');
    let named = |c: char| c.is_alphanumeric() || matches!(c, '.' | '-' | '_');
    if host.is_empty() || !(v6 || (host.chars().all(named) && host.chars().any(char::is_alphanumeric))) {
        return None;
    }
    // Servers on this computer and names without a domain are plain http far
    // more often than not.
    let near = v6 || !host.contains('.') || host.parse::<std::net::Ipv4Addr>().is_ok();
    Some(format!("{}://{typed}", if near { "http" } else { "https" }))
}

/// The browser to run: the one named, or the first one installed.
fn browser(named: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = named {
        return path.is_file().then(|| path.to_path_buf());
    }
    if cfg!(target_os = "macos") {
        let home = std::env::var("HOME").unwrap_or_default();
        let roots = ["/Applications".to_string(), format!("{home}/Applications")];
        return ["Google Chrome", "Brave Browser", "Microsoft Edge", "Chromium"]
            .iter()
            .flat_map(|app| roots.iter().map(move |root| PathBuf::from(format!("{root}/{app}.app/Contents/MacOS/{app}"))))
            .find(|path| path.is_file());
    }
    let dirs: Vec<PathBuf> = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect();
    ["google-chrome", "google-chrome-stable", "brave-browser", "microsoft-edge", "chromium", "chromium-browser"]
        .iter()
        .flat_map(|name| dirs.iter().map(move |dir| dir.join(name)))
        .find(|path| path.is_file())
}

/// A folder only this user can look into: the logins of the tab are in it.
fn private_folder(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
}

type Waiting = Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>;

/// A running Chrome and the pipes to it. Dropping it closes them, which ends
/// Chrome, and kills it should it not listen.
struct Chrome {
    child: tokio::process::Child,
    to: pipe::Sender,
    next: u64,
    waiting: Waiting,
    /// What Chrome says on its own. Ends when Chrome does.
    events: mpsc::UnboundedReceiver<Value>,
    /// As Chrome with a window says it.
    user_agent: String,
}

impl Chrome {
    async fn start(browser: &Path, profile: &Path) -> Result<Chrome, String> {
        let failed = |e: std::io::Error| format!("The browser on your computer did not start: {e}");
        private_folder(profile).map_err(failed)?;
        let (to, reads) = pipe::pipe().map_err(failed)?;
        let (writes, from) = pipe::pipe().map_err(failed)?;
        let ends: (OwnedFd, OwnedFd) = (reads.into_blocking_fd().map_err(failed)?, writes.into_blocking_fd().map_err(failed)?);
        let mut command = tokio::process::Command::new(browser);
        command
            .args(ARGS)
            .arg(format!("--user-data-dir={}", profile.display()))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        // Chrome reads its orders from file 3 and answers on file 4.
        // SAFETY: only fcntl and dup2 run between fork and exec, and both may.
        unsafe {
            command.pre_exec(move || {
                // Out of the way first: one of them may be file 3 or 4 itself.
                let (reads, writes) = (moved_up(ends.0.as_raw_fd())?, moved_up(ends.1.as_raw_fd())?);
                for (from, to) in [(reads, 3), (writes, 4)] {
                    if libc::dup2(from, to) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        let child = command.spawn().map_err(failed)?;
        drop(command); // and with it our copies of Chrome's ends
        let waiting = Waiting::default();
        let (said, events) = mpsc::unbounded_channel();
        tokio::spawn(listen(from, waiting.clone(), said));
        let mut chrome = Chrome { child, to, next: 0, waiting, events, user_agent: String::new() };
        let Some(version) = chrome.ask_within(START_WITHIN, "Browser.getVersion", json!({})).await else {
            chrome.end().await;
            return Err("The browser on your computer did not start. Is it being updated, or is its remote control switched off by your company?".into());
        };
        // Some sites turn a browser away that says it has no window.
        chrome.user_agent = version["userAgent"].as_str().unwrap_or("").replace("HeadlessChrome", "Chrome");
        let pages = json!([{ "type": "page" }]);
        chrome.tell(None, "Target.setDiscoverTargets", json!({ "discover": true, "filter": pages })).await;
        // A page waits until it was made ready for the phone (`page_opened`).
        chrome.tell(None, "Target.setAutoAttach", json!({ "autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true, "filter": pages })).await;
        chrome.tell(None, "Browser.setDownloadBehavior", json!({ "behavior": "deny", "eventsEnabled": true })).await;
        Ok(chrome)
    }

    /// Say something to Chrome, or to one page of it, without waiting for the
    /// answer. `false`: the pipe is gone, so Chrome is too, and `events` ends.
    async fn tell(&mut self, page: Option<&str>, method: &str, params: Value) -> bool {
        self.next += 1;
        let mut message = json!({ "id": self.next, "method": method, "params": params });
        if let Some(page) = page {
            message["sessionId"] = json!(page);
        }
        let mut line = message.to_string().into_bytes();
        line.push(0);
        matches!(tokio::time::timeout(ANSWER_WITHIN, self.to.write_all(&line)).await, Ok(Ok(())))
    }

    /// Ask Chrome itself, never a page: a page that hangs does not answer.
    async fn ask_within(&mut self, limit: Duration, method: &str, params: Value) -> Option<Value> {
        self.ask_page(limit, None, method, params).await
    }

    async fn ask_page(&mut self, limit: Duration, page: Option<&str>, method: &str, params: Value) -> Option<Value> {
        let (answer, wait) = oneshot::channel();
        let id = self.next + 1;
        self.waiting.lock().unwrap().insert(id, answer);
        let got = match self.tell(page, method, params).await {
            true => tokio::time::timeout(limit, wait).await.ok().and_then(Result::ok),
            false => None,
        };
        self.waiting.lock().unwrap().remove(&id);
        got
    }

    /// Close it, so that it writes down what it keeps, and wait until it is
    /// gone. One that does not listen is killed.
    async fn end(mut self) {
        self.tell(None, "Browser.close", json!({})).await;
        drop(self.to);
        if tokio::time::timeout(END_WITHIN, self.child.wait()).await.is_err() {
            let _ = self.child.kill().await;
        }
    }
}

fn moved_up(fd: RawFd) -> std::io::Result<RawFd> {
    // SAFETY: makes a second number for an open file, closed again by exec.
    match unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 10) } {
        up if up >= 0 => Ok(up),
        _ => Err(std::io::Error::last_os_error()),
    }
}

/// Take Chrome's messages apart (each ends with a zero byte): answers go to
/// who asked, everything else to `said`.
async fn listen(mut from: pipe::Receiver, waiting: Waiting, said: mpsc::UnboundedSender<Value>) {
    let mut buf: Vec<u8> = Vec::with_capacity(256 * 1024);
    let mut looked = 0;
    while let Ok(n) = from.read_buf(&mut buf).await {
        if n == 0 || buf.len() > MOST_FROM_CHROME {
            break;
        }
        let mut start = 0;
        while let Some(at) = buf[looked..].iter().position(|b| *b == 0) {
            let end = looked + at;
            if let Ok(mut message) = serde_json::from_slice::<Value>(&buf[start..end]) {
                match message["id"].as_u64() {
                    Some(id) => {
                        if let Some(asked) = waiting.lock().unwrap().remove(&id) {
                            let _ = asked.send(message["result"].take());
                        }
                    }
                    None => {
                        let _ = said.send(message);
                    }
                }
            }
            start = end + 1;
            looked = start;
        }
        buf.drain(..start);
        looked = buf.len();
    }
    // Nobody is left to answer.
    waiting.lock().unwrap().clear();
}

/// What the phone shows the page in.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Size {
    width: u32,
    height: u32,
    scale: f64,
}

impl Size {
    fn from(msg: &Value) -> Size {
        let side = |key: &str| msg[key].as_f64().unwrap_or(0.0).clamp(160.0, 2000.0) as u32;
        // Sharper than twice is not seen, and costs the phone's connection.
        Size { width: side("w"), height: side("h"), scale: msg["dpr"].as_f64().unwrap_or(1.0).clamp(1.0, 2.0) }
    }
}

/// As the phone lists it. One tab is on screen.
struct Tab {
    id: u64,
    /// Where it is, also without a page. A new tab is nowhere yet.
    url: String,
    title: String,
    /// The tab whose page opened this one: "back" at the beginning of this one
    /// closes it and returns there.
    from: Option<u64>,
    /// The higher, the later it was on screen.
    seen: u64,
    /// Chrome's name for its page, from the moment it was asked for. None: a
    /// new tab, or one that sleeps.
    target: Option<String>,
    /// That page, once it is there.
    page: Option<Page>,
}

struct Page {
    /// Still the empty page it was made as: not worth a picture.
    blank: bool,
    /// Chrome's name for our connection to the page.
    session: String,
    loading: bool,
    /// How far it is zoomed in, as of the last picture.
    zoom: f64,
    /// The text field that has the focus: in which world it was said, and
    /// whether it is for a password.
    field: Option<(i64, bool)>,
    /// Where text fields are in the picture, by the world that said it.
    fields: Vec<(i64, Vec<Value>)>,
    /// A list the phone picks from, as `field`.
    list: Option<i64>,
    /// A question of the page (`alert`, `confirm`, …), as the phone gets it.
    question: Option<Value>,
}

/// As Chrome gives it: a JPEG in base64, and how far the page is zoomed in.
struct Picture {
    jpeg: String,
    zoom: f64,
}

struct Viewer {
    id: u64,
    out: mpsc::Sender<Message>,
    /// It said how large it is: pictures can be made.
    sized: bool,
    /// When the pictures it has not drawn yet were sent.
    unseen: VecDeque<Instant>,
    /// The newest picture, waiting for those.
    next: Option<Picture>,
    /// How long a picture takes to be seen, evened out.
    delay: Duration,
    coarse: bool,
    /// The zoom it was told of.
    zoom: f64,
    /// The phone's clock against ours, set when a finger comes down.
    clock: f64,
}

impl Viewer {
    /// A phone that takes nothing any more is let go: `false`.
    fn say(&self, message: Message) -> bool {
        self.out.try_send(message).is_ok()
    }
}

enum Order {
    Join { id: u64, out: mpsc::Sender<Message> },
    Leave { id: u64 },
    Said { id: u64, msg: Value },
}

/// Holds the one Chrome. Everything about it happens in this task, in turn.
struct Keeper {
    profile: PathBuf,
    named: Option<PathBuf>,
    chrome: Option<Chrome>,
    /// Never empty: with nothing open there is a new tab.
    tabs: Vec<Tab>,
    /// The tab on screen.
    shown: u64,
    /// The last number given to a tab, or to a moment one was shown.
    count: u64,
    /// Pages asked for whose tab was closed before they came.
    unwanted: Vec<String>,
    marks: Marks,
    viewer: Option<Viewer>,
    size: Size,
    /// Cookies that end with the browser. Kept here, in memory only, so that
    /// closing Chrome to free memory does not log anyone out.
    cookies: Vec<Value>,
    close_at: Option<Instant>,
    say_at: Option<Instant>,
}

pub struct WebTab {
    to: mpsc::Sender<Order>,
}

impl WebTab {
    /// `named`: the browser to run instead of an installed one. The bookmarks
    /// are kept next to the profile.
    pub fn new(profile: PathBuf, named: Option<PathBuf>) -> Self {
        let (to, orders) = mpsc::channel(256);
        tokio::spawn(Keeper::new(profile, named).run(orders));
        WebTab { to }
    }

    /// Show the tab to one phone until it leaves, goes silent, or, for a
    /// paired device, is removed or may only look from now on.
    pub async fn show(&self, socket: WebSocket, device: Option<String>, mut removals: broadcast::Receiver<String>) {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let (out, mut lines) = mpsc::channel(64);
        if self.to.send(Order::Join { id, out }).await.is_err() {
            return;
        }
        let (mut to_phone, mut from_phone) = socket.split();
        let down = async {
            while let Some(message) = lines.recv().await {
                let last = matches!(message, Message::Close(_));
                if to_phone.send(message).await.is_err() || last {
                    break;
                }
            }
        };
        let up = async {
            while let Ok(Some(Ok(message))) = tokio::time::timeout(SILENT, from_phone.next()).await {
                match message {
                    Message::Text(text) => {
                        let Ok(msg) = serde_json::from_str(text.as_str()) else { continue };
                        if self.to.send(Order::Said { id, msg }).await.is_err() {
                            break;
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
        };
        let cut = async {
            let Some(device) = device else { return std::future::pending().await };
            // This device; or so many at once that some were missed.
            while matches!(removals.recv().await, Ok(gone) if gone != device) {}
        };
        tokio::select! {
            _ = down => {}
            _ = up => {}
            _ = cut => {}
        }
        let _ = self.to.send(Order::Leave { id }).await;
    }
}

async fn next_event(chrome: &mut Option<Chrome>) -> Option<Value> {
    match chrome {
        Some(chrome) => chrome.events.recv().await,
        None => std::future::pending().await,
    }
}

async fn at(time: Option<Instant>) {
    match time {
        Some(time) => tokio::time::sleep_until(time).await,
        None => std::future::pending().await,
    }
}

impl Keeper {
    fn new(profile: PathBuf, named: Option<PathBuf>) -> Keeper {
        let mut keeper = Keeper {
            marks: Marks::new(profile.with_file_name("web-bookmarks.json")),
            profile,
            named,
            chrome: None,
            tabs: Vec::new(),
            shown: 0,
            count: 0,
            unwanted: Vec::new(),
            viewer: None,
            size: Size { width: 390, height: 700, scale: 2.0 },
            cookies: Vec::new(),
            close_at: None,
            say_at: None,
        };
        keeper.shown = keeper.add_tab(None);
        keeper
    }

    async fn run(mut self, mut orders: mpsc::Receiver<Order>) {
        loop {
            tokio::select! {
                order = orders.recv() => match order {
                    Some(Order::Join { id, out }) => self.joined(id, out).await,
                    Some(Order::Leave { id }) => if self.viewer.as_ref().is_some_and(|v| v.id == id) { self.left().await },
                    Some(Order::Said { id, msg }) => if self.viewer.as_ref().is_some_and(|v| v.id == id) { self.heard(msg).await },
                    None => break,
                },
                event = next_event(&mut self.chrome) => match event {
                    Some(event) => self.happened(event).await,
                    None => {
                        self.end().await;
                        self.trouble("The browser on your computer closed by itself.");
                        self.say_state().await;
                    }
                },
                _ = at(self.say_at) => self.say_state().await,
                _ = at(self.close_at) => self.end().await,
            }
        }
        self.end().await;
    }

    async fn joined(&mut self, id: u64, out: mpsc::Sender<Message>) {
        if let Some(before) = self.viewer.take() {
            before.say(text(json!({ "ev": "taken" })));
            before.say(Message::Close(None));
        }
        self.close_at = None;
        self.viewer = Some(Viewer { id, out, sized: false, unseen: VecDeque::new(), next: None, delay: Duration::ZERO, coarse: false, zoom: 0.0, clock: 0.0 });
        self.say_marks(self.marks.list());
    }

    async fn left(&mut self) {
        self.viewer = None;
        self.say_at = None;
        self.tell_page("Page.stopScreencast", json!({})).await;
        self.close_at = self.chrome.is_some().then(|| Instant::now() + KEEP);
    }

    /// Close Chrome and wait until it is gone. The logins stay, and so do the
    /// tabs, all of them asleep.
    async fn end(&mut self) {
        for tab in &mut self.tabs {
            tab.page = None;
            tab.target = None;
        }
        self.unwanted.clear();
        self.close_at = None;
        if let Some(mut chrome) = self.chrome.take() {
            if let Some(all) = chrome.ask_within(ANSWER_WITHIN, "Storage.getCookies", json!({})).await {
                self.cookies = all["cookies"].as_array().into_iter().flatten().filter_map(kept_cookie).collect();
            }
            chrome.end().await;
        }
    }

    // --- tabs ---

    fn next(&mut self) -> u64 {
        self.count += 1;
        self.count
    }

    /// The one on screen.
    fn tab(&mut self) -> Option<&mut Tab> {
        let id = self.shown;
        self.tab_of(id)
    }

    fn tab_of(&mut self, id: u64) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    /// The page on screen.
    fn page(&mut self) -> Option<&mut Page> {
        self.tab()?.page.as_mut()
    }

    /// A new tab, next to the one it was opened from, or last.
    fn add_tab(&mut self, from: Option<u64>) -> u64 {
        let id = self.next();
        let beside = from.and_then(|from| self.tabs.iter().position(|t| t.id == from));
        let tab = Tab { id, url: String::new(), title: String::new(), from, seen: id, target: None, page: None };
        self.tabs.insert(beside.map_or(self.tabs.len(), |i| i + 1), tab);
        id
    }

    /// Put a tab on screen.
    async fn show(&mut self, id: u64) {
        if self.tab_of(id).is_none() {
            return;
        }
        if self.shown != id {
            // Out of sight it is told so, and stops what it only does to be seen.
            self.tell_page("Page.stopScreencast", json!({})).await;
            self.tell_page("Emulation.setFocusEmulationEnabled", json!({ "enabled": false })).await;
            self.shown = id;
            self.tell_page("Emulation.setFocusEmulationEnabled", json!({ "enabled": true })).await;
        }
        let now = self.next();
        if let Some(tab) = self.tab() {
            tab.seen = now;
        }
        self.bring().await;
    }

    /// What the phone needs of the tab on screen: its page as it is, or opened
    /// again when it slept.
    async fn bring(&mut self) {
        let Some(tab) = self.tab() else { return };
        match (tab.page.is_some(), tab.target.is_some() || tab.url.is_empty()) {
            (true, _) => self.show_page(true).await,
            (false, true) => self.say_state().await, // on its way, or a new tab
            (false, false) => self.wake().await,
        }
    }

    /// Open the page of the tab on screen: a new address, or one that slept.
    async fn wake(&mut self) {
        // Said before Chrome is up: it takes a moment.
        self.say_tab(false, false, true);
        if self.chrome.is_none() {
            let started = match browser(self.named.as_deref()) {
                Some(browser) => Chrome::start(&browser, &self.profile).await,
                None => Err(NO_BROWSER.to_string()),
            };
            match started {
                Ok(mut chrome) => {
                    if !self.cookies.is_empty() {
                        chrome.tell(None, "Storage.setCookies", json!({ "cookies": self.cookies })).await;
                    }
                    self.chrome = Some(chrome);
                }
                Err(why) => {
                    self.trouble(&why);
                    return self.say_state().await;
                }
            }
        }
        // Made ready first, then sent to the address (`page_opened`).
        let Some(chrome) = self.chrome.as_mut() else { return };
        let made = chrome.ask_within(ANSWER_WITHIN, "Target.createTarget", json!({ "url": BLANK })).await;
        let target = made.and_then(|made| made["targetId"].as_str().map(String::from));
        let came = target.is_some();
        if let Some(tab) = self.tab() {
            tab.target = target;
        }
        if !came {
            self.trouble("The browser on your computer does not answer.");
            self.say_state().await;
        }
        self.trim().await;
    }

    /// Close the page of a tab. The tab and its address stay.
    async fn sleep(&mut self, id: u64) {
        let Some(tab) = self.tab_of(id) else { return };
        let there = tab.page.take().is_some();
        let Some(target) = tab.target.take() else { return };
        if there {
            self.tell_chrome("Target.closeTarget", json!({ "targetId": target })).await;
        } else {
            self.unwanted.push(target);
        }
    }

    async fn close_tab(&mut self, id: u64) {
        self.sleep(id).await;
        self.tabs.retain(|t| t.id != id);
        if self.tabs.is_empty() {
            self.add_tab(None);
        }
        if id == self.shown {
            // Where one was before: for a page that another one opened, there.
            let before = self.tabs.iter().max_by_key(|t| t.seen).map_or(0, |t| t.id);
            self.show(before).await;
        } else {
            self.say_soon();
        }
        if self.tabs.iter().all(|t| t.target.is_none()) {
            self.end().await; // no page is left that needs it
        }
    }

    /// Memory is for the tabs in use.
    async fn trim(&mut self) {
        loop {
            let many = self.tabs.len() > MOST_TABS;
            if !many && self.tabs.iter().filter(|t| t.target.is_some()).count() <= MOST_PAGES {
                return;
            }
            let shown = self.shown;
            let idle = self.tabs.iter().filter(|t| t.id != shown && (many || t.target.is_some()));
            let Some(id) = idle.min_by_key(|t| t.seen).map(|t| t.id) else { return };
            self.sleep(id).await;
            if many {
                self.tabs.retain(|t| t.id != id);
            }
            self.say_soon();
        }
    }

    // --- to the phone ---

    fn say(&mut self, what: Value) {
        self.send(text(what));
    }

    fn send(&mut self, message: Message) -> bool {
        let taken = self.viewer.as_ref().is_some_and(|v| v.say(message));
        if !taken && self.viewer.is_some() {
            // Its side of `show` ends with this, and `left` follows.
            if let Some(v) = self.viewer.as_mut() {
                v.out = mpsc::channel(1).0;
            }
        }
        taken
    }

    fn trouble(&mut self, why: &str) {
        self.say(json!({ "ev": "err", "text": why }));
    }

    fn say_soon(&mut self) {
        if self.viewer.is_some() && self.say_at.is_none() {
            self.say_at = Some(Instant::now() + SAY_AFTER);
        }
    }

    fn say_marks(&mut self, marks: Result<Vec<crate::webmarks::Mark>, String>) {
        match marks {
            Ok(list) => {
                let list: Vec<Value> = list.iter().map(|m| json!({ "url": m.url, "title": m.title })).collect();
                self.say(json!({ "ev": "marks", "list": list }));
            }
            Err(why) => self.trouble(&why),
        }
    }

    /// Where the tab on screen is, where it can go, and which others there are.
    async fn say_state(&mut self) {
        self.say_at = None;
        let (back, forward) = self.ways().await;
        let from = self.tab().and_then(|t| t.from);
        let opened = self.tabs.iter().any(|t| Some(t.id) == from);
        let loading = self.tab().is_some_and(|t| t.page.as_ref().map_or(t.target.is_some(), |p| p.loading));
        self.say_tab(back.is_some() || opened, forward.is_some(), loading);
    }

    fn say_tab(&mut self, back: bool, forward: bool, loading: bool) {
        let short = |s: &str, most: usize| s.chars().take(most).collect::<String>();
        let tabs: Vec<Value> = self.tabs.iter().map(|t| json!({ "id": t.id, "url": short(&t.url, 300), "title": short(&t.title, 200) })).collect();
        let Some(tab) = self.tab() else { return };
        let open = tab.target.is_some() || !tab.url.is_empty();
        let state = json!({
            "ev": "state", "open": open, "url": tab.url, "title": short(&tab.title, 200), "loading": loading,
            // It has an address and no page: closed to save memory, or Chrome ended.
            "asleep": open && !loading && tab.target.is_none(),
            "back": back, "forward": forward, "tab": tab.id, "tabs": tabs,
        });
        self.say(state);
    }

    /// The page's own history: the entries before and after this one. Its
    /// address and title are read here too: Chrome does not say every title.
    async fn ways(&mut self) -> (Option<i64>, Option<i64>) {
        let Some(tab) = self.tabs.iter_mut().find(|t| t.id == self.shown) else { return (None, None) };
        let (Some(chrome), Some(page)) = (self.chrome.as_mut(), tab.page.as_ref()) else { return (None, None) };
        // Answered by Chrome itself, also while the page is busy.
        let asked = chrome.ask_page(ANSWER_WITHIN, Some(&page.session), "Page.getNavigationHistory", json!({})).await;
        let Some(history) = asked else { return (None, None) };
        let at = history["currentIndex"].as_u64().unwrap_or(0) as usize;
        let now = &history["entries"][at];
        if let Some(url) = now["url"].as_str().filter(|url| !url.is_empty() && *url != BLANK) {
            tab.url = url.to_string();
            tab.title = now["title"].as_str().unwrap_or("").to_string();
        }
        let entry = |i: Option<usize>| {
            let entry = &history["entries"][i?];
            entry["id"].as_i64().filter(|_| entry["url"] != json!(BLANK))
        };
        (entry(at.checked_sub(1)), entry(at.checked_add(1)))
    }

    // --- from the phone ---

    async fn heard(&mut self, msg: Value) {
        match msg["op"].as_str().unwrap_or("") {
            "ping" => self.say(json!({ "ev": "pong" })),
            "size" => {
                let size = Size::from(&msg);
                let first = self.viewer.as_mut().is_some_and(|v| !std::mem::replace(&mut v.sized, true));
                if !first && size == self.size {
                    return;
                }
                self.size = size;
                if first {
                    self.bring().await;
                } else {
                    self.show_page(false).await;
                }
            }
            "open" => self.open(msg["url"].as_str().unwrap_or(""), msg["apart"] == json!(true)).await,
            "state" => self.say_state().await, // its list of tabs is opened
            "tab_new" => {
                // One new tab is enough.
                let empty = self.tabs.iter().find(|t| t.url.is_empty() && t.target.is_none()).map(|t| t.id);
                let id = empty.unwrap_or_else(|| self.add_tab(None));
                self.show(id).await;
                self.trim().await;
            }
            "tab_show" => self.show(msg["id"].as_u64().unwrap_or(0)).await,
            "tab_close" => {
                let id = msg["id"].as_u64().unwrap_or(0);
                if self.tab_of(id).is_some() {
                    self.close_tab(id).await;
                }
            }
            "mark" => {
                let given = |key: &str| msg[key].as_str().unwrap_or("");
                let put = self.marks.put(msg["was"].as_str(), given("url"), given("title"));
                self.say_marks(put);
            }
            "unmark" => {
                let left = self.marks.remove(msg["url"].as_str().unwrap_or(""));
                self.say_marks(left);
            }
            "seen" => {
                let Some(v) = self.viewer.as_mut() else { return };
                let Some(sent) = v.unseen.pop_front() else { return };
                v.delay = (v.delay * 7 + sent.elapsed()) / 8;
                let coarse = if v.coarse { v.delay > QUICK } else { v.delay > SLOW };
                let changed = std::mem::replace(&mut v.coarse, coarse) != coarse;
                if changed {
                    self.show_page(false).await;
                } else if let Some(next) = v.next.take() {
                    self.send_picture(next);
                }
            }
            "touch" => self.touch(&msg).await,
            "pinch" => self.pinch(&msg).await,
            "wheel" => {
                let (x, y) = self.place(&msg);
                let by = |key: &str| msg[key].as_f64().unwrap_or(0.0);
                let wheel = json!({ "type": "mouseWheel", "x": x, "y": y, "deltaX": by("dx"), "deltaY": by("dy") });
                self.tell_page("Input.dispatchMouseEvent", wheel).await;
            }
            "type" => {
                for _ in 0..msg["back"].as_u64().unwrap_or(0).min(4000) {
                    self.key("Backspace").await;
                }
                if let Some(typed) = msg["text"].as_str().filter(|t| !t.is_empty()) {
                    self.tell_page("Input.insertText", json!({ "text": typed })).await;
                }
            }
            "key" => self.key(msg["key"].as_str().unwrap_or("")).await,
            "all" => self.select_all().await,
            "back" => {
                if let (Some(entry), _) = self.ways().await {
                    self.tell_page("Page.navigateToHistoryEntry", json!({ "entryId": entry })).await;
                } else if let Some(from) = self.tab().and_then(|t| t.from) {
                    let (now, done) = (self.next(), self.shown);
                    if let Some(opener) = self.tab_of(from) {
                        opener.seen = now; // the one that closing leads to
                        self.close_tab(done).await;
                    }
                }
            }
            "forward" => {
                if let (_, Some(entry)) = self.ways().await {
                    self.tell_page("Page.navigateToHistoryEntry", json!({ "entryId": entry })).await;
                }
            }
            "reload" => {
                if self.page().is_some() {
                    self.tell_page("Page.reload", json!({})).await;
                } else {
                    self.bring().await;
                }
            }
            "stop" => self.tell_page("Page.stopLoading", json!({})).await,
            "answer" => {
                if let Some(page) = self.page() {
                    page.question = None;
                }
                let mut answer = json!({ "accept": msg["ok"] == json!(true) });
                if let Some(typed) = msg["text"].as_str() {
                    answer["promptText"] = json!(typed);
                }
                self.tell_page("Page.handleJavaScriptDialog", answer).await;
            }
            "pick" => {
                if let Some(world) = self.page().and_then(|p| p.list.take()) {
                    let pick = json!({
                        "functionDeclaration": "function (i) { playdownPick(i); }",
                        "executionContextId": world,
                        "arguments": [{ "value": msg["i"].as_i64().unwrap_or(-1) }],
                    });
                    self.tell_page("Runtime.callFunctionOn", pick).await;
                }
            }
            "close" => {
                self.forget_tabs();
                self.end().await;
                self.say_state().await;
            }
            "wipe" => self.wipe().await,
            _ => {}
        }
    }

    fn forget_tabs(&mut self) {
        self.tabs.clear();
        self.shown = self.add_tab(None);
    }

    /// `apart`: from outside the tab, so never in place of a page that is
    /// there. The tab that has the address already, or a new one.
    async fn open(&mut self, typed: &str, apart: bool) {
        let Some(url) = address(typed) else {
            return self.trouble("That is not a web address. Try something like gitlab.example.com or localhost:3000.");
        };
        if apart {
            let same = |t: &&Tab| t.url.trim_end_matches('/') == url.trim_end_matches('/');
            if let Some(id) = self.tabs.iter().find(same).map(|t| t.id) {
                return self.show(id).await;
            }
            if self.tab().is_some_and(|t| t.target.is_some() || !t.url.is_empty()) {
                let id = self.add_tab(None);
                self.show(id).await;
            }
        }
        let Some(tab) = self.tab() else { return };
        if tab.page.is_some() {
            return self.tell_page("Page.navigate", json!({ "url": url })).await;
        }
        tab.url = url; // where its page goes when it comes
        tab.title.clear();
        if tab.target.is_none() {
            self.wake().await;
        }
    }

    /// A place in the picture as Chrome takes it: it multiplies by how far the
    /// page is zoomed in.
    fn place(&mut self, msg: &Value) -> (f64, f64) {
        let side = |key: &str, most: u32| msg[key].as_f64().unwrap_or(0.0).clamp(0.0, f64::from(most));
        let (x, y) = (side("x", self.size.width), side("y", self.size.height));
        let zoom = self.page().map_or(1.0, |p| p.zoom);
        (x / zoom, y / zoom)
    }

    /// One finger: a tap, or scrolling with everything that comes with it.
    async fn touch(&mut self, msg: &Value) {
        let (kind, down) = match msg["t"].as_str().unwrap_or("") {
            "start" => ("touchStart", true),
            "move" => ("touchMove", true),
            "end" => ("touchEnd", false),
            _ => ("touchCancel", false),
        };
        let (x, y) = self.place(msg);
        // When the finger moved, not when we heard of it: a flick must keep
        // its speed over an uneven connection.
        let theirs = msg["ts"].as_f64().unwrap_or(0.0) / 1000.0;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
        let Some(v) = self.viewer.as_mut() else { return };
        if kind == "touchStart" {
            v.clock = now - theirs - msg["late"].as_f64().unwrap_or(0.0) / 1000.0;
        }
        let when = (v.clock + theirs).min(now);
        let points = if down { json!([{ "x": x, "y": y }]) } else { json!([]) };
        self.tell_page("Input.dispatchTouchEvent", json!({ "type": kind, "touchPoints": points, "timestamp": when })).await;
    }

    /// Two fingers, told when they are done: the phone shows the zoom by
    /// itself until then. Passed on touch by touch, Chrome zooms several times
    /// as far as the fingers went.
    async fn pinch(&mut self, msg: &Value) {
        let height = f64::from(self.size.height);
        // Chrome puts two fingers above and below the place, further apart
        // for zooming out, and does nothing when they do not fit.
        let by = msg["by"].as_f64().unwrap_or(1.0).clamp((2.0 * FINGER / height).min(1.0), 5.0);
        let room = (FINGER / by.min(1.0)).min(height / 2.0);
        let at = json!({ "x": msg["x"], "y": msg["y"].as_f64().unwrap_or(0.0).clamp(room, height - room) });
        let (x, y) = self.place(&at);
        let pinch = json!({ "x": x, "y": y, "scaleFactor": by, "relativeSpeed": 8000, "gestureSourceType": "touch" });
        self.tell_page("Input.synthesizePinchGesture", pinch).await;
    }

    async fn key(&mut self, key: &str) {
        let (code, typed) = match key {
            "Backspace" => (8, ""),
            "Tab" => (9, ""),
            "Enter" => (13, "\r"),
            "Escape" => (27, ""),
            "ArrowLeft" => (37, ""),
            "ArrowUp" => (38, ""),
            "ArrowRight" => (39, ""),
            "ArrowDown" => (40, ""),
            _ => return,
        };
        let mut press = json!({
            "type": if typed.is_empty() { "rawKeyDown" } else { "keyDown" },
            "key": key, "code": key, "windowsVirtualKeyCode": code, "nativeVirtualKeyCode": code,
        });
        if !typed.is_empty() {
            press["text"] = json!(typed);
        }
        self.tell_page("Input.dispatchKeyEvent", press.clone()).await;
        press["type"] = json!("keyUp");
        if let Some(press) = press.as_object_mut() {
            press.remove("text");
        }
        self.tell_page("Input.dispatchKeyEvent", press).await;
    }

    /// Everything in the field that has the focus: the shortcut of the
    /// computer's keyboard, with its meaning said, as Chrome without a window
    /// does not know it on a Mac.
    async fn select_all(&mut self) {
        let mut press = json!({
            "type": "rawKeyDown", "key": "a", "code": "KeyA", "windowsVirtualKeyCode": 65,
            "modifiers": if cfg!(target_os = "macos") { 4 } else { 2 }, "commands": ["selectAll"],
        });
        self.tell_page("Input.dispatchKeyEvent", press.clone()).await;
        press["type"] = json!("keyUp");
        press["commands"] = json!([]);
        self.tell_page("Input.dispatchKeyEvent", press).await;
    }

    /// Forget every login, cookie and visited page of this tab. Bookmarks were
    /// kept on purpose, and stay.
    async fn wipe(&mut self) {
        self.forget_tabs();
        self.end().await;
        self.cookies.clear();
        match tokio::fs::remove_dir_all(&self.profile).await {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                self.trouble(&format!("Not everything could be removed: {e}. The folder is {}.", self.profile.display()));
            }
            _ => self.say(json!({ "ev": "note", "text": "Logins, cookies, history and tabs are gone. Bookmarks are still there." })),
        }
        self.say_state().await;
    }

    // --- to Chrome ---

    async fn tell_chrome(&mut self, method: &str, params: Value) {
        if let Some(chrome) = self.chrome.as_mut() {
            chrome.tell(None, method, params).await;
        }
    }

    async fn tell_session(&mut self, session: &str, method: &str, params: Value) {
        if let Some(chrome) = self.chrome.as_mut() {
            chrome.tell(Some(session), method, params).await;
        }
    }

    /// To the page on screen.
    async fn tell_page(&mut self, method: &str, params: Value) {
        if let Some(session) = self.page().map(|p| p.session.clone()) {
            self.tell_session(&session, method, params).await;
        }
    }

    /// Have the page on screen drawn for the phone. `all`: also say again what the
    /// phone cannot know: it just came, or the page did.
    async fn show_page(&mut self, all: bool) {
        if !self.viewer.as_ref().is_some_and(|v| v.sized) || self.page().is_none() {
            return;
        }
        let Size { width, height, scale } = self.size;
        let pixels = |side: u32| (f64::from(side) * scale).ceil() as u32;
        let quality = if self.viewer.as_ref().is_some_and(|v| v.coarse) { COARSE } else { FINE };
        if let Some(v) = self.viewer.as_mut() {
            v.next = None; // of another page, size or quality
        }
        self.tell_page("Emulation.setDeviceMetricsOverride", json!({ "width": width, "height": height, "deviceScaleFactor": scale, "mobile": true })).await;
        self.tell_page("Page.bringToFront", json!({})).await; // only a page in front is drawn
        let cast = json!({ "format": "jpeg", "quality": quality, "maxWidth": pixels(width), "maxHeight": pixels(height) });
        // Stopped first: started again while pictures are still on their way,
        // it waits for those forever.
        self.tell_page("Page.stopScreencast", json!({})).await;
        self.tell_page("Page.startScreencast", cast).await;
        if !all {
            return;
        }
        // First which tab it is: the phone forgets the one before with it.
        self.say_state().await;
        self.say_field();
        self.say_fields();
        if let Some(question) = self.page().and_then(|p| p.question.clone()) {
            self.say(question);
        }
    }

    fn say_field(&mut self) {
        let field = self.page().and_then(|p| p.field);
        self.say(json!({ "ev": "field", "on": field.is_some(), "password": field.is_some_and(|f| f.1) }));
    }

    fn say_fields(&mut self) {
        let Some(page) = self.page() else { return };
        let at: Vec<Value> = page.fields.iter().flat_map(|f| f.1.iter().cloned()).take(MOST_FIELDS).collect();
        self.say(json!({ "ev": "fields", "at": at }));
    }

    // --- from Chrome ---

    async fn happened(&mut self, mut event: Value) {
        let method = event["method"].take();
        let mut params = event["params"].take();
        let session = event["sessionId"].as_str().unwrap_or("");
        let shown = self.shown;
        let tab = self.tabs.iter_mut().find(|t| t.page.as_ref().is_some_and(|p| p.session == session));
        let on_screen = tab.as_ref().is_some_and(|t| t.id == shown);
        // Said of the page itself, not of a frame in it.
        let whole = tab.as_ref().is_some_and(|t| t.target.as_deref() == params["frameId"].as_str());
        let page = tab.and_then(|t| t.page.as_mut());
        match (method.as_str().unwrap_or(""), page) {
            ("Page.screencastFrame", Some(page)) => {
                page.zoom = params["metadata"]["pageScaleFactor"].as_f64().filter(|z| *z > 0.0).unwrap_or(1.0);
                let (zoom, show) = (page.zoom, on_screen && !page.blank);
                // At once, whatever the phone does: with two unanswered, Chrome
                // drops the next one, and it may be the last for a long time.
                self.tell_session(session, "Page.screencastFrameAck", json!({ "sessionId": params["sessionId"] })).await;
                if let (true, Value::String(jpeg)) = (show, params["data"].take()) {
                    self.picture(Picture { jpeg, zoom });
                }
            }
            ("Target.attachedToTarget", _) => self.page_opened(&params).await,
            ("Target.detachedFromTarget", _) => self.page_closed(params["sessionId"].as_str().unwrap_or("")).await,
            ("Target.targetInfoChanged", _) => {
                // Another address or title. For the tab on screen `ways` reads
                // them again: Chrome does not say every title.
                let info = &params["targetInfo"];
                let known = self.tabs.iter_mut().find(|t| t.page.is_some() && t.target.as_deref() == info["targetId"].as_str());
                if let Some(tab) = known {
                    if let Some(url) = info["url"].as_str().filter(|url| url.starts_with("http")) {
                        tab.url = url.to_string();
                        // Without a title Chrome gives the address.
                        let title = info["title"].as_str().unwrap_or("");
                        let address = title.contains(['/', '.', ':']) && url.contains(title.trim_end_matches('/'));
                        tab.title = if address { "" } else { title }.to_string();
                    }
                    self.say_soon();
                }
            }
            ("Target.targetCrashed", _) => {
                let crashed = self.tabs.iter().find(|t| t.target.as_deref() == params["targetId"].as_str()).map(|t| t.id);
                match crashed {
                    Some(id) if id != shown => self.sleep(id).await, // opened again when it is shown
                    _ => self.trouble("This page crashed. Load it again."),
                }
            }
            ("Browser.downloadWillBegin", _) => {
                self.trouble("Files are not downloaded in this tab. Get this one on the computer itself.");
                // The first address was the file: no page follows.
                if self.page().is_some_and(|p| std::mem::take(&mut p.blank)) {
                    self.show_page(false).await;
                }
            }
            ("Page.frameStartedLoading", Some(page)) if whole => {
                page.loading = true;
                self.say_soon();
            }
            ("Page.frameStoppedLoading", Some(page)) if whole => {
                page.loading = false;
                self.say_soon();
            }
            ("Page.frameNavigated", Some(page)) if params["frame"]["parentId"].is_null() => {
                // Another document: its fields are not there any more.
                page.blank &= params["frame"]["url"] == json!(BLANK);
                page.list = None;
                let fields = !std::mem::take(&mut page.fields).is_empty();
                if page.field.take().is_some() && on_screen {
                    self.say_field();
                }
                if fields && on_screen {
                    self.say_fields();
                }
                self.say_soon();
            }
            ("Runtime.executionContextDestroyed", Some(page)) => {
                // A frame of the page is gone, and its fields with it.
                let world = params["executionContextId"].as_i64().unwrap_or(0);
                let fields = page.fields.len();
                page.fields.retain(|f| f.0 != world);
                let fewer = page.fields.len() != fields;
                let focus = page.field.is_some_and(|f| f.0 == world);
                if focus {
                    page.field = None;
                }
                if focus && on_screen {
                    self.say_field();
                }
                if fewer && on_screen {
                    self.say_fields();
                }
            }
            ("Page.javascriptDialogOpening", Some(page)) => {
                let text: String = params["message"].as_str().unwrap_or("").chars().take(4000).collect();
                page.question = Some(json!({ "ev": "ask", "kind": params["type"], "text": text, "value": params["defaultPrompt"] }));
                if let Some(question) = page.question.clone().filter(|_| on_screen) {
                    self.say(question);
                }
            }
            ("Page.javascriptDialogClosed", Some(page)) => {
                // Answered by the phone, or gone with its page.
                if page.question.take().is_some() && on_screen {
                    self.say(json!({ "ev": "asked" }));
                }
            }
            ("Page.fileChooserOpened", Some(_)) => self.trouble("Files cannot be chosen in this tab."),
            ("Runtime.bindingCalled", Some(_)) if params["name"] == json!(TELL) => self.told(&params, session, on_screen),
            _ => {}
        }
    }

    /// Sent now, or when the phone has drawn the ones before it. Until then a
    /// newer one takes its place, so a slow connection shows fewer pictures,
    /// not late ones, and always the last.
    fn picture(&mut self, picture: Picture) {
        let Some(v) = self.viewer.as_mut() else { return };
        if v.unseen.len() < ON_THE_WAY {
            self.send_picture(picture);
        } else {
            v.next = Some(picture);
        }
    }

    fn send_picture(&mut self, Picture { jpeg, zoom }: Picture) {
        let Some(v) = self.viewer.as_mut() else { return };
        let Ok(jpeg) = base64::engine::general_purpose::STANDARD.decode(jpeg) else { return };
        // Said with the first picture that shows it.
        if v.zoom != zoom {
            v.zoom = zoom;
            v.say(text(json!({ "ev": "zoom", "at": zoom })));
        }
        v.unseen.push_back(Instant::now());
        self.send(Message::Binary(Bytes::from(jpeg)));
    }

    /// What `webtab.js` reports from a page.
    fn told(&mut self, params: &Value, session: &str, on_screen: bool) {
        let Ok(mut told) = serde_json::from_str::<Value>(params["payload"].as_str().unwrap_or("")) else { return };
        let world = params["executionContextId"].as_i64().unwrap_or(0);
        let Some(page) = self.tabs.iter_mut().filter_map(|t| t.page.as_mut()).find(|p| p.session == session) else { return };
        if let Some(on) = told["focus"].as_bool() {
            // Every frame speaks for itself: "no field any more" counts from
            // the frame that had it.
            if !on && page.field.is_some_and(|f| f.0 != world) {
                return;
            }
            page.field = on.then_some((world, told["password"] == json!(true)));
            if on_screen {
                self.say_field();
            }
        } else if let Value::Array(at) = told["fields"].take() {
            page.fields.retain(|f| f.0 != world);
            page.fields.push((world, at.into_iter().take(MOST_FIELDS).collect()));
            if on_screen {
                self.say_fields();
            }
        } else if told["select"].is_array() && on_screen {
            page.list = Some(world);
            self.say(json!({ "ev": "list", "options": told["select"].take(), "at": told["at"] }));
        }
    }

    /// A page came, by us or by another page: make it ready, then let it go on.
    async fn page_opened(&mut self, params: &Value) {
        let (Some(session), Some(target)) = (params["sessionId"].as_str(), params["targetInfo"]["targetId"].as_str()) else { return };
        if let Some(i) = self.unwanted.iter().position(|t| t == target) {
            self.unwanted.swap_remove(i);
            return self.tell_chrome("Target.closeTarget", json!({ "targetId": target })).await;
        }
        let ours = self.tabs.iter().find(|t| t.target.as_deref() == Some(target)).map(|t| (t.id, t.url.clone()));
        let (id, first, from) = match ours {
            Some((id, url)) => (id, Some(url), None),
            None => {
                // Opened by a page: a tab of its own, next to that one.
                let by = params["targetInfo"]["openerId"].as_str();
                let from = self.tabs.iter().find(|t| by.is_some() && t.target.as_deref() == by).map_or(self.shown, |t| t.id);
                (self.add_tab(Some(from)), None, Some(from))
            }
        };
        let agent = self.chrome.as_ref().map(|c| c.user_agent.clone()).unwrap_or_default();
        if let Some(tab) = self.tab_of(id) {
            tab.target = Some(target.to_string());
            tab.page = Some(Page {
                blank: first.is_some(),
                session: session.to_string(),
                loading: true,
                zoom: 1.0,
                field: None,
                fields: Vec::new(),
                list: None,
                question: None,
            });
        }
        let ready = [
            ("Page.enable", json!({})),
            ("Runtime.enable", json!({})), // or the binding stays silent
            ("Runtime.addBinding", json!({ "name": TELL, "executionContextName": WORLD })),
            ("Page.addScriptToEvaluateOnNewDocument", json!({ "source": SCRIPT, "worldName": WORLD, "runImmediately": true })),
            ("Page.setInterceptFileChooserDialog", json!({ "enabled": true })),
            ("Emulation.setUserAgentOverride", json!({ "userAgent": agent })),
            ("Emulation.setTouchEmulationEnabled", json!({ "enabled": true, "maxTouchPoints": 5 })),
            ("Emulation.setFocusEmulationEnabled", json!({ "enabled": id == self.shown })),
        ];
        for (method, params) in ready {
            self.tell_session(session, method, params).await;
        }
        if from == Some(self.shown) {
            self.show(id).await; // opened by the page one looks at
        } else if id == self.shown {
            self.show_page(true).await;
        } else {
            self.say_soon();
        }
        self.tell_session(session, "Runtime.runIfWaitingForDebugger", json!({})).await;
        if let Some(url) = first {
            self.tell_session(session, "Page.navigate", json!({ "url": url })).await;
        }
        self.trim().await;
    }

    /// A page closed itself, as a login window does when it is done.
    async fn page_closed(&mut self, session: &str) {
        let closed = self.tabs.iter_mut().find(|t| t.page.as_ref().is_some_and(|p| p.session == session));
        let Some(tab) = closed else { return };
        tab.page = None;
        tab.target = None;
        let id = tab.id;
        self.close_tab(id).await;
    }
}

fn text(what: Value) -> Message {
    Message::Text(what.to_string().into())
}

/// A cookie that ends with the browser, in the form that sets it again.
fn kept_cookie(cookie: &Value) -> Option<Value> {
    if cookie["session"] != json!(true) {
        return None;
    }
    let domain = cookie["domain"].as_str()?;
    let mut kept = json!({});
    for key in ["name", "value", "path", "secure", "httpOnly", "sameSite", "priority", "sourceScheme", "sourcePort", "partitionKey"] {
        if !cookie[key].is_null() {
            kept[key] = cookie[key].clone();
        }
    }
    if domain.starts_with('.') {
        kept["domain"] = json!(domain);
    } else {
        // For that host alone: said by an address instead of a domain.
        let scheme = if cookie["secure"] == json!(true) { "https" } else { "http" };
        kept["url"] = json!(format!("{scheme}://{domain}{}", cookie["path"].as_str().unwrap_or("/")));
    }
    Some(kept)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_web_addresses_are_opened() {
        for (typed, opened) in [
            ("https://gitlab.example.com/a/b/-/merge_requests/12?x=1#note", "https://gitlab.example.com/a/b/-/merge_requests/12?x=1#note"),
            ("HTTP://Example.com", "HTTP://Example.com"),
            ("  gitlab.example.com/a  ", "https://gitlab.example.com/a"),
            ("gitlab.example.com:8443/a", "https://gitlab.example.com:8443/a"),
            ("localhost:3000", "http://localhost:3000"),
            ("localhost", "http://localhost"),
            ("10.8.0.4/x", "http://10.8.0.4/x"),
            ("[::1]:8080/x", "http://[::1]:8080/x"),
            ("intranet/wiki", "http://intranet/wiki"),
            ("bücher.example", "https://bücher.example"),
        ] {
            assert_eq!(address(typed).as_deref(), Some(opened), "{typed}");
        }
        for typed in [
            "",
            "   ",
            "file:///etc/hosts",
            "/etc/hosts",
            "//example.com",
            "https://",
            "https:///etc/hosts",
            "chrome://settings",
            "about:blank",
            "javascript:alert(1)",
            "JavaScript:alert(1)",
            "data:text/html,hi",
            "view-source:https://example.com",
            "mailto:me@example.com",
            "user:secret@example.com",
            "how do I exit vim",
            "https://example.com/\nHost: x",
            "localhost:0",
            "localhost:99999",
            "[nope]:80",
            "...",
        ] {
            assert_eq!(address(typed), None, "{typed}");
        }
        assert_eq!(address(&format!("https://example.com/{}", "a".repeat(9000))), None);
    }

    #[test]
    fn a_login_without_an_end_is_kept_over_a_restart() {
        let login = json!({
            "name": "sid", "value": "abc", "domain": "gitlab.example.com", "path": "/", "expires": -1,
            "size": 6, "httpOnly": true, "secure": true, "session": true, "sameSite": "Lax",
        });
        let kept = json!({
            "name": "sid", "value": "abc", "path": "/", "httpOnly": true, "secure": true, "sameSite": "Lax",
            "url": "https://gitlab.example.com/",
        });
        assert_eq!(kept_cookie(&login), Some(kept));
        // For all hosts of a domain, it stays so.
        let mut wide = login.clone();
        wide["domain"] = json!(".example.com");
        let kept = kept_cookie(&wide).unwrap();
        assert_eq!((&kept["domain"], &kept["url"]), (&json!(".example.com"), &Value::Null));
        // One with an end is in the profile already.
        let mut lasting = login;
        lasting["session"] = json!(false);
        assert_eq!(kept_cookie(&lasting), None);
    }

    #[test]
    fn a_size_is_never_out_of_bounds() {
        let size = |msg| Size::from(&msg);
        assert_eq!(size(json!({ "w": 390, "h": 700.5, "dpr": 3 })), Size { width: 390, height: 700, scale: 2.0 });
        assert_eq!(size(json!({ "w": 1e9, "h": -5 })), Size { width: 2000, height: 160, scale: 1.0 });
        assert_eq!(size(json!({ "w": "x" })), Size { width: 160, height: 160, scale: 1.0 });
    }

    /// A folder with a "browser" in it that is a small shell script.
    fn stand_in(name: &str, script: &str) -> (PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("playdown-remote-test-webtab-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("browser");
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        (dir, path)
    }

    #[tokio::test]
    async fn chrome_is_driven_over_two_pipes_and_ends_with_them() {
        use std::os::unix::fs::PermissionsExt;
        // Says everything back that it hears: an answer to every question.
        // It hears nothing any more when our end of the pipe is closed.
        let (dir, browser) = stand_in("echo", "exec cat <&3 >&4");
        let profile = dir.join("deep/profile");
        let mut chrome = Chrome::start(&browser, &profile).await.unwrap();
        assert_eq!(std::fs::metadata(&profile).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(chrome.ask_within(ANSWER_WITHIN, "Any.thing", json!({})).await, Some(Value::Null));
        // Larger than a pipe holds at once.
        let long = "x".repeat(300_000);
        assert_eq!(chrome.ask_within(ANSWER_WITHIN, "Any.thing", json!({ "long": long })).await, Some(Value::Null));
        let started = Instant::now();
        chrome.end().await;
        assert!(started.elapsed() < END_WITHIN, "it ended by itself, and was not killed");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_browser_that_ends_at_once_is_said_at_once() {
        let (dir, browser) = stand_in("gone", "exit 1");
        let started = Instant::now();
        let why = Chrome::start(&browser, &dir.join("profile")).await.err().unwrap();
        assert!(why.contains("did not start"), "{why}");
        assert!(started.elapsed() < Duration::from_secs(5));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A Chrome that only knows which pages there are. `asked` gets everything
    /// it was told; what it says itself is `said` by the test.
    struct Fake {
        keeper: Keeper,
        phone: mpsc::Receiver<Message>,
        asked: Arc<Mutex<Vec<Value>>>,
        said: mpsc::UnboundedSender<Value>,
        dir: PathBuf,
    }

    impl Fake {
        async fn new(name: &str) -> Fake {
            let (dir, sleeper) = stand_in(name, "exec cat");
            let (to, mut orders) = pipe::pipe().unwrap();
            let (said, events) = mpsc::unbounded_channel();
            let waiting = Waiting::default();
            let asked: Arc<Mutex<Vec<Value>>> = Arc::default();
            let (answers, all, says) = (waiting.clone(), asked.clone(), said.clone());
            tokio::spawn(async move {
                let (mut buf, mut made) = (Vec::new(), 0);
                while matches!(orders.read_buf(&mut buf).await, Ok(n) if n > 0) {
                    while let Some(end) = buf.iter().position(|b| *b == 0) {
                        let line: Vec<u8> = buf.drain(..=end).collect();
                        let order: Value = serde_json::from_slice(&line[..end]).unwrap();
                        let mut answer = json!({});
                        match order["method"].as_str().unwrap() {
                            "Target.createTarget" => {
                                made += 1;
                                answer = json!({ "targetId": format!("page{made}") });
                                let _ = says.send(came(&format!("page{made}"), Value::Null));
                            }
                            "Page.getNavigationHistory" => answer = json!({ "currentIndex": 0, "entries": [{ "id": 1, "url": BLANK }] }),
                            _ => {}
                        }
                        let id = order["id"].as_u64().unwrap();
                        all.lock().unwrap().push(order);
                        if let Some(waits) = answers.lock().unwrap().remove(&id) {
                            let _ = waits.send(answer);
                        }
                    }
                }
            });
            let child = tokio::process::Command::new(sleeper).stdin(Stdio::piped()).stdout(Stdio::null()).kill_on_drop(true).spawn().unwrap();
            let mut keeper = Keeper::new(dir.join("web-profile"), Some(dir.join("no-browser")));
            keeper.chrome = Some(Chrome { child, to, next: 0, waiting, events, user_agent: String::new() });
            let (out, phone) = mpsc::channel(4096);
            keeper.joined(1, out).await;
            let mut fake = Fake { keeper, phone, asked, said, dir };
            fake.phone(json!({ "op": "size", "w": 390, "h": 700, "dpr": 2 })).await;
            fake
        }

        /// The phone says something, and Chrome what follows from it.
        async fn phone(&mut self, msg: Value) {
            self.keeper.heard(msg).await;
            self.settle().await;
        }

        async fn settle(&mut self) {
            while let Some(chrome) = self.keeper.chrome.as_mut() {
                // Answered when it has heard everything before it.
                chrome.ask_within(ANSWER_WITHIN, "Browser.getVersion", json!({})).await;
                let Ok(event) = chrome.events.try_recv() else { break };
                self.keeper.happened(event).await;
            }
            if self.keeper.say_at.is_some() {
                self.keeper.say_state().await;
            }
        }

        async fn chrome(&mut self, event: Value) {
            self.said.send(event).unwrap();
            self.settle().await;
        }

        /// The last thing of a kind the phone was told.
        fn last(&mut self, kind: &str) -> Value {
            let mut last = Value::Null;
            while let Ok(message) = self.phone.try_recv() {
                let Message::Text(text) = message else { continue };
                let said: Value = serde_json::from_str(text.as_str()).unwrap();
                if said["ev"] == kind {
                    last = said;
                }
            }
            last
        }

        /// What Chrome was told since the last time, by its name.
        fn told(&self, method: &str) -> Vec<Value> {
            std::mem::take(&mut *self.asked.lock().unwrap()).into_iter().filter(|o| o["method"] == method).map(|o| o["params"].clone()).collect()
        }

        fn urls(&self) -> Vec<&str> {
            self.keeper.tabs.iter().map(|t| t.url.as_str()).collect()
        }

        fn awake(&self) -> Vec<bool> {
            self.keeper.tabs.iter().map(|t| t.page.is_some()).collect()
        }

        fn at(&self, i: usize) -> u64 {
            self.keeper.tabs[i].id
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn came(target: &str, opener: Value) -> Value {
        json!({ "method": "Target.attachedToTarget", "params": { "sessionId": format!("to-{target}"), "targetInfo": { "targetId": target, "url": "", "openerId": opener } } })
    }

    fn gone(target: &str) -> Value {
        json!({ "method": "Target.detachedFromTarget", "params": { "sessionId": format!("to-{target}") } })
    }

    #[tokio::test]
    async fn every_link_from_outside_gets_a_tab_and_none_is_opened_twice() {
        let mut f = Fake::new("apart").await;
        assert_eq!(f.last("state")["open"], json!(false));
        // The new tab that is there takes the first one.
        f.phone(json!({ "op": "open", "url": "https://a.example/", "apart": true })).await;
        f.phone(json!({ "op": "open", "url": "https://b.example/1", "apart": true })).await;
        assert_eq!(f.urls(), ["https://a.example/", "https://b.example/1"]);
        let state = f.last("state");
        assert_eq!((&state["url"], &state["tab"]), (&json!("https://b.example/1"), &json!(f.at(1))));
        assert_eq!(state["tabs"].as_array().unwrap().len(), 2);
        f.phone(json!({ "op": "open", "url": "a.example", "apart": true })).await;
        assert_eq!(f.last("state")["tab"], json!(f.at(0)));
        assert_eq!(f.urls().len(), 2);
        // Typed in the tab, it goes to the page that is there.
        f.told("");
        f.phone(json!({ "op": "open", "url": "c.example" })).await;
        assert_eq!(f.told("Page.navigate"), [json!({ "url": "https://c.example" })]);
        assert_eq!(f.urls().len(), 2);
    }

    #[tokio::test]
    async fn one_new_tab_is_enough_and_closing_the_last_ends_the_browser() {
        let mut f = Fake::new("last").await;
        f.phone(json!({ "op": "open", "url": "a.example" })).await;
        f.phone(json!({ "op": "tab_new" })).await;
        f.phone(json!({ "op": "tab_new" })).await;
        assert_eq!(f.urls(), ["https://a.example", ""]);
        assert_eq!(f.last("state")["open"], json!(false));
        // Closed: back to the one before.
        f.phone(json!({ "op": "tab_close", "id": f.at(1) })).await;
        assert_eq!(f.last("state")["url"], json!("https://a.example"));
        assert!(f.keeper.chrome.is_some());
        f.phone(json!({ "op": "tab_close", "id": f.at(0) })).await;
        assert_eq!(f.urls(), [""]);
        assert!(f.keeper.chrome.is_none());
        let state = f.last("state");
        assert_eq!((&state["open"], state["tabs"].as_array().unwrap().len()), (&json!(false), 1));
        // A tab that is not there.
        f.phone(json!({ "op": "tab_close", "id": 999 })).await;
        f.phone(json!({ "op": "tab_show", "id": 999 })).await;
        assert_eq!(f.urls(), [""]);
    }

    #[tokio::test]
    async fn a_page_opened_by_a_page_goes_back_to_it() {
        let mut f = Fake::new("opened").await;
        f.phone(json!({ "op": "open", "url": "a.example" })).await;
        f.phone(json!({ "op": "open", "url": "z.example", "apart": true })).await;
        f.phone(json!({ "op": "tab_show", "id": f.at(0) })).await;
        f.chrome(came("login", json!("page1"))).await;
        // Next to its opener, on screen, and "back" leads there.
        assert_eq!(f.keeper.tabs.iter().map(|t| t.target.as_deref().unwrap()).collect::<Vec<_>>(), ["page1", "login", "page2"]);
        let state = f.last("state");
        assert_eq!((&state["tab"], &state["back"]), (&json!(f.at(1)), &json!(true)));
        f.told("");
        f.phone(json!({ "op": "back" })).await;
        assert_eq!(f.told("Target.closeTarget"), [json!({ "targetId": "login" })]);
        assert_eq!((f.last("state")["url"].clone(), f.urls().len()), (json!("https://a.example"), 2));
        // Or it closes itself, as a login window does.
        f.chrome(came("again", json!("page1"))).await;
        assert_eq!(f.urls().len(), 3);
        f.chrome(gone("again")).await;
        assert_eq!((f.last("state")["url"].clone(), f.urls().len()), (json!("https://a.example"), 2));
        // One opened by a page out of sight does not push itself in front.
        f.chrome(came("other", json!("page2"))).await;
        assert_eq!((f.last("state")["url"].clone(), f.urls().len()), (json!("https://a.example"), 3));
    }

    #[tokio::test]
    async fn only_so_many_pages_are_awake() {
        let mut f = Fake::new("sleep").await;
        for i in 0..MOST_PAGES + 2 {
            f.phone(json!({ "op": "open", "url": format!("https://example.com/{i}"), "apart": true })).await;
        }
        assert_eq!(f.keeper.tabs.len(), MOST_PAGES + 2);
        assert_eq!(f.awake(), [vec![false; 2], vec![true; MOST_PAGES]].concat());
        // Shown again it is opened again, and the next oldest one sleeps.
        f.told("");
        f.phone(json!({ "op": "tab_show", "id": f.at(0) })).await;
        assert_eq!(f.told("Page.navigate"), [json!({ "url": "https://example.com/0" })]);
        assert_eq!(f.awake(), [vec![true, false, false], vec![true; MOST_PAGES - 1]].concat());
        assert_eq!(f.last("state")["asleep"], json!(false));

        // Closed to rest, every tab sleeps; the phone is back where it was.
        f.keeper.end().await;
        assert_eq!(f.awake(), vec![false; MOST_PAGES + 2]);
        f.keeper.say_state().await;
        let state = f.last("state");
        assert_eq!((&state["open"], &state["asleep"], &state["url"]), (&json!(true), &json!(true), &json!("https://example.com/0")));
        // No browser to open it with: said, and the tab is still there.
        f.phone(json!({ "op": "reload" })).await;
        assert_eq!(f.last("err")["text"], json!(NO_BROWSER));
        assert_eq!(f.urls()[0], "https://example.com/0");
        for i in 0..MOST_TABS + 3 {
            f.phone(json!({ "op": "open", "url": format!("https://more.example/{i}"), "apart": true })).await;
        }
        f.keeper.trim().await;
        assert_eq!(f.keeper.tabs.len(), MOST_TABS);
    }

    #[tokio::test]
    async fn a_tab_closed_before_its_page_came_stays_closed() {
        let mut f = Fake::new("early").await;
        f.phone(json!({ "op": "open", "url": "a.example" })).await;
        // Said in one go, before Chrome's side of it is heard.
        f.keeper.heard(json!({ "op": "open", "url": "b.example", "apart": true })).await;
        f.keeper.heard(json!({ "op": "tab_close", "id": f.at(1) })).await;
        f.settle().await;
        assert_eq!(f.urls(), ["https://a.example"]);
        assert_eq!(f.told("Target.closeTarget"), [json!({ "targetId": "page2" })]);
        assert!(f.keeper.unwanted.is_empty());
    }

    #[tokio::test]
    async fn the_phone_knows_the_fields_of_the_page_on_screen() {
        let mut f = Fake::new("fields").await;
        let told = |target: &str, world: u32, what: Value| {
            json!({ "method": "Runtime.bindingCalled", "sessionId": format!("to-{target}"), "params": { "name": TELL, "executionContextId": world, "payload": what.to_string() } })
        };
        f.phone(json!({ "op": "open", "url": "a.example" })).await;
        f.phone(json!({ "op": "open", "url": "b.example", "apart": true })).await;
        f.chrome(told("page2", 1, json!({ "fields": [[1, 2, 3, 4, 0]] }))).await;
        f.chrome(told("page2", 7, json!({ "fields": [[5, 6, 7, 8, 1]] }))).await; // a frame in it
        assert_eq!(f.last("fields")["at"], json!([[1, 2, 3, 4, 0], [5, 6, 7, 8, 1]]));
        // Not of a page out of sight, until it is shown.
        f.chrome(told("page1", 1, json!({ "fields": [[9, 9, 9, 9, 0]] }))).await;
        assert_eq!(f.last("fields"), Value::Null);
        f.phone(json!({ "op": "tab_show", "id": f.at(0) })).await;
        assert_eq!(f.last("fields")["at"], json!([[9, 9, 9, 9, 0]]));
        f.phone(json!({ "op": "tab_show", "id": f.at(1) })).await;
        // Another document: nothing of the last one is left.
        f.chrome(json!({ "method": "Page.frameNavigated", "sessionId": "to-page2", "params": { "frame": { "url": "https://b.example/2" } } })).await;
        assert_eq!(f.last("fields")["at"], json!([]));
        f.chrome(told("page2", 1, json!({ "fields": [[1, 2, 3, 4, 0]] }))).await;
        f.chrome(told("page2", 7, json!({ "fields": [[5, 6, 7, 8, 1]] }))).await;
        // The frame goes, and the focus that was in it.
        f.chrome(told("page2", 7, json!({ "focus": true, "password": true }))).await;
        assert_eq!(f.last("field"), json!({ "ev": "field", "on": true, "password": true }));
        f.chrome(json!({ "method": "Runtime.executionContextDestroyed", "sessionId": "to-page2", "params": { "executionContextId": 7 } })).await;
        assert_eq!(f.last("fields")["at"], json!([[1, 2, 3, 4, 0]]));
        assert_eq!(f.keeper.page().unwrap().field, None);
    }

    #[tokio::test]
    async fn bookmarks_go_to_the_phone_and_survive_clearing() {
        let mut f = Fake::new("marks").await;
        assert_eq!(f.last("marks")["list"], json!([]));
        f.phone(json!({ "op": "mark", "url": "gitlab.example.com", "title": "GitLab" })).await;
        let kept = json!([{ "url": "https://gitlab.example.com", "title": "GitLab" }]);
        assert_eq!(f.last("marks")["list"], kept);
        f.phone(json!({ "op": "mark", "url": "javascript:alert(1)", "title": "x" })).await;
        assert!(f.last("err")["text"].as_str().unwrap().contains("not a web address"));
        f.phone(json!({ "op": "wipe" })).await;
        let (out, phone) = mpsc::channel(64);
        f.phone = phone;
        f.keeper.joined(2, out).await;
        assert_eq!(f.last("marks")["list"], kept);
        f.phone(json!({ "op": "unmark", "url": "https://gitlab.example.com" })).await;
        assert_eq!(f.last("marks")["list"], json!([]));
    }
}
