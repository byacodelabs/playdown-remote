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
/// Pages open at once: a page can open another (a login window), and "back"
/// closes it again.
const MOST_PAGES: usize = 6;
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

struct Page {
    /// Still the empty page it was made as: not worth a picture.
    blank: bool,
    /// Chrome's name for the page, and for our connection to it.
    target: String,
    session: String,
    url: String,
    title: String,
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
    /// The one on screen is the last.
    pages: Vec<Page>,
    viewer: Option<Viewer>,
    size: Size,
    /// Cookies that end with the browser. Kept here, in memory only, so that
    /// closing Chrome to free memory does not log anyone out.
    cookies: Vec<Value>,
    /// The page that was open when Chrome was closed to rest.
    last: Option<String>,
    /// Where the page that is being made goes first.
    first: Option<String>,
    close_at: Option<Instant>,
    say_at: Option<Instant>,
}

pub struct WebTab {
    to: mpsc::Sender<Order>,
}

impl WebTab {
    /// `named`: the browser to run instead of an installed one.
    pub fn new(profile: PathBuf, named: Option<PathBuf>) -> Self {
        let (to, orders) = mpsc::channel(256);
        let keeper = Keeper {
            profile,
            named,
            chrome: None,
            pages: Vec::new(),
            viewer: None,
            size: Size { width: 390, height: 700, scale: 2.0 },
            cookies: Vec::new(),
            last: None,
            first: None,
            close_at: None,
            say_at: None,
        };
        tokio::spawn(keeper.run(orders));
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
                        self.trouble("The browser on your computer closed by itself. Open the page again.");
                        self.say_state().await;
                    }
                },
                _ = at(self.say_at) => self.say_state().await,
                _ = at(self.close_at) => {
                    self.last = self.pages.last().map(|p| p.url.clone());
                    self.end().await;
                }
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
    }

    async fn left(&mut self) {
        self.viewer = None;
        self.say_at = None;
        self.tell_page("Page.stopScreencast", json!({})).await;
        self.close_at = self.chrome.is_some().then(|| Instant::now() + KEEP);
    }

    /// Close Chrome and wait until it is gone. The logins stay.
    async fn end(&mut self) {
        self.pages.clear();
        self.first = None;
        self.close_at = None;
        if let Some(mut chrome) = self.chrome.take() {
            if let Some(all) = chrome.ask_within(ANSWER_WITHIN, "Storage.getCookies", json!({})).await {
                self.cookies = all["cookies"].as_array().into_iter().flatten().filter_map(kept_cookie).collect();
            }
            chrome.end().await;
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

    /// Where the page on screen is, and where it can go.
    async fn say_state(&mut self) {
        self.say_at = None;
        if self.pages.is_empty() {
            return self.say(json!({ "ev": "state", "open": false }));
        }
        let (back, forward) = self.ways().await;
        let several = self.pages.len() > 1;
        let Some(page) = self.pages.last() else { return };
        self.say(json!({
            "ev": "state", "open": true, "url": page.url, "title": page.title, "loading": page.loading,
            "back": back.is_some() || several, "forward": forward.is_some(),
        }));
    }

    /// The page's own history: the entries before and after this one. Its
    /// address and title are read here too: Chrome does not say every title.
    async fn ways(&mut self) -> (Option<i64>, Option<i64>) {
        let (Some(chrome), Some(page)) = (self.chrome.as_mut(), self.pages.last_mut()) else { return (None, None) };
        // Answered by Chrome itself, also while the page is busy.
        let asked = chrome.ask_page(ANSWER_WITHIN, Some(&page.session), "Page.getNavigationHistory", json!({})).await;
        let Some(history) = asked else { return (None, None) };
        let at = history["currentIndex"].as_u64().unwrap_or(0) as usize;
        let now = &history["entries"][at];
        if let Some(url) = now["url"].as_str().filter(|url| !url.is_empty() && *url != BLANK) {
            page.url = url.to_string();
            page.title = now["title"].as_str().unwrap_or("").chars().take(200).collect();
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
                if first && self.pages.is_empty() {
                    if self.first.is_some() {
                        return; // a page was asked for already, and is on its way
                    }
                    match self.last.take() {
                        // Closed to rest: back to where it was.
                        Some(url) => self.open(&url).await,
                        None => self.say_state().await,
                    }
                } else {
                    self.show_page(first).await;
                }
            }
            "open" => self.open(msg["url"].as_str().unwrap_or("")).await,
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
                } else if self.pages.len() > 1 {
                    self.close_page(self.pages.len() - 1).await;
                }
            }
            "forward" => {
                if let (_, Some(entry)) = self.ways().await {
                    self.tell_page("Page.navigateToHistoryEntry", json!({ "entryId": entry })).await;
                }
            }
            "reload" => self.tell_page("Page.reload", json!({})).await,
            "stop" => self.tell_page("Page.stopLoading", json!({})).await,
            "answer" => {
                if let Some(page) = self.pages.last_mut() {
                    page.question = None;
                }
                let mut answer = json!({ "accept": msg["ok"] == json!(true) });
                if let Some(typed) = msg["text"].as_str() {
                    answer["promptText"] = json!(typed);
                }
                self.tell_page("Page.handleJavaScriptDialog", answer).await;
            }
            "pick" => {
                if let Some(world) = self.pages.last_mut().and_then(|p| p.list.take()) {
                    let pick = json!({
                        "functionDeclaration": "function (i) { playdownPick(i); }",
                        "executionContextId": world,
                        "arguments": [{ "value": msg["i"].as_i64().unwrap_or(-1) }],
                    });
                    self.tell_page("Runtime.callFunctionOn", pick).await;
                }
            }
            "close" => {
                self.last = None;
                self.end().await;
                self.say_state().await;
            }
            "wipe" => self.wipe().await,
            _ => {}
        }
    }

    async fn open(&mut self, typed: &str) {
        let Some(url) = address(typed) else {
            return self.trouble("That is not a web address. Try something like gitlab.example.com or localhost:3000.");
        };
        self.last = None;
        if self.chrome.is_none() {
            // Said before Chrome is up: it takes a moment.
            self.say(json!({ "ev": "state", "open": true, "url": url, "title": "", "loading": true, "back": false, "forward": false }));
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
        if self.pages.is_empty() {
            // Made ready first, then sent there (`page_opened`).
            self.first = Some(url);
            self.tell_chrome("Target.createTarget", json!({ "url": BLANK })).await;
        } else {
            self.tell_page("Page.navigate", json!({ "url": url })).await;
        }
    }

    /// A place in the picture as Chrome takes it: it multiplies by how far the
    /// page is zoomed in.
    fn place(&self, msg: &Value) -> (f64, f64) {
        let zoom = self.pages.last().map_or(1.0, |p| p.zoom);
        let side = |key: &str, most: u32| msg[key].as_f64().unwrap_or(0.0).clamp(0.0, f64::from(most));
        (side("x", self.size.width) / zoom, side("y", self.size.height) / zoom)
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

    /// Forget every login, cookie and visited page of this tab.
    async fn wipe(&mut self) {
        self.end().await;
        self.last = None;
        self.cookies.clear();
        match tokio::fs::remove_dir_all(&self.profile).await {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                self.trouble(&format!("Not everything could be removed: {e}. The folder is {}.", self.profile.display()));
            }
            _ => self.say(json!({ "ev": "note", "text": "Logins, cookies and history of this tab are gone." })),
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
        if let Some(session) = self.pages.last().map(|p| p.session.clone()) {
            self.tell_session(&session, method, params).await;
        }
    }

    async fn close_page(&mut self, i: usize) {
        if let Some(target) = self.pages.get(i).map(|p| p.target.clone()) {
            self.tell_chrome("Target.closeTarget", json!({ "targetId": target })).await;
        }
    }

    /// Have the last page drawn for the phone. `all`: also say again what the
    /// phone cannot know: it just came, or the page did.
    async fn show_page(&mut self, all: bool) {
        if !self.viewer.as_ref().is_some_and(|v| v.sized) || self.pages.is_empty() {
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
        self.say_field();
        self.say_fields();
        if let Some(question) = self.pages.last().and_then(|p| p.question.clone()) {
            self.say(question);
        }
        self.say_state().await;
    }

    fn say_field(&mut self) {
        let field = self.pages.last().and_then(|p| p.field);
        self.say(json!({ "ev": "field", "on": field.is_some(), "password": field.is_some_and(|f| f.1) }));
    }

    fn say_fields(&mut self) {
        let Some(page) = self.pages.last() else { return };
        let at: Vec<Value> = page.fields.iter().flat_map(|f| f.1.iter().cloned()).take(MOST_FIELDS).collect();
        self.say(json!({ "ev": "fields", "at": at }));
    }

    // --- from Chrome ---

    async fn happened(&mut self, mut event: Value) {
        let method = event["method"].take();
        let mut params = event["params"].take();
        let session = event["sessionId"].as_str().unwrap_or("");
        let on_screen = self.pages.last().is_some_and(|p| p.session == session);
        let page = self.pages.iter_mut().find(|p| p.session == session);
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
                // Another address or title: `ways` reads them.
                if self.pages.last().is_some_and(|p| params["targetInfo"]["targetId"] == json!(p.target)) {
                    self.say_soon();
                }
            }
            ("Target.targetCrashed", _) => self.trouble("This page crashed. Load it again."),
            ("Browser.downloadWillBegin", _) => {
                self.trouble("Files are not downloaded in this tab. Get this one on the computer itself.");
                // The first address was the file: no page follows.
                if self.pages.last_mut().is_some_and(|p| std::mem::take(&mut p.blank)) {
                    self.show_page(false).await;
                }
            }
            ("Page.frameStartedLoading", Some(page)) if params["frameId"] == json!(page.target) => {
                page.loading = true;
                self.say_soon();
            }
            ("Page.frameStoppedLoading", Some(page)) if params["frameId"] == json!(page.target) => {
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
        let Some(page) = self.pages.iter_mut().find(|p| p.session == session) else { return };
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
        self.tell_page("Page.stopScreencast", json!({})).await; // the page before it
        let agent = self.chrome.as_ref().map(|c| c.user_agent.clone()).unwrap_or_default();
        // The one we asked for has no page that opened it.
        let first = if params["targetInfo"]["openerId"].is_null() { self.first.take() } else { None };
        self.pages.push(Page {
            blank: first.is_some(),
            target: target.to_string(),
            session: session.to_string(),
            url: first.clone().unwrap_or_else(|| params["targetInfo"]["url"].as_str().unwrap_or("").to_string()),
            title: String::new(),
            loading: true,
            zoom: 1.0,
            field: None,
            fields: Vec::new(),
            list: None,
            question: None,
        });
        let ready = [
            ("Page.enable", json!({})),
            ("Runtime.enable", json!({})), // or the binding stays silent
            ("Runtime.addBinding", json!({ "name": TELL, "executionContextName": WORLD })),
            ("Page.addScriptToEvaluateOnNewDocument", json!({ "source": SCRIPT, "worldName": WORLD, "runImmediately": true })),
            ("Page.setInterceptFileChooserDialog", json!({ "enabled": true })),
            ("Emulation.setUserAgentOverride", json!({ "userAgent": agent })),
            ("Emulation.setTouchEmulationEnabled", json!({ "enabled": true, "maxTouchPoints": 5 })),
            ("Emulation.setFocusEmulationEnabled", json!({ "enabled": true })),
        ];
        for (method, params) in ready {
            self.tell_page(method, params).await;
        }
        self.show_page(true).await;
        self.tell_page("Runtime.runIfWaitingForDebugger", json!({})).await;
        if let Some(url) = first {
            self.tell_page("Page.navigate", json!({ "url": url })).await;
        }
        if self.pages.len() > MOST_PAGES {
            self.close_page(0).await;
        }
    }

    async fn page_closed(&mut self, session: &str) {
        let Some(i) = self.pages.iter().position(|p| p.session == session) else { return };
        let on_screen = i + 1 == self.pages.len();
        self.pages.remove(i);
        if self.pages.is_empty() {
            // The last one closed itself: nothing is left to show.
            self.end().await;
            self.say_state().await;
        } else if on_screen {
            self.show_page(true).await;
        }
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
}
