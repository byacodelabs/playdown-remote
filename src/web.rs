//! Web server: token-gated WebSocket bridge + embedded mobile terminal page.
//! Everything is served from the binary — no CDN, no external requests.
//!
//! Two ways in. The link of this run carries a token and works on every
//! address. A paired device carries a cookie instead, which is taken only from
//! requests that came through the HTTPS address (Tailscale Serve on this
//! computer).

use crate::bridge::Hub;
use crate::control::{Asked, Control, Decision, Paired};
use crate::devices::{Access, DeviceInfo, Kind, Standing};
use crate::webtab::{self, WebTab};
use crate::{download, listing, quiet, shape, tunnel};
use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, DefaultBodyLimit, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::serve::ListenerExt;
use axum::Router;
use serde_json::json;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

const PAGE: &str = include_str!("page.html");
const XTERM_JS: &str = include_str!("../assets/xterm.js");
const XTERM_CSS: &str = include_str!("../assets/xterm.css");
const FIT_JS: &str = include_str!("../assets/addon-fit.js");
const WEBGL_JS: &str = include_str!("../assets/addon-webgl.js");
// What makes the page an app on the home screen: its description, the script
// that keeps a copy of the page on the phone, and the icons.
const MANIFEST: &str = include_str!("../assets/manifest.webmanifest");
const SW_JS: &str = include_str!("sw.js");
const ICON_180: &[u8] = include_bytes!("../assets/icons/icon-180.png");
const ICON_192: &[u8] = include_bytes!("../assets/icons/icon-192.png");
const ICON_512: &[u8] = include_bytes!("../assets/icons/icon-512.png");
const ICON_MASKABLE: &[u8] = include_bytes!("../assets/icons/icon-maskable-512.png");

/// The cookie of a paired device. `__Host-` makes the browser hold it to this
/// host over HTTPS only, whatever the attributes say.
const COOKIE: &str = "__Host-playdown_device";
/// What an app can expect of this companion, in `/info` and in `hello`.
/// 1: pairing by token, and the terminal and chat messages the page uses.
/// 2: also `rpc` (Playdown's file and meter commands, answered by
///    `rpc_result`), `workspaces`, and terminal output only for the sessions
///    a connection attached.
/// 3: also chat sync v2: `ui_attach` with `v` and `have` goes to Playdown as
///    the app sent it, `ui_page` (older turns), and the `ui_page` and
///    `ui_ack` events. Whether the turns carry `ix` and `h` is Playdown's to
///    say, not ours: an app checks the turns, not this number.
/// 4: also an app can remove itself (`POST /unpair`, or `{"op":"unpair"}`),
///    is told where to find this computer now (`addrs` in `hello`, in `/info`
///    asked with its token, and in the answer to `/pair`), and is told why
///    its connection closes (`{"ev":"bye","why"}`).
/// 5: also `hello` says whether Playdown is there (`playdown`) and where the
///    person's home folder is (`home`); `{"ev":"playdown","up"}` when the
///    bridge comes up or goes down (the lists of a Playdown that went away are
///    not replayed); `rpc` `list_dir`; a `ui_history` with `cwd` from a device
///    that may look only is answered here with an `error`.
/// 6: also `{"op":"detach","id"}`: the connection stops getting that
///    terminal's output, and when no connection shows it any more Playdown
///    is told (`detach`), so the "in use on another device" cover over it
///    goes. A
///    `scrollback` goes only to the connection whose `attach` asked for it,
///    not to every connection showing that terminal. `attach` may carry
///    `redraw` (bool), passed on to Playdown.
/// 7: also `GET /tunnel`: a connection made from this computer, for the
///    app's browser (see `tunnel.rs`).
/// 8: also `GET /file`: a file of this computer as it is, any size, for an
///    app to keep (see `download.rs`).
/// 9: also `GET /files`: every file of a folder with its version, for an app
///    that keeps a copy of a project (see `listing.rs`).
/// 10: also `first` in `ui_attach`: the app gets a chat's newest turns first,
///    long turns in part, and of a change only what changed; `ui_page` with
///    `whole` brings one turn with everything (see `shape.rs`).
/// 11: a large request may come in parts (see `parts.rs`), and `ping` with
///    `every` says how often the app asks, so it may ask less often.
/// 12: also `quiet` in `ping`: off screen an app gets the session lists only
///    when one makes or ends an alert (see `quiet.rs`).
pub const PROTO: u32 = 12;

/// The `rpc` commands an app may send, by what they do. Playdown holds the
/// same list (src-tauri/src/rpc.rs) and checks again: this one stops a
/// request early, and keeps a look-only device from writing even if that
/// side had a bug.
const RPC_READ: &[&str] = &[
    "list_dir_tree", "is_dir", "read_file", "fs_read_stamped", "read_image_data_url",
    "search_in_files", "is_git_repo", "git_head_content", "sys_sample", "top_processes",
    "agent_meters", "agent_usage", "agent_providers", "default_shell", "fs_watch", "fs_unwatch",
    // proto 5: one level of a folder, for an app's folder browser.
    "list_dir",
    // playdown-mobile waves 4 and 5 (S-D6, S-D11): git marks and branch of a
    // folder, size/kind of a file before opening it, the agents' limits.
    "git_status", "stat", "limits",
];
const RPC_WRITE: &[&str] = &[
    "write_file", "fs_write_stamped", "create_file", "create_dir", "rename_path", "delete_path",
    "kill_process", "workspace_open", "import_file",
    // S-D12: opens a terminal on the computer that runs the agent's login.
    "agent_login",
];

/// What a browser may send, out of `RPC_READ`: just what the page's Folders
/// and Meters tabs ask for. It never writes, and Playdown keeps it inside the
/// folders that are open there, whatever else the device may do.
const RPC_PAGE: &[&str] = &[
    "list_dir", "stat", "read_file", "read_image_data_url", "sys_sample", "limits", "top_processes", "agent_meters",
];

/// Largest `rpc` request forwarded (a saved file travels inside one).
const MAX_RPC: usize = 16 * 1024 * 1024;

/// Why an `rpc` request is refused here, if it is.
fn rpc_refusal(cmd: &str, len: usize, page: bool, view_only: bool) -> Option<&'static str> {
    if len > MAX_RPC {
        Some("request too large")
    } else if page && !RPC_PAGE.contains(&cmd) {
        Some("not available in a browser")
    } else if RPC_READ.contains(&cmd) {
        None
    } else if RPC_WRITE.contains(&cmd) {
        view_only.then_some("this device is view-only")
    } else {
        Some("not available remotely")
    }
}

/// A connection that sent nothing for this long is gone: a phone that fell
/// asleep or lost its network never says goodbye. The page and the app ask
/// "still there?" every 10 to 15 seconds, so this is three of those missed.
/// Until then it would count as a viewer and hold the terminal it last sized.
const IDLE_LIMIT: std::time::Duration = std::time::Duration::from_secs(45);
const IDLE_CHECK: std::time::Duration = std::time::Duration::from_secs(10);

/// An app off screen asks less often, so the phone's radio can sleep, and
/// says how often (`every`, seconds, proto 11): three missed again, within
/// reason.
const IDLE_MOST: std::time::Duration = std::time::Duration::from_secs(15 * 60);

fn idle_limit(every: Option<u64>) -> std::time::Duration {
    let three = std::time::Duration::from_secs(every.unwrap_or(0).saturating_mul(3));
    three.clamp(IDLE_LIMIT, IDLE_MOST)
}

fn idle_expired(last_heard: std::time::Instant, now: std::time::Instant, limit: std::time::Duration) -> bool {
    now.saturating_duration_since(last_heard) > limit
}

/// Terminals one connection can have open at once. Far above what a device
/// shows; opening one more starts the list over.
const ATTACHED_MOST: usize = 64;

/// Terminal bytes: live output, or the replay after `attach`. Base64 holds
/// no quote, so the payload cannot make another line look like these.
fn is_terminal_data(line: &str) -> bool {
    line.contains("\"ev\":\"output\"") || is_scrollback(line)
}

/// The replay Playdown answers an `attach` with.
fn is_scrollback(line: &str) -> bool {
    line.contains("\"ev\":\"scrollback\"")
}

/// The terminals one connection shows. Output goes only to the connection
/// that attached; a replay (`scrollback`) only to one that asked for it and
/// has not had it yet (S-C9): a device resets its terminal on every replay,
/// so another device's attach must not wipe it. Dropped on every exit path:
/// a terminal nobody else here shows is then let go on the computer too.
struct TermWatch {
    hub: Arc<Hub>,
    /// This connection, as the hub counts who shows a terminal.
    conn: u64,
    attached: std::collections::HashSet<String>,
    /// Attached and waiting for the replay.
    asked: std::collections::HashSet<String>,
}

impl TermWatch {
    fn new(hub: Arc<Hub>) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let conn = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        TermWatch { hub, conn, attached: Default::default(), asked: Default::default() }
    }

    fn attach(&mut self, id: &str) {
        if !self.attached.contains(id) && self.attached.len() >= ATTACHED_MOST {
            self.let_go_of_all();
        }
        self.attached.insert(id.to_string());
        self.asked.insert(id.to_string());
        self.hub.term_shown(self.conn, id);
    }

    fn detach(&mut self, id: &str) {
        self.asked.remove(id);
        if self.attached.remove(id) {
            self.hub.term_left(self.conn, id);
        }
    }

    /// Whether this terminal line is for this connection.
    fn wants(&mut self, line: &str) -> bool {
        let Some(id) = term_id(line) else { return false };
        if is_scrollback(line) {
            self.asked.remove(id)
        } else {
            self.attached.contains(id)
        }
    }

    fn let_go_of_all(&mut self) {
        self.asked.clear();
        for id in std::mem::take(&mut self.attached) {
            self.hub.term_left(self.conn, &id);
        }
    }
}

impl Drop for TermWatch {
    fn drop(&mut self) {
        self.let_go_of_all();
    }
}

/// The session of an `output` or `scrollback` line.
fn term_id(line: &str) -> Option<&str> {
    let at = line.find("\"id\":\"")? + 6;
    let rest = &line[at..];
    Some(&rest[..rest.find('"')?])
}

/// The chat a line shows something of: its turns, older ones, a picture, the
/// steps of an agent. `None` for any other line. Quotes inside a JSON string
/// are escaped, so no text of a chat or a file can look like this.
fn chat_of(line: &str) -> Option<&str> {
    let at = line.find("\"ev\":\"ui")? + 6;
    let rest = &line[at..];
    let name = &rest[..rest.find('"')?];
    matches!(name, "ui" | "ui_page" | "ui_pic" | "ui_steps").then(|| term_id(rest)).flatten()
}

/// How long an app that asks to be let in waits for a person's answer.
const ANSWER_WITHIN: std::time::Duration = std::time::Duration::from_secs(120);
/// 400 days, the longest a browser keeps a cookie. Renewed on every visit.
const COOKIE_AGE: u64 = 34_560_000;

#[derive(Clone)]
struct AppState {
    hub: Arc<Hub>,
    token: Arc<String>,
    view_only: bool,
    ctl: Arc<Control>,
    /// Room for connections of the app's browser (`tunnel.rs`).
    tunnels: Arc<tokio::sync::Semaphore>,
    /// Room for files on their way to an app (`download.rs`).
    downloads: Arc<tokio::sync::Semaphore>,
    /// The browser on this computer that the page's Web tab shows.
    web: Arc<WebTab>,
    /// Room for lists of a folder's files (`listing.rs`).
    lists: Arc<tokio::sync::Semaphore>,
}

/// Bind the port up front so a conflict fails fast, before any URLs print.
pub async fn bind(port: u16) -> tokio::net::TcpListener {
    let addr = std::net::SocketAddr::from(([0, 0, 0, 0], port));
    match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!(
                "Failed to bind port {port}: {e}\n\
                 Is another playdown-remote already running? \
                 Stop it or pick a different port with --port."
            );
            std::process::exit(1);
        }
    }
}

pub async fn serve(
    listener: tokio::net::TcpListener,
    token: String,
    hub: Arc<Hub>,
    view_only: bool,
    ctl: Arc<Control>,
    web: WebTab,
) {
    let state = AppState {
        hub,
        token: Arc::new(token),
        view_only,
        ctl,
        tunnels: Arc::new(tokio::sync::Semaphore::new(tunnel::MOST)),
        downloads: Arc::new(tokio::sync::Semaphore::new(download::MOST)),
        web: Arc::new(web),
        lists: Arc::new(tokio::sync::Semaphore::new(listing::MOST)),
    };
    let app = Router::new()
        .route("/", get(page))
        .route("/assets/xterm.js", get(|| async { js(XTERM_JS) }))
        .route("/assets/addon-fit.js", get(|| async { js(FIT_JS) }))
        .route("/assets/addon-webgl.js", get(|| async { js(WEBGL_JS) }))
        .route("/assets/xterm.css", get(|| async { css(XTERM_CSS) }))
        .route("/manifest.webmanifest", get(manifest))
        .route("/sw.js", get(sw))
        .route("/icons/icon-192.png", get(|| async { png(ICON_192) }))
        .route("/icons/icon-512.png", get(|| async { png(ICON_512) }))
        .route("/icons/icon-maskable-512.png", get(|| async { png(ICON_MASKABLE) }))
        // iOS takes the home screen icon from here. The second name is what
        // older versions ask for on their own.
        .route("/apple-touch-icon.png", get(|| async { png(ICON_180) }))
        .route("/apple-touch-icon-precomposed.png", get(|| async { png(ICON_180) }))
        .route("/auth", get(auth))
        .route("/ws", get(ws_upgrade))
        .route("/web", get(web_upgrade))
        .route("/api/session", get(api_session))
        .route("/api/pair", post(api_pair).layer(DefaultBodyLimit::max(4096)))
        .route("/api/unpair", post(api_unpair).layer(DefaultBodyLimit::max(4096)))
        // For an app, not for the page: these answer on every address.
        .route("/info", get(info))
        .route("/pair", post(app_pair).layer(DefaultBodyLimit::max(4096)))
        .route("/tunnel", get(tunnel_upgrade))
        .route("/file", get(app_file))
        .route("/files", get(app_files))
        .route("/unpair", post(app_unpair).layer(DefaultBodyLimit::max(4096)))
        .with_state(state);

    // A page is many small messages (a TLS handshake alone is several round
    // trips): do not hold them back to fill a packet.
    let listener = listener.tap_io(|stream| {
        let _ = stream.set_nodelay(true);
    });

    // With the address of whoever connected: the cookie of a paired device is
    // taken from this computer's own HTTPS proxy only.
    axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await.expect("server error");
}

/// The request came in through an HTTPS proxy on this computer (Tailscale
/// Serve). Anyone on the network can send the header, so the other end has to
/// be this computer itself.
fn via_https(peer: &SocketAddr, headers: &HeaderMap) -> bool {
    peer.ip().is_loopback() && headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok()) == Some("https")
}

/// How a request reached us: "https" (Tailscale Serve), "tailscale" (straight
/// to our port over the tailnet) or "lan". Only the last one is not encrypted
/// on its way.
fn way_in(peer: &SocketAddr, headers: &HeaderMap) -> &'static str {
    if via_https(peer, headers) {
        return "https";
    }
    let std::net::IpAddr::V4(ip) = peer.ip().to_canonical() else { return "lan" };
    let cgnat = |ip: std::net::Ipv4Addr| ip.octets()[0] == 100 && (64..128).contains(&ip.octets()[1]);
    // Tailscale's addresses are 100.64.0.0/10. A network may hand those out
    // itself (some providers do): when our own address on the network is one
    // of them, such a peer proves nothing, and is taken for the lesser.
    let lan_is_cgnat = matches!(crate::net::local_ip(), Some(std::net::IpAddr::V4(own)) if cgnat(own) && !crate::net::tailscale_ips().contains(&std::net::IpAddr::V4(own)));
    if cgnat(ip) && !crate::net::tailscale_ips().is_empty() && !lan_is_cgnat {
        "tailscale"
    } else {
        "lan"
    }
}

/// Nobody on the way can read along: encrypted by HTTPS or by Tailscale, or it
/// never left this computer.
fn unseen_way(peer: &SocketAddr, headers: &HeaderMap) -> bool {
    peer.ip().is_loopback() || way_in(peer, headers) != "lan"
}

/// The request was made by our own page. Without this check another site
/// open in the phone's browser could talk to this address, and the browser
/// would add the cookie.
fn same_origin(headers: &HeaderMap) -> bool {
    let text = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).filter(|v| !v.is_empty());
    let Some(origin) = text("origin").and_then(|o| o.strip_prefix("https://")) else { return false };
    // The name the browser asked for. A proxy may pass it on in either header;
    // a page cannot set them, so one that matches is enough.
    [text("host"), text("x-forwarded-host")].into_iter().flatten().any(|host| host == origin)
}

fn cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|line| line.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value)
}

/// `max_age` 0 takes the cookie away.
fn set_cookie(value: &str, max_age: u64) -> String {
    format!("{COOKIE}={value}; Path=/; Max-Age={max_age}; Secure; HttpOnly; SameSite=Strict")
}

/// The paired browser device this request comes from, with its cookie value.
fn device_of<'a>(peer: &SocketAddr, headers: &'a HeaderMap, st: &AppState) -> Option<(&'a str, DeviceInfo)> {
    if !via_https(peer, headers) {
        return None;
    }
    let value = cookie_value(headers, COOKIE)?;
    // An app's token is no cookie: it gets in by `dt` only.
    Some((value, st.ctl.devices.verify(value).filter(|d| d.kind == Kind::Browser)?))
}

/// May whoever this is only look? The companion's own mode, or the device's.
fn looks_only(st: &AppState, device: Option<&DeviceInfo>) -> bool {
    st.view_only || device.is_some_and(|d| d.access == Access::View)
}

/// Why this device gets no Web tab, if so. It opens pages with this
/// computer's network and logins, so it is for who may do everything here;
/// and what is typed there, passwords too, never goes over a network that
/// carries it for all to read.
fn web_refusal(looks_only: bool, unseen: bool) -> Option<&'static str> {
    if looks_only {
        Some("view-only")
    } else if !unseen {
        Some("unencrypted")
    } else {
        None
    }
}

/// An answer of the `/api/` routes: JSON that no cache may keep.
fn api(status: StatusCode, cookie: Option<String>, body: serde_json::Value) -> Response {
    let mut res = (status, body.to_string()).into_response();
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, header::HeaderValue::from_static("application/json"));
    h.insert(header::CACHE_CONTROL, header::HeaderValue::from_static("no-store"));
    if let Some(cookie) = cookie.and_then(|c| header::HeaderValue::from_str(&c).ok()) {
        h.insert(header::SET_COOKIE, cookie);
    }
    res
}

/// Is this a paired device? The page asks before it connects, and again when
/// a connection is refused, to tell "removed" from "unreachable".
async fn api_session(ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap, State(st): State<AppState>) -> Response {
    if !via_https(&peer, &headers) {
        // Off the HTTPS address there is nothing here at all.
        return StatusCode::NOT_FOUND.into_response();
    }
    match device_of(&peer, &headers, &st) {
        Some((value, device)) => api(
            StatusCode::OK,
            Some(set_cookie(value, COOKIE_AGE)),
            json!({
                "device": { "id": device.id, "name": device.name },
                "version": env!("CARGO_PKG_VERSION"),
                "view_only": looks_only(&st, Some(&device)),
            }),
        ),
        None => api(StatusCode::UNAUTHORIZED, None, json!({ "error": "not_paired" })),
    }
}

async fn api_pair(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    State(st): State<AppState>,
    body: Bytes,
) -> Response {
    if !via_https(&peer, &headers) {
        return StatusCode::NOT_FOUND.into_response();
    }
    if !same_origin(&headers) {
        return api(StatusCode::FORBIDDEN, None, json!({ "error": "origin" }));
    }
    let Ok(req) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return api(StatusCode::BAD_REQUEST, None, json!({ "error": "bad_request" }));
    };
    let (code, name) = (req["code"].as_str().unwrap_or(""), req["name"].as_str().unwrap_or(""));
    match st.ctl.pair(code, name) {
        Paired::Ok { device, cookie } => api(
            StatusCode::OK,
            Some(set_cookie(&cookie, COOKIE_AGE)),
            json!({ "device": { "id": device.id, "name": device.name } }),
        ),
        Paired::Wrong { left } => api(StatusCode::FORBIDDEN, None, json!({ "error": "wrong_code", "left": left })),
        Paired::Closed => api(StatusCode::CONFLICT, None, json!({ "error": "closed" })),
        Paired::Full => api(StatusCode::CONFLICT, None, json!({ "error": "full" })),
    }
}

/// The device forgets itself ("Forget" on the phone).
async fn api_unpair(ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap, State(st): State<AppState>) -> Response {
    if !via_https(&peer, &headers) {
        return StatusCode::NOT_FOUND.into_response();
    }
    if !same_origin(&headers) {
        return api(StatusCode::FORBIDDEN, None, json!({ "error": "origin" }));
    }
    let Some((_, device)) = device_of(&peer, &headers, &st) else {
        return api(StatusCode::UNAUTHORIZED, None, json!({ "error": "not_paired" }));
    };
    st.ctl.devices.revoke(&device.id);
    let mut res = StatusCode::NO_CONTENT.into_response();
    if let Ok(gone) = header::HeaderValue::from_str(&set_cookie("", 0)) {
        res.headers_mut().insert(header::SET_COOKIE, gone);
    }
    res
}

/// What an app asks before anything else: is this a Playdown, and is it
/// letting devices in right now? No secret is in it, and it answers anyone.
/// A paired app that sends its token (`?dt=`) is also told where to find
/// this computer now (`addrs`); nobody else is, as the Tailscale address is
/// shown only to those let in (see `hello`).
async fn info(Query(q): Query<HashMap<String, String>>, State(st): State<AppState>) -> Response {
    let mut body = json!({
        "name": crate::computer_name(),
        "proto": PROTO,
        "version": env!("CARGO_PKG_VERSION"),
        "pairing": st.ctl.pairing.status(crate::devices::now()).is_some(),
    });
    if q.get("dt").is_some_and(|dt| app_of(&st, dt).is_some()) {
        body["addrs"] = st.ctl.reach();
    }
    api(StatusCode::OK, None, body)
}

/// The paired app a token belongs to. A browser device's secret is no token.
fn app_of(st: &AppState, token: &str) -> Option<DeviceInfo> {
    st.ctl.devices.verify(token).filter(|d| d.kind == Kind::App)
}

/// An app removes itself ("Forget" on the phone): its token stops working,
/// its place in the list is free again, and its connections close (told
/// `{"ev":"bye","why":"unpaired"}`). The token is the only key, sent as
/// `{"dt":"<token>"}` in the body or as `?dt=`: no cookie, no origin, on every
/// address. 204 when removed; 401 `not_paired` when the token is not (or no
/// longer) one, which an app takes as done too.
async fn app_unpair(Query(q): Query<HashMap<String, String>>, State(st): State<AppState>, body: Bytes) -> Response {
    let sent: Option<String> = serde_json::from_slice::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| v["dt"].as_str().map(str::to_string));
    let Some(token) = sent.or_else(|| q.get("dt").cloned()).filter(|t| !t.is_empty()) else {
        return api(StatusCode::BAD_REQUEST, None, json!({ "error": "bad_request" }));
    };
    let Some(device) = app_of(&st, &token) else {
        return api(StatusCode::UNAUTHORIZED, None, json!({ "error": "not_paired" }));
    };
    st.ctl.unpaired(&device);
    StatusCode::NO_CONTENT.into_response()
}

/// An app asks to be let in, with the code from the QR. The answer waits for
/// a person on the computer, and brings the app's token when they say yes.
async fn app_pair(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    State(st): State<AppState>,
    body: Bytes,
) -> Response {
    let no = |status: StatusCode, error: &str| api(status, None, json!({ "error": error }));
    let Ok(req) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return no(StatusCode::BAD_REQUEST, "bad_request");
    };
    let text = |key: &str| req[key].as_str().unwrap_or("");
    let (code, nonce, name, platform) = (text("code"), text("nonce"), text("deviceName"), text("platform"));
    // The digits a person compares are made from it: it has to be something.
    let plain_nonce = nonce.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !(8..=64).contains(&nonce.len()) || !plain_nonce {
        return no(StatusCode::BAD_REQUEST, "bad_request");
    }
    let (pid, answer) = match st.ctl.ask(code, name, platform, nonce, way_in(&peer, &headers)) {
        Asked::Refused => return no(StatusCode::FORBIDDEN, "invalid_or_expired"),
        Asked::Busy => return no(StatusCode::TOO_MANY_REQUESTS, "busy"),
        Asked::Full => return no(StatusCode::CONFLICT, "full"),
        Asked::Wait { pid, answer } => (pid, answer),
    };
    // The app can stop waiting at any moment: it closes the connection, and
    // this future is dropped where it stands. The request ends all the same.
    struct Waiting {
        ctl: Arc<Control>,
        pid: u64,
        end: &'static str,
    }
    impl Drop for Waiting {
        fn drop(&mut self) {
            self.ctl.finish(self.pid, self.end);
        }
    }
    let mut waiting = Waiting { ctl: st.ctl.clone(), pid, end: "left" };
    match tokio::time::timeout(ANSWER_WITHIN, answer).await {
        Ok(Ok(Decision::Approve(access))) => match st.ctl.admit(name, platform, access) {
            Ok((device, token)) => {
                waiting.end = "approved";
                api(
                    StatusCode::OK,
                    None,
                    json!({
                        "token": token,
                        "access": access.as_str(),
                        "deviceId": device.id,
                        "computerName": crate::computer_name(),
                        // Where to find this computer, which may be more than
                        // the link had (the HTTPS address).
                        "addrs": st.ctl.reach(),
                    }),
                )
            }
            Err(crate::devices::Full) => {
                waiting.end = "full";
                no(StatusCode::CONFLICT, "full")
            }
        },
        Ok(Ok(Decision::Deny)) => {
            waiting.end = "denied";
            no(StatusCode::FORBIDDEN, "declined")
        }
        Ok(Ok(Decision::Cancelled)) | Ok(Err(_)) => {
            waiting.end = "cancelled";
            no(StatusCode::CONFLICT, "cancelled")
        }
        Err(_) => {
            waiting.end = "timeout";
            no(StatusCode::REQUEST_TIMEOUT, "timeout")
        }
    }
}

fn js(body: &'static str) -> Response {
    ([(header::CONTENT_TYPE, "application/javascript")], body).into_response()
}
fn css(body: &'static str) -> Response {
    ([(header::CONTENT_TYPE, "text/css")], body).into_response()
}
fn png(body: &'static [u8]) -> Response {
    ([(header::CONTENT_TYPE, "image/png")], body).into_response()
}

/// Ask the computer every time: after an update the phone must not go on
/// with the page of the version before.
const ASK_EVERY_TIME: (header::HeaderName, &str) = (header::CACHE_CONTROL, "no-cache");

async fn manifest() -> Response {
    ([(header::CONTENT_TYPE, "application/manifest+json"), ASK_EVERY_TIME], MANIFEST).into_response()
}

/// The service worker. Its text carries the version, so a new companion is a
/// new script to the browser, which then drops the page it kept.
async fn sw() -> Response {
    let body = SW_JS.replace("__VERSION__", env!("CARGO_PKG_VERSION"));
    ([(header::CONTENT_TYPE, "application/javascript"), ASK_EVERY_TIME], body).into_response()
}

/// The part of the page's head that makes it an app on the home screen.
const APP_TAGS: (&str, &str) = ("<!--app:", "<!--/app-->\n");

/// The page without that part. Only the HTTPS address can be kept as an app:
/// pairing exists there alone, and an app made from a plain http address
/// would open without its link.
fn without_app_tags(page: &str) -> String {
    let (start, end) = APP_TAGS;
    match (page.find(start), page.find(end)) {
        (Some(from), Some(to)) if from < to => format!("{}{}", &page[..from], &page[to + end.len()..]),
        _ => page.to_string(),
    }
}

async fn page(ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap, State(st): State<AppState>) -> Response {
    // The token itself never reaches the server via the page URL (it lives in
    // the #fragment); only the WS handshake carries it.
    // A paired device may be allowed less than the companion as a whole.
    let device = device_of(&peer, &headers, &st).map(|(_, device)| device);
    let body = PAGE
        .replace("__VIEW_ONLY__", if looks_only(&st, device.as_ref()) { "true" } else { "false" })
        .replace("__VERSION__", env!("CARGO_PKG_VERSION"));
    let body = if via_https(&peer, &headers) { body } else { without_app_tags(&body) };
    ([ASK_EVERY_TIME], Html(body)).into_response()
}

/// Constant-time-ish comparison (length check + XOR fold).
pub(crate) fn same_secret(given: &str, expected: &str) -> bool {
    let (a, b) = (given.as_bytes(), expected.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Lets the page tell a wrong token (a link from an earlier run - the token
/// changes on every start) apart from an unreachable server: a refused
/// WebSocket looks the same either way. An app asks with its own token
/// (`dt`) to tell "removed" from "cannot be reached".
async fn auth(Query(q): Query<HashMap<String, String>>, State(st): State<AppState>) -> StatusCode {
    let known = match q.get("dt") {
        Some(dt) => st.ctl.devices.verify(dt).is_some_and(|d| d.kind == Kind::App),
        None => same_secret(q.get("token").map(String::as_str).unwrap_or(""), &st.token),
    };
    if known {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::UNAUTHORIZED
    }
}

async fn ws_upgrade(
    ws: WebSocketUpgrade,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    State(st): State<AppState>,
) -> Response {
    let unseen = unseen_way(&peer, &headers);
    // The link of this run: a token, good on every address.
    if let Some(given) = q.get("token") {
        if !same_secret(given, &st.token) {
            return (StatusCode::UNAUTHORIZED, "bad token").into_response();
        }
        return ws.on_upgrade(move |socket| client(socket, st, None, "", unseen));
    }
    // A paired app: the token it was given when a person let it in. Good on
    // every address. A cookie device's secret is not accepted here: it never
    // leaves the HTTPS address.
    if let Some(given) = q.get("dt") {
        let via = way_in(&peer, &headers);
        return match app_of(&st, given) {
            Some(device) => ws.on_upgrade(move |socket| client(socket, st, Some(device), via, unseen)),
            None => (StatusCode::UNAUTHORIZED, "not paired").into_response(),
        };
    }
    // A paired device: its cookie, through the HTTPS address, from our page.
    if same_origin(&headers) {
        if let Some((_, device)) = device_of(&peer, &headers, &st) {
            return ws.on_upgrade(move |socket| client(socket, st, Some(device), "https", unseen));
        }
    }
    (StatusCode::UNAUTHORIZED, "bad token").into_response()
}

/// The page's Web tab (`webtab.rs`): the link of this run, or a paired browser
/// on the HTTPS address, as for `/ws`. 403 says that this device may not, or
/// not over this way (`web_refusal`). An app has a browser of its own.
async fn web_upgrade(
    ws: WebSocketUpgrade,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    State(st): State<AppState>,
) -> Response {
    // Listening starts before the check, so a removal in between is not missed.
    let removals = st.ctl.devices.removals();
    let device = match q.get("token") {
        Some(given) if same_secret(given, &st.token) => None,
        None if same_origin(&headers) => match device_of(&peer, &headers, &st) {
            Some((_, device)) => Some(device),
            None => return (StatusCode::UNAUTHORIZED, "not paired").into_response(),
        },
        _ => return (StatusCode::UNAUTHORIZED, "bad token").into_response(),
    };
    if let Some(why) = web_refusal(looks_only(&st, device.as_ref()), unseen_way(&peer, &headers)) {
        return (StatusCode::FORBIDDEN, why).into_response();
    }
    ws.max_message_size(webtab::MOST_FROM_PHONE)
        .on_upgrade(move |socket| async move { st.web.show(socket, device.map(|d| d.id), removals).await })
}

/// A file for an app to keep (`download.rs`). Its token is the only key, as
/// with `/tunnel`; a device that may look only gets what it can read already.
async fn app_file(Query(q): Query<HashMap<String, String>>, State(st): State<AppState>, headers: HeaderMap) -> Response {
    // Listening starts before the check, so a removal in between is not missed.
    let removals = st.ctl.devices.removals();
    let Some(device) = q.get("dt").and_then(|dt| app_of(&st, dt)) else {
        return (StatusCode::UNAUTHORIZED, "not paired").into_response();
    };
    let only = looks_only(&st, Some(&device)).then(|| download::open_folders(st.hub.last_workspaces.lock().unwrap().as_deref()));
    let Ok(room) = st.downloads.clone().try_acquire_owned() else {
        return (StatusCode::SERVICE_UNAVAILABLE, "too many files at once").into_response();
    };
    let path = q.get("path").map(String::as_str).unwrap_or_default();
    download::send(path, only.as_deref(), &headers, room, device.id, removals).await
}

/// Every file of a folder, for an app that keeps a copy (`listing.rs`). What
/// a device may list is what it may read with `/file`.
async fn app_files(Query(q): Query<HashMap<String, String>>, State(st): State<AppState>) -> Response {
    let Some(device) = q.get("dt").and_then(|dt| app_of(&st, dt)) else {
        return (StatusCode::UNAUTHORIZED, "not paired").into_response();
    };
    let only = looks_only(&st, Some(&device)).then(|| download::open_folders(st.hub.last_workspaces.lock().unwrap().as_deref()));
    let Ok(room) = st.lists.clone().try_acquire_owned() else {
        return (StatusCode::SERVICE_UNAVAILABLE, "too many lists at once").into_response();
    };
    let root = match download::allowed(q.get("root").map(String::as_str).unwrap_or_default(), only.as_deref()).await {
        Ok(r) => r,
        Err(no) => return no.into_response(),
    };
    if !tokio::fs::metadata(&root).await.is_ok_and(|m| m.is_dir()) {
        return (StatusCode::BAD_REQUEST, "not a folder").into_response();
    }
    let home = home_folder().and_then(|h| std::fs::canonicalize(h).ok());
    if listing::too_wide(&root, home.as_deref()) {
        return (StatusCode::BAD_REQUEST, "the home folder is not a project").into_response();
    }
    let made = tokio::task::spawn_blocking(move || {
        let _room = room;
        listing::list(&root, None)
    });
    match made.await {
        Ok(Ok(all)) => api(StatusCode::OK, None, all),
        Ok(Err(listing::TooMany)) => (StatusCode::PAYLOAD_TOO_LARGE, "too many files").into_response(),
        Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, "could not read it").into_response(),
    }
}

/// A connection of the app's browser, made from this computer (`tunnel.rs`).
/// The status says how it went: 101 connected, 401 not paired, 403 this device
/// may look only, 400 no `host:port`, 404 no such name, 502 refused, 504 no
/// answer, 503 too many open.
async fn tunnel_upgrade(ws: WebSocketUpgrade, Query(q): Query<HashMap<String, String>>, State(st): State<AppState>) -> Response {
    // Listening starts before the check, so a removal in between is not missed.
    let removals = st.ctl.devices.removals();
    let Some(device) = q.get("dt").and_then(|dt| app_of(&st, dt)) else {
        return (StatusCode::UNAUTHORIZED, "not paired").into_response();
    };
    if looks_only(&st, Some(&device)) {
        return (StatusCode::FORBIDDEN, "this device is view-only").into_response();
    }
    let Some((host, port)) = q.get("to").and_then(|to| tunnel::target(to)) else {
        return (StatusCode::BAD_REQUEST, "bad address").into_response();
    };
    let Ok(room) = st.tunnels.clone().try_acquire_owned() else {
        return (StatusCode::SERVICE_UNAVAILABLE, "too many connections").into_response();
    };
    match tunnel::connect(&host, port, q.contains_key("plain")).await {
        Ok(site) => ws.on_upgrade(move |socket| async move {
            let _room = room;
            tunnel::relay(socket, site, device.id, removals).await;
        }),
        Err(status) => (status, "could not connect").into_response(),
    }
}

async fn client(socket: WebSocket, st: AppState, device: Option<DeviceInfo>, via: &'static str, unseen: bool) {
    // Fixed for the life of this connection: when what the device may do is
    // changed, its connections are closed and it comes back in the new mode.
    let view_only = looks_only(&st, device.as_ref());
    // A paired device shows as online for as long as it is attached, and is
    // cut off the moment it is removed. Listening starts before the device is
    // counted in, so a removal in between is not missed.
    let mut removals = st.ctl.devices.removals();
    let _online = match &device {
        Some(d) => match st.ctl.devices.connect_via(&d.id, via) {
            Some(online) => Some(online),
            None => return, // removed since the cookie was checked
        },
        None => None,
    };
    let mut watch_removals = device.is_some();

    // Count this device for as long as it is attached, and tell Playdown.
    // The guard fires on every exit path below, so a phone closing its tab
    // (or losing signal) can't leave a phantom device in Settings.
    struct ViewerGuard(std::sync::Arc<crate::bridge::Hub>);
    impl Drop for ViewerGuard {
        fn drop(&mut self) {
            self.0.viewers.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
            self.0.report_viewers();
        }
    }
    st.hub.viewers.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    st.hub.report_viewers();
    let _viewer = ViewerGuard(st.hub.clone());

    // Playdown answers files and meters (`rpc`) to the one who asked. Held to
    // the end: dropping it tells Playdown this device left.
    let (asker, mut answers) = st.hub.asker();
    // The page, on the link of this run or as a paired device: it only looks,
    // and only into the folders open in Playdown (`RPC_PAGE`).
    let page = !device.as_ref().is_some_and(|d| d.kind == Kind::App);

    let (mut tx, mut rx) = {
        use futures_util_split::split_ws;
        split_ws(socket)
    };

    // Where "localhost" links can be reached over Tailscale, for a phone that
    // came in over the LAN. Sent only after the token check, so the page
    // itself never shows this address to anyone.
    let tailscale = crate::net::tailscale_ips().first().map(|ip| ip.to_string());
    // Listening starts here, before `hello` and the replayed lists: what
    // Playdown says from now on is not missed, and whether it is there is
    // read in the same step (see `Hub::subscribe`), so `playdown` in `hello`
    // and the `{"ev":"playdown"}` lines after it always agree.
    let (playdown, mut events) = st.hub.subscribe();
    let hello = serde_json::json!({
        "ev": "hello",
        "tailscale": tailscale,
        // What the page was made with may be out of date by now: a paired
        // page comes back by itself after a restart, also one that changed
        // --view-only or the version.
        "version": env!("CARGO_PKG_VERSION"),
        "proto": PROTO,
        "view_only": view_only,
        // The name this device is paired under; null on the link of this run.
        "device": device.as_ref().map(|d| d.name.as_str()),
        // Where an app finds this computer now (see `Control::reach`): an app
        // keeps these over the ones it was paired with.
        "addrs": st.ctl.reach(),
        // Whether Playdown is running with its bridge on (proto 5). While it
        // is not, there are no lists: `{"ev":"playdown","up"}` says when
        // that changes.
        "playdown": playdown,
        // The home folder of the person on this computer (proto 5), so an
        // app can show `~/…` and start a folder browser there.
        "home": home_folder(),
        // Why the page's Web tab does not work on this connection, or null.
        "web": web_refusal(looks_only(&st, device.as_ref()), unseen),
    });
    if tx.send_text(hello.to_string()).await.is_err() {
        return;
    }

    let mut quiet = quiet::Quiet::default();
    // Replay the latest session list so the UI renders instantly.
    // (Clone out first — a MutexGuard held across .await makes the future !Send.)
    let snap = st.hub.last_sessions.lock().unwrap().clone();
    if let Some(snap) = snap {
        quiet.line(&snap);
        if tx.send_text(snap).await.is_err() {
            return;
        }
    }

    // The open windows of Playdown, for an app that shows projects.
    let snap = st.hub.last_workspaces.lock().unwrap().clone();
    if let Some(snap) = snap {
        quiet.line(&snap);
        if tx.send_text(snap).await.is_err() {
            return;
        }
    }
    // Terminals this connection opened: only their output is sent to it.
    // With several projects open, everything to everyone costs a phone its
    // battery for bytes it never shows.
    let mut terms = TermWatch::new(st.hub.clone());

    // Chat-UI sessions this phone watches, released on every exit path.
    // With each, whether it attached the old way (no `have`): the hub holds
    // back replies with only some turns while such a phone watches.
    struct UiWatch(std::sync::Arc<crate::bridge::Hub>, HashMap<String, bool>);
    impl Drop for UiWatch {
        fn drop(&mut self) {
            for (id, plain) in self.1.drain() {
                self.0.ui_detach(&id, plain);
            }
        }
    }
    let mut watching = UiWatch(st.hub.clone(), Default::default());
    // Of those, the chats this app takes in parts (`shape.rs`).
    let mut shapes: HashMap<String, shape::Shape> = HashMap::new();

    let mut parts = crate::parts::Parts::default();
    let mut limit = IDLE_LIMIT;
    let mut last_heard = std::time::Instant::now();
    let mut idle = tokio::time::interval(IDLE_CHECK);
    loop {
        tokio::select! {
            // Silent for too long: gone without a goodbye. Leaving here runs
            // the guards above, so the viewer count, the watches and the
            // device's "online" are let go now, not when the network notices.
            _ = idle.tick() => {
                if idle_expired(last_heard, std::time::Instant::now(), limit) { break; }
            }
            // What Playdown answered to this device, and to no other.
            answer = answers.recv() => {
                let Some(line) = answer else { break };
                if tx.send_text(line).await.is_err() { break; }
            }
            gone = removals.recv(), if watch_removals => {
                use tokio::sync::broadcast::error::RecvError;
                let mine = device.as_ref().map(|d| d.id.as_str()).unwrap_or("");
                match gone {
                    // Removed, or allowed something else from now on. Said
                    // first, so the app knows not to try again, or that it
                    // comes back in another mode.
                    Ok(id) if id == mine => {
                        if let Some(bye) = device.as_ref().and_then(|d| bye(&st, d)) {
                            let _ = tx.send_text(bye.to_string()).await;
                        }
                        break;
                    }
                    Ok(_) => {}
                    // Some went by unseen, and one may have been ours: close.
                    // A device that is still paired comes back by itself.
                    Err(RecvError::Lagged(_)) => {
                        if let Some(bye) = device.as_ref().and_then(|d| bye(&st, d)) {
                            let _ = tx.send_text(bye.to_string()).await;
                        }
                        break;
                    }
                    Err(RecvError::Closed) => watch_removals = false,
                }
            }
            ev = events.recv() => {
                match ev {
                    Ok(line) => {
                        if is_terminal_data(&line) && !terms.wants(&line) {
                            continue;
                        }
                        // A chat goes only to the devices that have it open:
                        // while Claude works in a long turn that is hundreds
                        // of KB, 4 times a second.
                        let mut line = line;
                        if let Some(id) = chat_of(&line) {
                            if !watching.1.contains_key(id) {
                                continue;
                            }
                            if let Some(s) = shapes.get_mut(id) {
                                match s.line(&line) {
                                    shape::Out::Nothing => continue,
                                    shape::Out::Send(own) => line = own,
                                    shape::Out::Ask => {
                                        let ask = s.ask();
                                        st.hub.ui_reask(id, Some(ask));
                                        continue;
                                    }
                                    shape::Out::AsItIs => {}
                                }
                            }
                        }
                        match quiet.line(&line) {
                            quiet::Out::AsItIs => {}
                            quiet::Out::Held => continue,
                            quiet::Out::Send(lines) => {
                                if tx.send_all(lines).await.is_err() { break; }
                                continue;
                            }
                        }
                        if tx.send_text(line).await.is_err() { break; }
                    }
                    // This phone fell behind and missed some updates: the
                    // chats it watches are sent whole again.
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        for id in watching.1.keys() {
                            if let Some(s) = shapes.get_mut(id) {
                                s.missed();
                            }
                            st.hub.ui_reask(id, None);
                        }
                        // An alert may have been among them.
                        if quiet.on() {
                            let windows = st.hub.last_workspaces.lock().unwrap().clone();
                            let sessions = st.hub.last_sessions.lock().unwrap().clone();
                            let mut out = Vec::new();
                            for line in [windows, sessions].into_iter().flatten() {
                                match quiet.line(&line) {
                                    quiet::Out::AsItIs => out.push(line),
                                    quiet::Out::Held => {}
                                    quiet::Out::Send(lines) => out.extend(lines),
                                }
                            }
                            if tx.send_all(out).await.is_err() { break; }
                        }
                    }
                    Err(_) => break,
                }
            }
            msg = rx.next_msg() => {
                let Some(Ok(msg)) = msg else { break };
                // Anything at all says the other side is alive.
                last_heard = std::time::Instant::now();
                let text = match msg {
                    Message::Text(text) => text.to_string(),
                    Message::Close(_) => break,
                    // Ping and pong frames of a native client, and bytes: no request.
                    _ => continue,
                };
                let Ok(mut req) = serde_json::from_str::<serde_json::Value>(&text) else { continue };
                let mut text = text;
                // A piece of a large request: with the last one it is as if
                // the whole had come at once.
                if req["op"] == "part" {
                    let (whole, answer) = match parts.take(&req) {
                        crate::parts::Got::Kept(answer) => (None, answer),
                        crate::parts::Got::Whole(whole, answer) => (Some(whole), answer),
                    };
                    if tx.send_text(answer.to_string()).await.is_err() { break; }
                    let Some(whole) = whole else { continue };
                    let Ok(all) = serde_json::from_str::<serde_json::Value>(&whole) else { continue };
                    req = all;
                    text = whole;
                }
                let op = req["op"].as_str().unwrap_or("").to_string();
                match op.as_str() {
                    // "Still there?" The answer is also how the page and an
                    // app find out that the computer went to sleep.
                    "ping" => {
                        limit = idle_limit(req["every"].as_u64());
                        let held = quiet.set(req["quiet"] == true);
                        if tx.send_all(held).await.is_err() { break; }
                        if tx.send_text(r#"{"ev":"pong"}"#.to_string()).await.is_err() { break; }
                    }
                    // One of Playdown's file or meter commands. The answer
                    // comes back as `rpc_result` with the same `rid`.
                    "rpc" => {
                        let why = rpc_refusal(req["cmd"].as_str().unwrap_or(""), text.len(), page, view_only)
                            // Said now: a request that waits for Playdown would never be answered.
                            .or_else(|| (!*st.hub.connected.lock().unwrap()).then_some("Playdown is not running"));
                        if let Some(why) = why {
                            let no = json!({ "ev": "rpc_result", "rid": req["rid"], "ok": false, "error": why });
                            if tx.send_text(no.to_string()).await.is_err() { break; }
                            continue;
                        }
                        // Ours, never the device's: which connection gets the
                        // answer, and whether it is held to looking.
                        req["cid"] = json!(asker.cid);
                        req["ro"] = json!(page || view_only);
                        let _ = st.hub.to_bridge.send(req.to_string()).await;
                    }
                    "sessions" => {
                        quiet.asked();
                        let _ = st.hub.to_bridge.send(text.to_string()).await;
                    }
                    // A paired device removes itself ("Forget"). It changes
                    // nothing on the computer but this list, so a device that
                    // may look only may do it. Not on the link of this run.
                    "unpair" => {
                        let Some(d) = device.as_ref() else { continue };
                        let _ = tx.send_text(json!({ "ev": "bye", "why": "unpaired" }).to_string()).await;
                        st.ctl.unpaired(d);
                        break;
                    }
                    // Showing a terminal changes nothing on the computer
                    // (`redraw` only has a full-screen program draw itself
                    // again): view-only devices may.
                    "attach" => {
                        if let Some(id) = ui_id(&req) {
                            terms.attach(id);
                        }
                        let _ = st.hub.to_bridge.send(text.to_string()).await;
                    }
                    // No longer showing it (S-C8): its output stops here, and
                    // Playdown hears of it when no connection here shows it
                    // any more. Not passed on as it came.
                    "detach" => {
                        if let Some(id) = ui_id(&req) {
                            terms.detach(id);
                        }
                    }
                    // Watching a chat-UI session changes nothing on the
                    // computer, so view-only phones may do it.
                    "ui_attach" => {
                        if let Some(id) = ui_id(&req) {
                            // A newer app says which turns it already has.
                            let mut line = ui_attach_v2(&req, id, text.len());
                            match shape::first_of(&req).filter(|_| line.is_some()) {
                                Some(first) => {
                                    let s = shapes.entry(id.to_string()).or_insert_with(|| shape::Shape::new(id));
                                    s.attach(&req, first);
                                    line = Some(s.ask());
                                }
                                None => {
                                    shapes.remove(id);
                                }
                            }
                            let plain = line.is_none();
                            match watching.1.insert(id.to_string(), plain) {
                                None => st.hub.ui_attach(id, line),
                                // Reopened, or out of step: ask again.
                                Some(was) if was == plain => st.hub.ui_reask(id, line),
                                // It changed how it attaches (it never does
                                // in practice): counted again the new way.
                                Some(was) => {
                                    st.hub.ui_detach(id, was);
                                    st.hub.ui_attach(id, line);
                                }
                            }
                        }
                    }
                    "ui_detach" => {
                        if let Some(id) = ui_id(&req) {
                            shapes.remove(id);
                            if let Some(plain) = watching.1.remove(id) {
                                st.hub.ui_detach(id, plain);
                            }
                        }
                    }
                    // Older turns of a chat only read: view-only phones may.
                    // Answered with a `ui_page` event to whoever watches it.
                    "ui_page" if text.len() <= MAX_UI_SYNC => {
                        if let Some(line) = ui_page_line(&req) {
                            if let Some(s) = ui_id(&req).and_then(|id| shapes.get_mut(id)) {
                                s.page_asked(&req);
                            }
                            let _ = st.hub.to_bridge.send(line).await;
                        }
                    }
                    // Listing past Claude sessions of an open window only
                    // reads: view-only phones may. Naming any folder (`cwd`)
                    // reaches past the open windows, which a device that may
                    // look only may not: answered here, to it alone, so it
                    // need not wait for an answer that never comes.
                    "ui_history" if text.len() <= 4096 => {
                        match history_refusal(&req, view_only) {
                            None => {
                                let _ = st.hub.to_bridge.send(text.to_string()).await;
                            }
                            Some(no) => {
                                if tx.send_text(no.to_string()).await.is_err() { break; }
                            }
                        }
                    }
                    // Opening a picture from the chat only reads: view-only phones may.
                    "ui_pic" if ui_id(&req).is_some() && text.len() <= 4096 => {
                        let _ = st.hub.to_bridge.send(text.to_string()).await;
                    }
                    // Reading every step of a workflow agent only reads: view-only phones may.
                    "ui_steps" if ui_id(&req).is_some() && text.len() <= 4096 => {
                        let _ = st.hub.to_bridge.send(text.to_string()).await;
                    }
                    // A message with an id (chat sync v2). A bad id: not sent
                    // at all, since a retry could not be told from a new
                    // message. One that cannot go (view-only, too big) is
                    // answered here, so the app can say "not sent" at once.
                    "ui_send" if req.get("cid").is_some_and(|c| !c.is_null()) => {
                        let Some(cid) = req["cid"].as_str().filter(|c| cid_ok(c)) else { continue };
                        let why = if view_only {
                            Some("readonly")
                        } else if text.len() > MAX_UI_REQUEST {
                            Some("big")
                        } else {
                            None
                        };
                        match (why, ui_id(&req)) {
                            (None, _) => {
                                let _ = st.hub.to_bridge.send(text.to_string()).await;
                            }
                            (Some(why), Some(id)) => {
                                let no = json!({ "ev": "ui_ack", "id": id, "cid": cid, "ok": false, "why": why });
                                if tx.send_text(no.to_string()).await.is_err() { break; }
                            }
                            (Some(_), None) => {}
                        }
                    }
                    // Acting on a chat-UI session is typing: blocked when view-only.
                    // (A message may carry photos and files: bounded, not unlimited.)
                    "ui_send" | "ui_allow" | "ui_deny" | "ui_interrupt" | "ui_mode" | "ui_model"
                    | "ui_effort" | "ui_open"
                        if !view_only && text.len() <= MAX_UI_REQUEST =>
                    {
                        let _ = st.hub.to_bridge.send(text.to_string()).await;
                    }
                    // Anything that mutates the desktop (typing, PTY reflow,
                    // tab management, stopping a terminal's program: S-D5
                    // `interrupt`) is blocked for view-only watchers.
                    "input" | "resize" | "open" | "close" | "rename" | "interrupt" if !view_only => {
                        let _ = st.hub.to_bridge.send(text.to_string()).await;
                    }
                    _ => {}
                }
            }
        }
    }
}

/// The home folder of the person this companion runs as: `$HOME`, when it
/// is an absolute path. Playdown runs as the same person, so its paths start
/// with this one.
fn home_folder() -> Option<String> {
    std::env::var("HOME").ok().filter(|h| h.starts_with('/')).map(|h| {
        let trimmed = h.trim_end_matches('/');
        if trimmed.is_empty() { "/".to_string() } else { trimmed.to_string() }
    })
}

/// Why a device's connection is closed, as it is told before:
/// `{"ev":"bye","why":"revoked"}` (removed on the computer: pair again, do not
/// retry), `{"ev":"bye","why":"unpaired"}` (it removed itself), or
/// `{"ev":"bye","why":"access","access":"view"|"full"}` (what it may do
/// changed: connect again). `None` when nothing changed for it.
fn bye(st: &AppState, device: &DeviceInfo) -> Option<serde_json::Value> {
    match st.ctl.devices.standing(&device.id) {
        Standing::Removed => Some(json!({ "ev": "bye", "why": "revoked" })),
        Standing::Unpaired => Some(json!({ "ev": "bye", "why": "unpaired" })),
        Standing::Paired(now) if now != device.access => Some(json!({ "ev": "bye", "why": "access", "access": now.as_str() })),
        Standing::Paired(_) => None,
    }
}

/// The answer to a `ui_history` this device may not ask, if it may not: one
/// that names a folder (`cwd`) from a device that may look only. Shaped like
/// Playdown's answer, with the request's `q`, `ws` and `cwd`, no sessions and
/// an `error`.
fn history_refusal(req: &serde_json::Value, view_only: bool) -> Option<serde_json::Value> {
    let cwd = req.get("cwd").filter(|c| !c.is_null())?;
    if !view_only {
        return None;
    }
    let mut no = json!({ "ev": "ui_history", "cwd": cwd, "sessions": [], "error": "this device is view-only" });
    for key in ["q", "ws"] {
        if let Some(v) = req.get(key).filter(|v| !v.is_null()) {
            no[key] = v.clone();
        }
    }
    Some(no)
}

/// Largest `ui_*` request forwarded (a message with attachments, base64).
const MAX_UI_REQUEST: usize = 16 * 1024 * 1024;

/// Largest `ui_attach` with `have`, and `ui_page`. 50 pairs of a number and a
/// short hash take about 2 KB; anything far past that is not an app's.
const MAX_UI_SYNC: usize = 8 * 1024;

/// Turns an app may list in `have`: its newest, as many as Playdown keeps.
const HAVE_MOST: usize = 50;

/// A newer app's `ui_attach` (chat sync v2, with `v: 2` or `have`), as it
/// goes to Playdown. Rebuilt from what Playdown reads, so a phone cannot slip
/// anything else in: the id, and up to 50 `[ix, hash]` pairs, the newest if
/// it sent more. `None`: an older app, or a line too big to be one, which
/// gets the whole chat the old way.
fn ui_attach_v2(req: &serde_json::Value, id: &str, len: usize) -> Option<String> {
    if req["v"].as_u64() != Some(2) && req.get("have").is_none() {
        return None;
    }
    if len > MAX_UI_SYNC {
        return None;
    }
    let mut have: Vec<(u64, &str)> = req["have"]
        .as_array()
        .map(|pairs| {
            pairs.iter().filter_map(have_pair).collect()
        })
        .unwrap_or_default();
    if have.len() > HAVE_MOST {
        have.sort_unstable_by_key(|p| std::cmp::Reverse(p.0));
        have.truncate(HAVE_MOST);
        have.reverse();
    }
    Some(json!({ "op": "ui_attach", "id": id, "v": 2, "have": have }).to_string())
}

/// Most turns one `ui_page` asks for, as Playdown answers at most.
const PAGE_MOST: u64 = 100;

/// A `ui_page` as it goes to Playdown, rebuilt like `ui_attach_v2`: the id,
/// `before` (a turn index), `n` (1 to 100, 50 when missing) and up to 100
/// `have` pairs. `None` without a valid id or `before`: nothing to answer.
fn ui_page_line(req: &serde_json::Value) -> Option<String> {
    let id = ui_id(req)?;
    let before = req["before"].as_u64()?;
    let n = req["n"].as_u64().unwrap_or(50).clamp(1, PAGE_MOST);
    let have: Vec<(u64, &str)> = req["have"]
        .as_array()
        .map(|pairs| pairs.iter().filter_map(have_pair).take(PAGE_MOST as usize).collect())
        .unwrap_or_default();
    Some(json!({ "op": "ui_page", "id": id, "before": before, "n": n, "have": have }).to_string())
}

/// One `[ix, hash]` pair of `have`: a turn index and a hash of at most 16
/// characters (Playdown's are 7 at most).
fn have_pair(p: &serde_json::Value) -> Option<(u64, &str)> {
    Some((p.get(0)?.as_u64()?, p.get(1)?.as_str().filter(|h| h.len() <= 16)?))
}

/// A device's id for a message (`ui_send` `cid`): up to 64 letters, digits
/// and `. _ : -` (a UUID fits). Playdown checks the same.
fn cid_ok(c: &str) -> bool {
    (1..=64).contains(&c.len()) && c.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}

/// The session id of a `ui_*` request: present, short, and plain.
fn ui_id(req: &serde_json::Value) -> Option<&str> {
    req["id"].as_str().filter(|i| !i.is_empty() && i.len() <= 64)
}

/// Tiny split helper so we don't pull the futures crate: wraps WebSocket
/// halves with the two operations we need.
mod futures_util_split {
    use axum::extract::ws::{Message, WebSocket};
    use futures_core_stream::{SinkHalf, StreamHalf};

    pub fn split_ws(ws: WebSocket) -> (SinkHalf, StreamHalf) {
        let (sink, stream) = futures_core_stream::split(ws);
        (sink, stream)
    }

    pub mod futures_core_stream {
        use super::{Message, WebSocket};

        pub struct SinkHalf(tokio::sync::mpsc::Sender<Message>);
        pub struct StreamHalf(tokio::sync::mpsc::Receiver<Result<Message, axum::Error>>);

        /// Split by pumping the socket in a dedicated task — avoids a
        /// futures-util dependency for Sink/Stream splitting.
        pub fn split(mut ws: WebSocket) -> (SinkHalf, StreamHalf) {
            let (out_tx, mut out_rx) = tokio::sync::mpsc::channel::<Message>(256);
            let (in_tx, in_rx) = tokio::sync::mpsc::channel::<Result<Message, axum::Error>>(256);
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        m = ws.recv() => {
                            match m {
                                Some(m) => { if in_tx.send(m).await.is_err() { break; } }
                                None => break,
                            }
                        }
                        m = out_rx.recv() => {
                            match m {
                                Some(m) => { if ws.send(m).await.is_err() { break; } }
                                None => break,
                            }
                        }
                    }
                }
            });
            (SinkHalf(out_tx), StreamHalf(in_rx))
        }

        impl SinkHalf {
            pub async fn send_text(&mut self, s: String) -> Result<(), ()> {
                self.0.send(Message::Text(s.into())).await.map_err(|_| ())
            }
            pub async fn send_all(&mut self, lines: Vec<String>) -> Result<(), ()> {
                for line in lines {
                    self.send_text(line).await?;
                }
                Ok(())
            }
        }
        impl StreamHalf {
            pub async fn next_msg(&mut self) -> Option<Result<Message, axum::Error>> {
                self.0.recv().await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::Devices;
    use crate::https;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (name, value) in pairs {
            h.append(*name, value.parse().unwrap());
        }
        h
    }

    #[test]
    fn only_this_computers_https_proxy_counts_as_https() {
        let local: SocketAddr = "127.0.0.1:50000".parse().unwrap();
        let local6: SocketAddr = "[::1]:50000".parse().unwrap();
        let lan: SocketAddr = "192.168.1.20:50000".parse().unwrap();
        let tailnet: SocketAddr = "100.90.1.2:50000".parse().unwrap();
        let https = headers(&[("x-forwarded-proto", "https")]);
        assert!(via_https(&local, &https));
        assert!(via_https(&local6, &https));
        // Anyone on the network can send the header.
        assert!(!via_https(&lan, &https));
        assert!(!via_https(&tailnet, &https));
        // This computer without the proxy, or the proxy on plain HTTP.
        assert!(!via_https(&local, &headers(&[])));
        assert!(!via_https(&local, &headers(&[("x-forwarded-proto", "http")])));
    }

    #[test]
    fn only_our_own_page_is_the_same_origin() {
        let host = ("host", "mac.tail1234.ts.net");
        assert!(same_origin(&headers(&[host, ("origin", "https://mac.tail1234.ts.net")])));
        assert!(same_origin(&headers(&[("host", "mac.tail1234.ts.net:8443"), ("origin", "https://mac.tail1234.ts.net:8443")])));
        // A proxy that rewrites Host and passes the name on beside it.
        assert!(same_origin(&headers(&[
            ("host", "127.0.0.1:7423"),
            ("x-forwarded-host", "mac.tail1234.ts.net"),
            ("origin", "https://mac.tail1234.ts.net"),
        ])));
        for origin in [
            "https://evil.example",
            "http://mac.tail1234.ts.net",
            "https://mac.tail1234.ts.net:8443",
            "https://mac.tail1234.ts.net.evil.example",
            "null",
            "",
        ] {
            assert!(!same_origin(&headers(&[host, ("origin", origin)])), "for {origin:?}");
        }
        assert!(!same_origin(&headers(&[host])));
        assert!(!same_origin(&headers(&[("origin", "https://mac.tail1234.ts.net")])));
    }

    #[test]
    fn the_device_cookie_is_found_among_others() {
        let value = "9f2c41d07ab3e615.c2VjcmV0";
        let one = headers(&[("cookie", &format!("theme=dark; {COOKIE}={value}; other=1"))]);
        assert_eq!(cookie_value(&one, COOKIE), Some(value));
        // HTTP/2 may send each cookie in a header of its own.
        let split = headers(&[("cookie", "theme=dark"), ("cookie", &format!("{COOKIE}={value}"))]);
        assert_eq!(cookie_value(&split, COOKIE), Some(value));
        assert_eq!(cookie_value(&headers(&[("cookie", "theme=dark")]), COOKIE), None);
        assert_eq!(cookie_value(&headers(&[]), COOKIE), None);
        // A longer name that ends the same way is another cookie.
        assert_eq!(cookie_value(&headers(&[("cookie", &format!("x{COOKIE}={value}"))]), COOKIE), None);
    }

    #[test]
    fn the_cookie_is_kept_from_scripts_and_from_plain_http() {
        assert_eq!(
            set_cookie("id.secret", COOKIE_AGE),
            "__Host-playdown_device=id.secret; Path=/; Max-Age=34560000; Secure; HttpOnly; SameSite=Strict"
        );
        assert!(set_cookie("", 0).contains("Max-Age=0"));
    }

    /// A real server on a free local port, with its device list in a
    /// temporary folder. `proxied` is what Tailscale Serve adds.
    struct Server {
        base: String,
        host: String,
        ctl: Arc<Control>,
        dir: std::path::PathBuf,
        http: reqwest::Client,
        hub: Arc<Hub>,
    }

    impl Drop for Server {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    /// A companion with no Playdown at the other end of the bridge.
    async fn server() -> Server {
        serve_test(false, false).await.0
    }

    /// `playdown`: the bridge socket is there before the companion looks for
    /// it, so it connects at once; the listener is ours to answer on.
    async fn serve_test(view_only: bool, playdown: bool) -> (Server, Option<tokio::net::UnixListener>) {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("playdown-remote-test-web-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let devices = Devices::load(dir.join("remote-devices.json"));
        let ready = https::State::Ready { url: "https://mac.tail1234.ts.net/".into() };
        let ctl = Control::new(true, false, TOKEN.into(), 7423, devices, ready);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = listener.local_addr().unwrap().to_string();
        // A short name: a socket path has room for about a hundred bytes.
        let socket = dir.join("b.sock");
        let bridge = playdown.then(|| tokio::net::UnixListener::bind(&socket).unwrap());
        let hub = crate::bridge::start(socket.to_string_lossy().into_owned(), view_only);
        // No test starts a real browser.
        let web = WebTab::new(dir.join("web-profile"), Some(dir.join("no-browser")));
        tokio::spawn(serve(listener, TOKEN.into(), hub.clone(), view_only, ctl.clone(), web));
        (Server { base: format!("http://{host}"), host, ctl, dir, http: reqwest::Client::new(), hub }, bridge)
    }

    /// Playdown, at the other end of the bridge socket.
    struct Playdown {
        lines: tokio::io::Lines<tokio::io::BufReader<tokio::net::unix::OwnedReadHalf>>,
        write: tokio::net::unix::OwnedWriteHalf,
    }

    impl Playdown {
        /// The next line the companion sends, whatever it is.
        async fn line(&mut self) -> serde_json::Value {
            let wait = std::time::Duration::from_secs(5);
            let line = tokio::time::timeout(wait, self.lines.next_line()).await.expect("a line from the companion");
            serde_json::from_str(&line.unwrap().unwrap()).unwrap()
        }

        /// The next line with this `op`. What comes before it is skipped.
        async fn next(&mut self, op: &str) -> serde_json::Value {
            loop {
                let line = self.line().await;
                if line["op"] == op {
                    return line;
                }
            }
        }

        async fn say(&mut self, line: serde_json::Value) {
            self.write.write_all(format!("{line}\n").as_bytes()).await.unwrap();
        }
    }

    async fn server_and_playdown(view_only: bool) -> (Server, Playdown) {
        let (s, bridge) = serve_test(view_only, true).await;
        let wait = std::time::Duration::from_secs(5);
        let (stream, _) = tokio::time::timeout(wait, bridge.unwrap().accept()).await.expect("the companion connects").unwrap();
        let (read, write) = stream.into_split();
        (s, Playdown { lines: tokio::io::BufReader::new(read).lines(), write })
    }

    /// Send one text frame as a client does. A client's frame is masked; a
    /// mask of zeros leaves the text as it is.
    async fn say(stream: &mut tokio::net::TcpStream, line: serde_json::Value) {
        let text = line.to_string();
        let mut frame = vec![0x81];
        if text.len() < 126 {
            frame.push(0x80 | text.len() as u8);
        } else {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(text.len() as u16).to_be_bytes());
        }
        frame.extend_from_slice(&[0, 0, 0, 0]);
        frame.extend_from_slice(text.as_bytes());
        stream.write_all(&frame).await.unwrap();
    }

    /// The next frame, when one comes within a moment.
    async fn frame_soon(stream: &mut tokio::net::TcpStream) -> Option<serde_json::Value> {
        tokio::time::timeout(std::time::Duration::from_millis(400), first_frame(stream)).await.ok()
    }

    impl Server {
        fn origin(&self) -> String {
            format!("https://{}", self.host)
        }

        /// A request as it arrives through the HTTPS address, from our page.
        fn proxied(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
            self.http
                .request(method, format!("{}{path}", self.base))
                .header("x-forwarded-proto", "https")
                .header("origin", self.origin())
        }

        fn open_pairing(&self) -> String {
            self.ctl.open_pairing();
            self.ctl.pairing.status(crate::devices::now()).unwrap().code
        }

        /// Pair a device and return its cookie as the browser would send it.
        async fn pair(&self, name: &str) -> String {
            let code = self.open_pairing();
            let res = self
                .proxied(reqwest::Method::POST, "/api/pair")
                .body(json!({ "code": code, "name": name }).to_string())
                .send()
                .await
                .unwrap();
            assert_eq!(res.status(), 200);
            let set = res.headers()["set-cookie"].to_str().unwrap().to_string();
            assert!(set.ends_with("; Path=/; Max-Age=34560000; Secure; HttpOnly; SameSite=Strict"), "{set}");
            set.split(';').next().unwrap().to_string()
        }

        /// Ask for a WebSocket by hand and return the status, with the open
        /// connection when it was accepted.
        async fn ws(&self, path: &str, extra: &[(&str, &str)]) -> (u16, tokio::net::TcpStream) {
            let mut stream = tokio::net::TcpStream::connect(&self.host).await.unwrap();
            let mut req = format!(
                "GET {path} HTTP/1.1\r\nHost: {}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
                 Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n",
                self.host
            );
            for (name, value) in extra {
                req.push_str(&format!("{name}: {value}\r\n"));
            }
            req.push_str("\r\n");
            stream.write_all(req.as_bytes()).await.unwrap();
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                if stream.read(&mut byte).await.unwrap() == 0 {
                    break;
                }
                head.push(byte[0]);
            }
            let status = String::from_utf8_lossy(&head).split_whitespace().nth(1).unwrap_or("0").parse().unwrap_or(0);
            (status, stream)
        }

        async fn ws_status(&self, path: &str, extra: &[(&str, &str)]) -> u16 {
            self.ws(path, extra).await.0
        }
    }

    #[tokio::test]
    async fn off_the_https_address_the_device_routes_are_not_there() {
        let s = server().await;
        let cookie = s.pair("iPhone").await;
        // Straight to the port, as from the LAN, even with a good cookie and
        // the header a proxy would add missing.
        for (method, path) in [
            (reqwest::Method::GET, "/api/session"),
            (reqwest::Method::POST, "/api/pair"),
            (reqwest::Method::POST, "/api/unpair"),
        ] {
            let res = s
                .http
                .request(method, format!("{}{path}", s.base))
                .header("origin", s.origin())
                .header("cookie", &cookie)
                .body("{}")
                .send()
                .await
                .unwrap();
            assert_eq!(res.status(), 404, "for {path}");
        }
        assert_eq!(s.ws_status("/ws", &[("Origin", &s.origin()), ("Cookie", &cookie)]).await, 401);
        // The page itself and the link of this run work there as before.
        assert_eq!(s.http.get(format!("{}/", s.base)).send().await.unwrap().status(), 200);
        assert_eq!(s.http.get(format!("{}/auth?token={TOKEN}", s.base)).send().await.unwrap().status(), 204);
        assert_eq!(s.http.get(format!("{}/auth?token=nope", s.base)).send().await.unwrap().status(), 401);
    }

    #[tokio::test]
    async fn a_code_pairs_a_device_and_its_cookie_brings_it_back() {
        let s = server().await;
        // Not paired yet.
        let res = s.proxied(reqwest::Method::GET, "/api/session").send().await.unwrap();
        assert_eq!(res.status(), 401);
        assert_eq!(res.headers()["cache-control"], "no-store");

        let cookie = s.pair("  iPhone\n").await;
        let res = s.proxied(reqwest::Method::GET, "/api/session").header("cookie", &cookie).send().await.unwrap();
        assert_eq!(res.status(), 200);
        // Every visit renews the cookie for another 400 days.
        assert!(res.headers()["set-cookie"].to_str().unwrap().starts_with(&cookie));
        let body: serde_json::Value = res.json().await.unwrap();
        assert_eq!(body["device"]["name"], "iPhone");
        assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(body["view_only"], false);

        // A cookie that is almost right.
        let forged = format!("{}x", cookie);
        let res = s.proxied(reqwest::Method::GET, "/api/session").header("cookie", forged).send().await.unwrap();
        assert_eq!(res.status(), 401);
    }

    #[tokio::test]
    async fn pairing_says_why_it_refuses() {
        let s = server().await;
        let post = |body: String| s.proxied(reqwest::Method::POST, "/api/pair").body(body).send();
        let error = |res: reqwest::Response| async move { res.json::<serde_json::Value>().await.unwrap() };

        // Pairing is not open.
        let res = post(json!({ "code": "123456", "name": "x" }).to_string()).await.unwrap();
        assert_eq!(res.status(), 409);
        assert_eq!(error(res).await, json!({ "error": "closed" }));

        let code = s.open_pairing();
        let wrong = if code == "000000" { "000001" } else { "000000" };
        let res = post(json!({ "code": wrong, "name": "x" }).to_string()).await.unwrap();
        assert_eq!(res.status(), 403);
        assert_eq!(error(res).await, json!({ "error": "wrong_code", "left": 4 }));

        // Not JSON, and far too much of it.
        assert_eq!(post("code=123456".into()).await.unwrap().status(), 400);
        assert_eq!(post("x".repeat(5000)).await.unwrap().status(), 413);

        // Another site's page: the browser says where the request came from.
        let res = s
            .http
            .post(format!("{}/api/pair", s.base))
            .header("x-forwarded-proto", "https")
            .header("origin", "https://evil.example")
            .body(json!({ "code": code, "name": "x" }).to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 403);
        assert_eq!(error(res).await, json!({ "error": "origin" }));
        assert!(s.ctl.devices.snapshot().is_empty());
    }

    #[tokio::test]
    async fn the_socket_opens_for_the_link_or_for_a_paired_device_from_our_page() {
        let s = server().await;
        let cookie = s.pair("iPhone").await;
        let origin = s.origin();
        let via = ("X-Forwarded-Proto", "https");

        // The link of this run, on any address.
        assert_eq!(s.ws_status(&format!("/ws?token={TOKEN}"), &[]).await, 101);
        assert_eq!(s.ws_status("/ws?token=nope", &[]).await, 401);
        // A wrong token is not rescued by a good cookie: the page decides which way it comes in.
        assert_eq!(s.ws_status("/ws?token=nope", &[via, ("Origin", &origin), ("Cookie", &cookie)]).await, 401);
        assert_eq!(s.ws_status("/ws", &[]).await, 401);

        // A paired device.
        assert_eq!(s.ws_status("/ws", &[via, ("Origin", &origin), ("Cookie", &cookie)]).await, 101);
        // The same cookie sent along by another site's page.
        assert_eq!(s.ws_status("/ws", &[via, ("Origin", "https://evil.example"), ("Cookie", &cookie)]).await, 401);
        assert_eq!(s.ws_status("/ws", &[via, ("Cookie", &cookie)]).await, 401);
        assert_eq!(s.ws_status("/ws", &[via, ("Origin", &origin)]).await, 401);
    }

    /// Read until the server closes the connection. `false`: it stayed open.
    async fn closes(stream: &mut tokio::net::TcpStream) -> bool {
        let mut buf = [0u8; 4096];
        let wait = std::time::Duration::from_secs(3);
        loop {
            match tokio::time::timeout(wait, stream.read(&mut buf)).await {
                Ok(Ok(0)) | Ok(Err(_)) => return true,
                Ok(Ok(_)) => {}
                Err(_) => return false,
            }
        }
    }

    #[tokio::test]
    async fn removing_a_device_cuts_its_connection_and_only_its() {
        let s = server().await;
        let phone = s.pair("iPhone").await;
        let tablet = s.pair("iPad").await;
        let origin = s.origin();
        let via = ("X-Forwarded-Proto", "https");
        let (status, mut phone_socket) = s.ws("/ws", &[via, ("Origin", &origin), ("Cookie", &phone)]).await;
        assert_eq!(status, 101);
        let (_, mut tablet_socket) = s.ws("/ws", &[via, ("Origin", &origin), ("Cookie", &tablet)]).await;
        let (_, mut link_socket) = s.ws(&format!("/ws?token={TOKEN}"), &[]).await;

        // Both show as online while attached.
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let list = s.ctl.devices.snapshot();
        assert!(list.iter().all(|d| d.online), "{list:?}");

        let phone_id = list.iter().find(|d| d.name == "iPhone").unwrap().id.clone();
        s.ctl.run(crate::control::Command::Revoke(phone_id));
        assert!(closes(&mut phone_socket).await);
        assert!(!closes(&mut tablet_socket).await);
        assert!(!closes(&mut link_socket).await);

        // Its cookie is of no use any more.
        let res = s.proxied(reqwest::Method::GET, "/api/session").header("cookie", &phone).send().await.unwrap();
        assert_eq!(res.status(), 401);
        assert_eq!(s.ws_status("/ws", &[via, ("Origin", &origin), ("Cookie", &phone)]).await, 401);
        let left = s.ctl.devices.snapshot();
        assert_eq!(left.iter().map(|d| (d.name.as_str(), d.online)).collect::<Vec<_>>(), [("iPad", true)]);
    }

    #[tokio::test]
    async fn a_device_can_forget_itself() {
        let s = server().await;
        let cookie = s.pair("iPhone").await;
        // Not from another site's page.
        let res = s
            .http
            .post(format!("{}/api/unpair", s.base))
            .header("x-forwarded-proto", "https")
            .header("origin", "https://evil.example")
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 403);
        assert_eq!(s.ctl.devices.snapshot().len(), 1);

        let res = s.proxied(reqwest::Method::POST, "/api/unpair").header("cookie", &cookie).send().await.unwrap();
        assert_eq!(res.status(), 204);
        assert!(res.headers()["set-cookie"].to_str().unwrap().contains("Max-Age=0"));
        assert!(s.ctl.devices.snapshot().is_empty());
        let res = s.proxied(reqwest::Method::POST, "/api/unpair").header("cookie", &cookie).send().await.unwrap();
        assert_eq!(res.status(), 401);
    }

    #[tokio::test]
    async fn the_first_message_tells_the_page_who_it_is() {
        let s = server().await;
        let cookie = s.pair("iPhone").await;
        let hello = |mut stream: tokio::net::TcpStream| async move {
            // One unmasked text frame: 0x81, a length byte (126 = two more), the text.
            let mut head = [0u8; 2];
            stream.read_exact(&mut head).await.unwrap();
            assert_eq!(head[0], 0x81);
            let len = if head[1] == 126 {
                let mut more = [0u8; 2];
                stream.read_exact(&mut more).await.unwrap();
                u16::from_be_bytes(more) as usize
            } else {
                head[1] as usize
            };
            let mut text = vec![0u8; len];
            stream.read_exact(&mut text).await.unwrap();
            serde_json::from_slice::<serde_json::Value>(&text).unwrap()
        };
        let (_, paired) = s.ws("/ws", &[("X-Forwarded-Proto", "https"), ("Origin", &s.origin()), ("Cookie", &cookie)]).await;
        let first = hello(paired).await;
        assert_eq!(first["ev"], "hello");
        assert_eq!(first["device"], "iPhone");
        assert_eq!(first["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(first["view_only"], false);
        let (_, link) = s.ws(&format!("/ws?token={TOKEN}"), &[]).await;
        let first = hello(link).await;
        assert_eq!(first["device"], serde_json::Value::Null);
        assert_eq!(first["version"], env!("CARGO_PKG_VERSION"));
    }

    /// The first text frame the server sends on an accepted socket.
    async fn first_frame(stream: &mut tokio::net::TcpStream) -> serde_json::Value {
        let mut head = [0u8; 2];
        stream.read_exact(&mut head).await.unwrap();
        assert_eq!(head[0], 0x81);
        let len = if head[1] == 126 {
            let mut more = [0u8; 2];
            stream.read_exact(&mut more).await.unwrap();
            u16::from_be_bytes(more) as usize
        } else {
            head[1] as usize
        };
        let mut text = vec![0u8; len];
        stream.read_exact(&mut text).await.unwrap();
        serde_json::from_slice(&text).unwrap()
    }

    const APP: &str = r#""deviceName":"Pixel 8","platform":"Android 14","nonce":"0123456789abcdef""#;

    impl Server {
        fn app_code(&self) -> String {
            self.ctl.pairing.status(crate::devices::now()).unwrap().app_code
        }

        /// What an app sends to be let in, straight to the port as from the
        /// network: no proxy, no page.
        fn ask(&self, code: &str) -> reqwest::RequestBuilder {
            self.http.post(format!("{}/pair", self.base)).body(format!(r#"{{"code":"{code}",{APP}}}"#))
        }

        /// Ask, and have the person answer as soon as they are asked.
        async fn ask_and_answer(&self, code: &str, approve: bool, access: Access) -> (u16, serde_json::Value) {
            let asking = tokio::spawn(self.ask(code).send());
            while !asking.is_finished() {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                self.ctl.run(crate::control::Command::Decide { pid: None, approve, access });
            }
            let res = asking.await.unwrap().unwrap();
            (res.status().as_u16(), res.json().await.unwrap())
        }
    }

    #[tokio::test]
    async fn anyone_may_ask_what_this_is_and_whether_pairing_is_open() {
        let s = server().await;
        let ask = || async { s.http.get(format!("{}/info", s.base)).send().await.unwrap().json::<serde_json::Value>().await.unwrap() };
        let closed = ask().await;
        assert_eq!(closed["proto"], PROTO);
        assert_eq!(closed["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(closed["pairing"], false);
        assert!(closed["name"].as_str().is_some_and(|n| !n.is_empty() && !n.contains('.')), "{closed}");
        // Nothing in it tells a device how to get in.
        assert_eq!(closed.as_object().unwrap().len(), 4);
        s.open_pairing();
        assert_eq!(ask().await["pairing"], true);
        s.ctl.close_pairing();
        assert_eq!(ask().await["pairing"], false);
    }

    #[tokio::test]
    async fn an_app_gets_its_token_after_a_yes_and_comes_in_with_it() {
        let s = server().await;
        s.open_pairing();
        let (status, body) = s.ask_and_answer(&s.app_code(), true, Access::View).await;
        assert_eq!(status, 200, "{body}");
        let token = body["token"].as_str().unwrap().to_string();
        assert_eq!(body["access"], "view");
        assert!(body["computerName"].as_str().is_some_and(|n| !n.is_empty()));
        let list = s.ctl.devices.snapshot();
        assert_eq!(list.len(), 1);
        assert_eq!(body["deviceId"], list[0].id);
        assert_eq!((list[0].name.as_str(), list[0].platform.as_str(), list[0].kind, list[0].access), ("Pixel 8", "Android 14", Kind::App, Access::View));

        // Straight to the port, as from the Wi-Fi: no proxy, no page, no cookie.
        let (status, mut socket) = s.ws(&format!("/ws?dt={token}"), &[]).await;
        assert_eq!(status, 101);
        let hello = first_frame(&mut socket).await;
        assert_eq!(hello["ev"], "hello");
        assert_eq!(hello["device"], "Pixel 8");
        assert_eq!(hello["proto"], PROTO);
        assert_eq!(hello["view_only"], true, "this device may look only, whatever the companion's mode");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let now = &s.ctl.devices.snapshot()[0];
        assert_eq!((now.online, now.via), (true, "lan"));

        // Removed on the computer: cut off, and the token is of no use.
        s.ctl.run(crate::control::Command::Revoke(now.id.clone()));
        assert!(closes(&mut socket).await);
        assert_eq!(s.ws_status(&format!("/ws?dt={token}"), &[]).await, 401);
    }

    #[tokio::test]
    async fn the_code_alone_lets_no_app_in() {
        let s = server().await;
        let wrong = |res: (u16, serde_json::Value)| assert_eq!((res.0, res.1["error"].as_str()), (403, Some("invalid_or_expired")));
        let told = |r: reqwest::Response| async move { (r.status().as_u16(), r.json::<serde_json::Value>().await.unwrap()) };
        // No window: the same answer as a wrong code.
        wrong(told(s.ask("K7Q2-9XMF").send().await.unwrap()).await);
        s.open_pairing();
        let code = s.app_code();
        wrong(told(s.ask("AAAA-AAAA").send().await.unwrap()).await);
        // The digits of the page are not the app's code.
        wrong(told(s.ask(&s.ctl.pairing.status(crate::devices::now()).unwrap().code).send().await.unwrap()).await);
        // Something to make the digits from is required.
        for body in [format!(r#"{{"code":"{code}","deviceName":"x"}}"#), format!(r#"{{"code":"{code}","nonce":"short"}}"#), "not json".into()] {
            let res = s.http.post(format!("{}/pair", s.base)).body(body).send().await.unwrap();
            assert_eq!(res.status(), 400);
        }
        // A person says no.
        let (status, body) = s.ask_and_answer(&code, false, Access::Full).await;
        assert_eq!((status, body["error"].as_str()), (403, Some("declined")));
        // The window closes while the app waits.
        let asking = tokio::spawn(s.ask(&code).send());
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        // One at a time.
        let second = told(s.ask(&code).send().await.unwrap()).await;
        assert_eq!((second.0, second.1["error"].as_str()), (429, Some("busy")));
        s.ctl.close_pairing();
        let first = told(asking.await.unwrap().unwrap()).await;
        assert_eq!((first.0, first.1["error"].as_str()), (409, Some("cancelled")));
        assert!(s.ctl.devices.snapshot().is_empty());
    }

    #[tokio::test]
    async fn an_app_that_stops_waiting_frees_the_place_for_the_next() {
        let s = server().await;
        s.open_pairing();
        let code = s.app_code();
        let body = format!(r#"{{"code":"{code}",{APP}}}"#);
        // As the app does it: one request on a connection of its own, which
        // it closes when the person on the phone presses Cancel.
        let mut waiting = tokio::net::TcpStream::connect(&s.host).await.unwrap();
        let req = format!("POST /pair HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", s.host, body.len());
        waiting.write_all(req.as_bytes()).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        let busy = s.ask(&code).send().await.unwrap();
        assert_eq!(busy.status(), 429);
        drop(waiting);
        // Nobody is asking any more, so the next app is not told "busy".
        let mut status = 429;
        for _ in 0..50 {
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
            let asking = tokio::spawn(s.ask(&code).send());
            tokio::time::sleep(std::time::Duration::from_millis(60)).await;
            s.ctl.run(crate::control::Command::Decide { pid: None, approve: false, access: Access::View });
            status = asking.await.unwrap().unwrap().status().as_u16();
            if status != 429 {
                break;
            }
        }
        assert_eq!(status, 403, "the place of an app that left was not freed");
    }

    #[tokio::test]
    async fn a_token_is_no_cookie_and_a_cookie_is_no_token() {
        let s = server().await;
        let cookie = s.pair("iPhone").await;
        let secret = cookie.split_once('=').unwrap().1.to_string();
        let (_, body) = s.ask_and_answer(&s.app_code(), true, Access::Full).await;
        let token = body["token"].as_str().unwrap().to_string();
        let (origin, via) = (s.origin(), ("X-Forwarded-Proto", "https"));
        // Each gets in its own way.
        assert_eq!(s.ws_status("/ws", &[via, ("Origin", &origin), ("Cookie", &cookie)]).await, 101);
        assert_eq!(s.ws_status(&format!("/ws?dt={token}"), &[]).await, 101);
        // The browser device's secret, sent as a token over the plain network.
        assert_eq!(s.ws_status(&format!("/ws?dt={secret}"), &[]).await, 401);
        assert_eq!(s.ws_status(&format!("/ws?dt={secret}"), &[via, ("Origin", &origin)]).await, 401);
        // The app's token, put into a cookie on the HTTPS address.
        let as_cookie = format!("{COOKIE}={token}");
        assert_eq!(s.ws_status("/ws", &[via, ("Origin", &origin), ("Cookie", &as_cookie)]).await, 401);
        let res = s.proxied(reqwest::Method::GET, "/api/session").header("cookie", &as_cookie).send().await.unwrap();
        assert_eq!(res.status(), 401);
        for junk in ["", "nope", "0000000000000000.x", &token[..token.len() - 1]] {
            assert_eq!(s.ws_status(&format!("/ws?dt={junk}"), &[]).await, 401, "{junk:?}");
        }
    }

    #[tokio::test]
    async fn what_a_device_may_do_is_its_own_and_changing_it_brings_it_back_in_the_new_mode() {
        let owned = server().await;
        // A shared borrow, so that the two closures below can be called more than once.
        let s = &owned;
        let phone = s.pair("iPhone").await;
        let tablet = s.pair("iPad").await;
        let (origin, via) = (s.origin(), ("X-Forwarded-Proto", "https"));
        let page_mode = |cookie: String| async move {
            let page = s.proxied(reqwest::Method::GET, "/").header("cookie", cookie).send().await.unwrap().text().await.unwrap();
            page.contains("const VIEW_ONLY = true;")
        };
        let session_mode = |cookie: String| async move {
            let res = s.proxied(reqwest::Method::GET, "/api/session").header("cookie", cookie).send().await.unwrap();
            res.json::<serde_json::Value>().await.unwrap()["view_only"].clone()
        };
        assert!(!page_mode(phone.clone()).await);
        let (_, mut phone_socket) = s.ws("/ws", &[via, ("Origin", &origin), ("Cookie", &phone)]).await;
        let (_, mut tablet_socket) = s.ws("/ws", &[via, ("Origin", &origin), ("Cookie", &tablet)]).await;
        assert_eq!(first_frame(&mut phone_socket).await["view_only"], false);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(s.ctl.devices.snapshot()[0].via, "https");

        let phone_id = s.ctl.devices.snapshot().iter().find(|d| d.name == "iPhone").unwrap().id.clone();
        s.ctl.run(crate::control::Command::Access { id: phone_id.clone(), access: Access::View });
        // Its connection is closed, so that it comes back and is told. The other one stays.
        assert!(closes(&mut phone_socket).await);
        assert!(!closes(&mut tablet_socket).await);
        let (status, mut again) = s.ws("/ws", &[via, ("Origin", &origin), ("Cookie", &phone)]).await;
        assert_eq!(status, 101, "it is still paired");
        assert_eq!(first_frame(&mut again).await["view_only"], true);
        assert_eq!(session_mode(phone.clone()).await, true);
        assert!(page_mode(phone.clone()).await, "the page it loads is the one without keys");
        // Only this device: the other one, and a visitor without a cookie, are as before.
        assert_eq!(session_mode(tablet.clone()).await, false);
        assert!(!page_mode(tablet.clone()).await);
        assert!(!s.http.get(format!("{}/", s.base)).send().await.unwrap().text().await.unwrap().contains("const VIEW_ONLY = true;"));
        // The same again changes nothing and closes nothing.
        s.ctl.run(crate::control::Command::Access { id: phone_id, access: Access::View });
        assert!(!closes(&mut again).await);
    }

    #[tokio::test]
    async fn an_app_that_asks_whether_we_are_there_is_answered() {
        let s = server().await;
        let (_, mut socket) = s.ws(&format!("/ws?token={TOKEN}"), &[]).await;
        assert_eq!(first_frame(&mut socket).await["ev"], "hello");
        say(&mut socket, json!({ "op": "ping" })).await;
        assert_eq!(first_frame(&mut socket).await, json!({ "ev": "pong" }));
    }

    impl Server {
        /// Pair an app that may do this much, and return its token.
        async fn app(&self, access: Access) -> String {
            self.open_pairing();
            let (status, body) = self.ask_and_answer(&self.app_code(), true, access).await;
            assert_eq!(status, 200, "{body}");
            body["token"].as_str().unwrap().to_string()
        }

        /// An open connection, past its `hello`.
        async fn connected(&self, path: &str, extra: &[(&str, &str)]) -> tokio::net::TcpStream {
            let (status, mut socket) = self.ws(path, extra).await;
            assert_eq!(status, 101, "{path}");
            assert_eq!(first_frame(&mut socket).await["ev"], "hello");
            socket
        }
    }

    #[tokio::test]
    async fn playdown_is_told_that_apps_may_ask_and_whether_anyone_may_write() {
        for view_only in [false, true] {
            let (_s, mut playdown) = server_and_playdown(view_only).await;
            let hello = playdown.next("hello").await;
            assert_eq!(hello["caps"], json!(["claude-ui", "rpc"]));
            assert_eq!(hello["view_only"], view_only);
        }
    }

    #[tokio::test]
    async fn what_an_app_asks_playdown_is_answered_to_it_alone() {
        let (s, mut playdown) = server_and_playdown(false).await;
        let mut full = s.connected(&format!("/ws?dt={}", s.app(Access::Full).await), &[]).await;
        let mut looks = s.connected(&format!("/ws?dt={}", s.app(Access::View).await), &[]).await;

        // Whose it is and what it may do is ours to say, never the device's.
        say(&mut full, json!({ "op": "rpc", "rid": 7, "cmd": "read_file", "args": { "path": "/p/a.txt" }, "cid": 999, "ro": true })).await;
        let asked = playdown.next("rpc").await;
        assert_eq!((&asked["rid"], &asked["cmd"], &asked["args"]["path"]), (&json!(7), &json!("read_file"), &json!("/p/a.txt")));
        assert_eq!(asked["ro"], false, "it may do everything");
        let full_id = asked["cid"].as_u64().unwrap();
        assert_ne!(full_id, 999);

        say(&mut looks, json!({ "op": "rpc", "rid": 8, "cmd": "read_file", "args": { "path": "/p/a.txt" }, "ro": false })).await;
        let asked = playdown.next("rpc").await;
        assert_eq!(asked["ro"], true, "it may look only, whatever it says");
        let looks_id = asked["cid"].as_u64().unwrap();
        assert_ne!(looks_id, full_id);

        // The answer goes to the one that asked.
        let answer = json!({ "cid": full_id, "ev": "rpc_result", "ok": true, "result": "hello", "rid": 7 });
        playdown.say(answer.clone()).await;
        assert_eq!(first_frame(&mut full).await, answer);
        assert_eq!(frame_soon(&mut looks).await, None);
        // So does a change in the folder it watches, also when the keys come in another order.
        playdown.say(json!({ "ev": "fs_change", "paths": ["/p/a.txt"], "cid": looks_id })).await;
        assert_eq!(first_frame(&mut looks).await["paths"], json!(["/p/a.txt"]));
        assert_eq!(frame_soon(&mut full).await, None);
        // An answer that names nobody, or somebody who is not there, reaches nobody.
        playdown.say(json!({ "ev": "rpc_result", "ok": true, "result": "x", "rid": 7 })).await;
        playdown.say(json!({ "cid": 424242, "ev": "rpc_result", "ok": true, "result": "x", "rid": 7 })).await;
        assert_eq!(frame_soon(&mut full).await, None);
        assert_eq!(frame_soon(&mut looks).await, None);

        // Refused here, without a word to Playdown: a write from a device
        // that looks only, and a command that is not on the list.
        say(&mut looks, json!({ "op": "rpc", "rid": 9, "cmd": "write_file", "args": { "path": "/p/a.txt", "contents": "x" } })).await;
        assert_eq!(first_frame(&mut looks).await, json!({ "ev": "rpc_result", "rid": 9, "ok": false, "error": "this device is view-only" }));
        say(&mut full, json!({ "op": "rpc", "rid": 10, "cmd": "term_open", "args": {} })).await;
        assert_eq!(first_frame(&mut full).await, json!({ "ev": "rpc_result", "rid": 10, "ok": false, "error": "not available remotely" }));
        // The one that may write, may.
        say(&mut full, json!({ "op": "rpc", "rid": 11, "cmd": "write_file", "args": { "path": "/p/a.txt", "contents": "x" } })).await;
        let next = playdown.line().await;
        assert_eq!((&next["op"], &next["rid"], &next["ro"]), (&json!("rpc"), &json!(11), &json!(false)), "the two refused ones never arrived");

        // It leaves: Playdown is told, so the folder it watched is let go.
        drop(full);
        assert_eq!(playdown.next("client_gone").await["cid"], full_id);
    }

    #[tokio::test]
    async fn chat_sync_v2_attach_page_and_answers() {
        let (s, mut playdown) = server_and_playdown(false).await;
        let mut app = s.connected(&format!("/ws?dt={}", s.app(Access::Full).await), &[]).await;
        let mut looks = s.connected(&format!("/ws?dt={}", s.app(Access::View).await), &[]).await;

        // A newer app's attach reaches Playdown with what it has, and with
        // nothing else it put in.
        say(&mut app, json!({ "op": "ui_attach", "id": "s1", "v": 2, "have": [[0, "a"], [1, "b"]], "extra": 1 })).await;
        assert_eq!(playdown.next("ui_attach").await, json!({ "op": "ui_attach", "id": "s1", "v": 2, "have": [[0, "a"], [1, "b"]] }));
        // Again, with more than Playdown keeps: its newest 50.
        let many: Vec<_> = (0..60u64).map(|ix| json!([ix, "h"])).collect();
        say(&mut app, json!({ "op": "ui_attach", "id": "s1", "v": 2, "have": many })).await;
        let again = playdown.next("ui_attach").await;
        let have = again["have"].as_array().unwrap();
        assert_eq!((have.len(), &have[0], &have[49]), (50, &json!([10, "h"]), &json!([59, "h"])));

        // Older turns only read: a device that may look only may ask. Too big
        // a request goes nowhere.
        let huge = "x".repeat(MAX_UI_SYNC);
        say(&mut looks, json!({ "op": "ui_page", "id": "s1", "before": 1, "n": 50, "pad": huge })).await;
        // No turn index, or not a whole one: nothing to answer, not sent.
        say(&mut looks, json!({ "op": "ui_page", "id": "s1", "before": -1 })).await;
        say(&mut looks, json!({ "op": "ui_page", "id": "s1", "before": "9" })).await;
        // Rebuilt like the attach: `n` 1 to 100, junk pairs and fields left out.
        say(&mut looks, json!({ "op": "ui_page", "id": "s1", "before": 10, "n": 500, "have": [[3, "a"], ["x", "b"], [4, "c".repeat(17)]], "pad": 1 })).await;
        assert_eq!(
            playdown.next("ui_page").await,
            json!({ "op": "ui_page", "id": "s1", "before": 10, "n": 100, "have": [[3, "a"]] }),
            "the big one and the ones without a turn index never arrived"
        );
        say(&mut looks, json!({ "op": "ui_page", "id": "s1", "before": 0 })).await;
        assert_eq!(playdown.next("ui_page").await["n"], 50, "50 when the app does not say");

        // A message keeps the id the app gave it. One with an id that is not
        // plain is not sent at all (a retry could not be told from it).
        say(&mut app, json!({ "op": "ui_send", "id": "s1", "text": "hi", "cid": "bad id" })).await;
        say(&mut app, json!({ "op": "ui_send", "id": "s1", "text": "hi", "cid": "m-1" })).await;
        assert_eq!(playdown.next("ui_send").await["cid"], "m-1");
        // A device that may look only: told at once that it was not sent.
        say(&mut looks, json!({ "op": "ui_send", "id": "s1", "text": "hi", "cid": "m-2" })).await;
        assert_eq!(first_frame(&mut looks).await, json!({ "ev": "ui_ack", "id": "s1", "cid": "m-2", "ok": false, "why": "readonly" }));

        // The page watches the same chat: it reads every `ui` line as the
        // chat from `from` on, so from now on Playdown is asked for it whole.
        let mut page = s.connected(&format!("/ws?token={TOKEN}"), &[]).await;
        say(&mut page, json!({ "op": "ui_attach", "id": "s1" })).await;
        assert_eq!(playdown.next("ui_attach").await, json!({ "op": "ui_attach", "id": "s1" }));
        say(&mut app, json!({ "op": "ui_attach", "id": "s1", "v": 2, "have": [[0, "a"]] })).await;
        assert_eq!(playdown.next("ui_attach").await, json!({ "op": "ui_attach", "id": "s1" }));

        // What a chat shows goes to the devices that have it open, and to no
        // other; whether a message was sent goes to everyone.
        let page_ev = json!({ "ev": "ui_page", "id": "s1", "before": 10, "n": 230, "turns": [] });
        let ack = json!({ "ev": "ui_ack", "id": "s1", "cid": "m-1", "ok": false, "why": "busy" });
        playdown.say(page_ev.clone()).await;
        playdown.say(ack.clone()).await;
        for socket in [&mut app, &mut page] {
            assert_eq!(first_frame(socket).await, page_ev);
            assert_eq!(first_frame(socket).await, ack);
        }
        assert_eq!(first_frame(&mut looks).await, ack, "it never opened the chat");

        // The page leaves: the app's own line goes as it is again.
        say(&mut page, json!({ "op": "ui_detach", "id": "s1" })).await;
        say(&mut app, json!({ "op": "ui_attach", "id": "s1", "v": 2, "have": [[0, "a"]] })).await;
        assert_eq!(playdown.next("ui_attach").await["have"], json!([[0, "a"]]));
    }

    #[tokio::test]
    async fn an_app_may_take_a_chat_in_parts() {
        let (s, mut playdown) = server_and_playdown(false).await;
        let mut new = s.connected(&format!("/ws?dt={}", s.app(Access::Full).await), &[]).await;
        let mut old = s.connected(&format!("/ws?dt={}", s.app(Access::Full).await), &[]).await;
        say(&mut old, json!({ "op": "ui_attach", "id": "s1", "v": 2, "have": [[2, "c"]] })).await;
        playdown.next("ui_attach").await;
        // What it has is ours to compare: Playdown is asked for its window.
        say(&mut new, json!({ "op": "ui_attach", "id": "s1", "v": 2, "have": [[2, "c"]], "first": 2 })).await;
        assert_eq!(playdown.next("ui_attach").await, json!({ "op": "ui_attach", "id": "s1", "v": 2, "have": [] }));
        let turn = |ix: u64, h: &str| json!({ "ix": ix, "h": h, "rows": [{ "t": "text", "x": h.repeat(200) }] });
        let ui = |from: usize, turns: &[serde_json::Value]| {
            let win: Vec<_> = turns.iter().map(|t| json!([t["ix"], t["h"]])).collect();
            json!({ "ev": "ui", "id": "s1", "offset": 0, "from": from, "n": turns.len(), "win": win, "meta": {}, "pending": [], "turns": turns[from..] })
        };
        let first = ui(0, &[turn(0, "a"), turn(1, "b"), turn(2, "c")]);
        playdown.say(first.clone()).await;
        assert_eq!(first_frame(&mut old).await, first, "an older app: as it came");
        let got = first_frame(&mut new).await;
        assert_eq!((&got["win"], &got["turns"]), (&json!([[1, "b"], [2, "c"]]), &json!([turn(1, "b")])));
        // Closed and opened by the old way: as it came, too.
        say(&mut new, json!({ "op": "ui_attach", "id": "s1", "v": 2, "have": [] })).await;
        playdown.next("ui_attach").await;
        playdown.say(first.clone()).await;
        assert_eq!(first_frame(&mut new).await, first);
    }

    #[test]
    fn a_line_says_which_chat_it_shows() {
        for ev in ["ui", "ui_page", "ui_pic", "ui_steps"] {
            // Every key that comes before `ev` and `id` on the wire.
            let line = json!({ "ev": ev, "id": "c1", "before": 1, "agent": "a", "cmds": [["id", "x"]], "count": 1, "data": "AA", "from": 0, "turns": [{ "id": "t9" }] }).to_string();
            assert_eq!(chat_of(&line), Some("c1"), "{ev}");
        }
        for ev in ["ui_ack", "ui_answer", "ui_history", "sessions", "output"] {
            assert_eq!(chat_of(&json!({ "ev": ev, "id": "c1" }).to_string()), None, "{ev}");
        }
        let file = json!({ "ev": "rpc_result", "result": r#"{"ev":"ui","from":0,"id":"c1"}"# }).to_string();
        assert_eq!(chat_of(&file), None);
    }

    #[tokio::test]
    async fn a_chat_goes_only_to_the_devices_that_have_it_open() {
        let (s, mut playdown) = server_and_playdown(false).await;
        let mut one = s.connected(&format!("/ws?dt={}", s.app(Access::Full).await), &[]).await;
        let mut two = s.connected(&format!("/ws?dt={}", s.app(Access::Full).await), &[]).await;
        say(&mut one, json!({ "op": "ui_attach", "id": "s1", "v": 2, "have": [] })).await;
        playdown.next("ui_attach").await;
        say(&mut two, json!({ "op": "ui_attach", "id": "s2", "v": 2, "have": [] })).await;
        playdown.next("ui_attach").await;
        let ui = |id: &str, n: u64| json!({ "ev": "ui", "id": id, "from": 0, "n": n, "turns": [] });
        playdown.say(ui("s1", 1)).await;
        playdown.say(ui("s2", 2)).await;
        assert_eq!(first_frame(&mut one).await, ui("s1", 1));
        assert_eq!(first_frame(&mut two).await, ui("s2", 2));
        // Closed: nothing more of it. (Its next frame is the other chat's.)
        say(&mut one, json!({ "op": "ui_detach", "id": "s1" })).await;
        playdown.next("ui_detach").await;
        say(&mut one, json!({ "op": "ui_attach", "id": "s2", "v": 2, "have": [] })).await;
        playdown.next("ui_attach").await;
        playdown.say(ui("s1", 3)).await;
        playdown.say(ui("s2", 4)).await;
        assert_eq!(first_frame(&mut one).await, ui("s2", 4));
    }

    #[tokio::test]
    async fn hello_says_whether_playdown_is_there_and_where_home_is() {
        let s = server().await;
        let (_, mut socket) = s.ws(&format!("/ws?token={TOKEN}"), &[]).await;
        let hello = first_frame(&mut socket).await;
        assert_eq!(hello["playdown"], false, "no Playdown at the other end");
        assert_eq!(hello["home"], json!(home_folder()));
        assert!(hello["home"].as_str().is_some_and(|h| h.starts_with('/') && (h == "/" || !h.ends_with('/'))), "{hello}");
        assert_eq!(frame_soon(&mut socket).await, None, "and no lists");

        let (s, _playdown) = server_and_playdown(false).await;
        let (_, mut socket) = s.ws(&format!("/ws?token={TOKEN}"), &[]).await;
        assert_eq!(first_frame(&mut socket).await["playdown"], true);
    }

    /// Playdown, answering on a socket the test keeps, so it can come back.
    async fn playdown_on(bridge: &tokio::net::UnixListener) -> Playdown {
        let wait = std::time::Duration::from_secs(5);
        let (stream, _) = tokio::time::timeout(wait, bridge.accept()).await.expect("the companion connects").unwrap();
        let (read, write) = stream.into_split();
        Playdown { lines: tokio::io::BufReader::new(read).lines(), write }
    }

    #[tokio::test]
    async fn when_playdown_goes_apps_are_told_and_its_lists_are_not_shown_again() {
        let (s, bridge) = serve_test(false, true).await;
        let bridge = bridge.unwrap();
        let mut playdown = playdown_on(&bridge).await;
        playdown.next("hello").await;
        let mut app = s.connected(&format!("/ws?dt={}", s.app(Access::Full).await), &[]).await;
        let sessions = json!({ "ev": "sessions", "sessions": [{ "id": "t1", "label": "zsh", "status": "idle", "ws": "main" }] });
        let workspaces = json!({ "ev": "workspaces", "workspaces": [{ "ws": "main", "root": "/p", "name": "p", "open": true, "sessions": 1, "blocked": 0 }] });
        playdown.say(sessions.clone()).await;
        playdown.say(workspaces.clone()).await;
        assert_eq!(first_frame(&mut app).await, sessions);
        assert_eq!(first_frame(&mut app).await, workspaces);

        // Playdown quits (or its bridge is turned off).
        drop(playdown);
        assert_eq!(first_frame(&mut app).await, json!({ "ev": "playdown", "up": false }));
        // Someone who comes in now is told so, and is not shown the lists of
        // a Playdown that is gone.
        let (_, mut late) = s.ws(&format!("/ws?token={TOKEN}"), &[]).await;
        assert_eq!(first_frame(&mut late).await["playdown"], false);
        assert_eq!(frame_soon(&mut late).await, None);

        // It comes back: everyone is told, then hears the new lists.
        let mut playdown = playdown_on(&bridge).await;
        playdown.next("hello").await;
        for socket in [&mut app, &mut late] {
            assert_eq!(first_frame(socket).await, json!({ "ev": "playdown", "up": true }));
        }
        // Playdown greets the companion first; that `hello` is not the
        // companion's and never reaches an app (it lost `proto` and `home`).
        playdown.say(json!({ "ev": "hello", "v": 3, "app": "playdown", "version": "1.4.0" })).await;
        playdown.say(sessions.clone()).await;
        assert_eq!(first_frame(&mut app).await, sessions);
        assert_eq!(first_frame(&mut late).await, sessions);
        let (_, mut newest) = s.ws(&format!("/ws?token={TOKEN}"), &[]).await;
        assert_eq!(first_frame(&mut newest).await["playdown"], true);
        assert_eq!(first_frame(&mut newest).await, sessions, "the live list is replayed again");
    }

    #[tokio::test]
    async fn off_screen_an_app_hears_only_what_makes_an_alert() {
        let (s, mut playdown) = server_and_playdown(false).await;
        let list = |status: &str| json!({ "ev": "sessions", "sessions": [{ "id": "t1", "label": "zsh", "status": status, "ws": "main" }] });
        let mut off = s.connected(&format!("/ws?dt={}", s.app(Access::Full).await), &[]).await;
        let mut on = s.connected(&format!("/ws?dt={}", s.app(Access::Full).await), &[]).await;
        playdown.say(list("idle")).await;
        assert_eq!(first_frame(&mut off).await, list("idle"));
        assert_eq!(first_frame(&mut on).await, list("idle"));
        say(&mut off, json!({ "op": "ping", "every": 120, "quiet": true })).await;
        assert_eq!(first_frame(&mut off).await, json!({ "ev": "pong" }));

        // Work starts: only the one on screen hears it.
        playdown.say(list("working")).await;
        assert_eq!(first_frame(&mut on).await, list("working"));
        assert_eq!(frame_soon(&mut off).await, None);
        // It asks: both hear it at once.
        playdown.say(list("blocked")).await;
        assert_eq!(first_frame(&mut on).await, list("blocked"));
        assert_eq!(first_frame(&mut off).await, list("blocked"));
        // Answered, then finished.
        playdown.say(list("working")).await;
        assert_eq!(first_frame(&mut off).await, list("working"));
        playdown.say(list("done")).await;
        let mut done = list("done");
        done["was"] = json!({ "t1": "working" });
        assert_eq!(first_frame(&mut off).await, done);
        // Back on screen: first what was held.
        playdown.say(list("idle")).await;
        assert_eq!(frame_soon(&mut off).await, None);
        say(&mut off, json!({ "op": "ping", "every": 15, "quiet": false })).await;
        assert_eq!(first_frame(&mut off).await, list("idle"));
        assert_eq!(first_frame(&mut off).await, json!({ "ev": "pong" }));
        playdown.say(list("working")).await;
        assert_eq!(first_frame(&mut off).await, list("working"));
    }

    #[tokio::test]
    async fn a_large_message_may_come_in_parts() {
        let (s, mut playdown) = server_and_playdown(false).await;
        let mut app = s.connected(&format!("/ws?dt={}", s.app(Access::Full).await), &[]).await;
        let whole = json!({ "op": "ui_send", "id": "s1", "text": "hi", "cid": "c-1", "files": [{ "name": "a", "mime": "b", "data": "x".repeat(300) }] });
        let text = whole.to_string();
        let (a, b) = text.split_at(200);
        say(&mut app, json!({ "op": "part", "k": "1", "i": 0, "n": 2, "d": a })).await;
        assert_eq!(first_frame(&mut app).await, json!({ "ev": "part", "k": "1", "i": 0 }));
        // What is small goes between.
        say(&mut app, json!({ "op": "ping", "every": 120 })).await;
        assert_eq!(first_frame(&mut app).await, json!({ "ev": "pong" }));
        say(&mut app, json!({ "op": "part", "k": "1", "i": 1, "n": 2, "d": b })).await;
        assert_eq!(playdown.next("ui_send").await, whole);

        // A device that may look only gains nothing by it.
        let mut looks = s.connected(&format!("/ws?dt={}", s.app(Access::View).await), &[]).await;
        say(&mut looks, json!({ "op": "part", "k": "1", "i": 0, "n": 1, "d": text })).await;
        assert_eq!(first_frame(&mut looks).await["ev"], "part");
        assert_eq!(first_frame(&mut looks).await["why"], "readonly");
    }

    #[tokio::test]
    async fn history_of_any_folder_is_for_a_device_that_may_write() {
        let (s, mut playdown) = server_and_playdown(false).await;
        let mut full = s.connected(&format!("/ws?dt={}", s.app(Access::Full).await), &[]).await;
        let mut looks = s.connected(&format!("/ws?dt={}", s.app(Access::View).await), &[]).await;

        // A folder with no window: answered here, to that device alone, and
        // nothing reaches Playdown.
        say(&mut looks, json!({ "op": "ui_history", "cwd": "/Users/me/code/x", "q": "h1" })).await;
        assert_eq!(
            first_frame(&mut looks).await,
            json!({ "ev": "ui_history", "q": "h1", "cwd": "/Users/me/code/x", "sessions": [], "error": "this device is view-only" })
        );
        assert_eq!(frame_soon(&mut full).await, None);
        // An open window: it only reads, so it goes on as it was sent.
        let window = json!({ "op": "ui_history", "ws": "win-1", "q": "h2", "find": "parser", "limit": 20 });
        say(&mut looks, window.clone()).await;
        assert_eq!(playdown.next("ui_history").await, window, "the refused one never arrived");
        let any = json!({ "op": "ui_history", "cwd": "/Users/me/code/x", "q": "h3", "before": 1797980000 });
        say(&mut full, any.clone()).await;
        assert_eq!(playdown.next("ui_history").await, any);
    }

    #[tokio::test]
    async fn a_browser_only_looks_and_only_into_open_folders() {
        let (s, mut playdown) = server_and_playdown(false).await;
        let cookie = s.pair("iPhone").await;
        let origin = s.origin();
        let mut link = s.connected(&format!("/ws?token={TOKEN}"), &[]).await;
        let mut paired = s.connected("/ws", &[("X-Forwarded-Proto", "https"), ("Origin", &origin), ("Cookie", &cookie)]).await;
        let mut asked_as = Vec::new();
        // Both may type into a terminal, and still ask as a device that may
        // look only: Playdown then keeps them inside the open folders.
        for socket in [&mut link, &mut paired] {
            for cmd in ["write_file", "delete_path", "kill_process", "workspace_open", "agent_login", "search_in_files", "agent_usage", "term_open"] {
                say(socket, json!({ "op": "rpc", "rid": 1, "cmd": cmd, "args": { "path": "/p/a.txt" }, "ro": false })).await;
                let no = json!({ "ev": "rpc_result", "rid": 1, "ok": false, "error": "not available in a browser" });
                assert_eq!(first_frame(socket).await, no, "{cmd}");
            }
            say(socket, json!({ "op": "rpc", "rid": 2, "cmd": "read_file", "args": { "path": "/etc/hosts" }, "cid": 999, "ro": false })).await;
            let asked = playdown.next("rpc").await;
            assert_eq!((&asked["cmd"], &asked["rid"], &asked["ro"]), (&json!("read_file"), &json!(2), &json!(true)), "the refused ones never arrived");
            assert_ne!(asked["cid"], 999);
            asked_as.push(asked["cid"].clone());
        }
        assert_ne!(asked_as[0], asked_as[1]);
        // The answer goes to the one who asked, and to no other.
        let answer = json!({ "cid": asked_as[1], "ev": "rpc_result", "ok": false, "error": "outside the folders open in Playdown", "rid": 2 });
        playdown.say(answer).await;
        let got = first_frame(&mut paired).await;
        assert_eq!((&got["ev"], &got["rid"], &got["ok"]), (&json!("rpc_result"), &json!(2), &json!(false)));
        assert_eq!(frame_soon(&mut link).await, None);
    }

    #[tokio::test]
    async fn without_playdown_an_app_is_told_so_at_once() {
        let s = server().await;
        let mut app = s.connected(&format!("/ws?dt={}", s.app(Access::Full).await), &[]).await;
        say(&mut app, json!({ "op": "rpc", "rid": 3, "cmd": "read_file", "args": { "path": "/p/a.txt" } })).await;
        assert_eq!(first_frame(&mut app).await, json!({ "ev": "rpc_result", "rid": 3, "ok": false, "error": "Playdown is not running" }));
    }

    #[tokio::test]
    async fn a_terminal_is_shown_only_to_those_who_opened_it() {
        let (s, mut playdown) = server_and_playdown(false).await;
        let mut one = s.connected(&format!("/ws?token={TOKEN}"), &[]).await;
        let mut other = s.connected(&format!("/ws?token={TOKEN}"), &[]).await;
        say(&mut one, json!({ "op": "attach", "id": "t1" })).await;
        assert_eq!(playdown.next("attach").await["id"], "t1");

        let replay = json!({ "data": "aGk=", "ev": "scrollback", "id": "t1" });
        let output = json!({ "data": "aGk=", "ev": "output", "id": "t1" });
        playdown.say(replay.clone()).await;
        playdown.say(output.clone()).await;
        // A terminal nobody here opened.
        playdown.say(json!({ "data": "aGk=", "ev": "output", "id": "t2" })).await;
        assert_eq!(first_frame(&mut one).await, replay);
        assert_eq!(first_frame(&mut one).await, output);
        assert_eq!(frame_soon(&mut one).await, None);
        assert_eq!(frame_soon(&mut other).await, None);

        // What is for everyone still reaches everyone, and a newcomer gets
        // the latest of both lists right after its hello.
        let sessions = json!({ "ev": "sessions", "sessions": [{ "id": "t1", "label": "zsh", "status": "idle" }] });
        let windows = json!({ "ev": "workspaces", "workspaces": [{ "ws": "main", "root": "/p", "name": "p", "open": true }] });
        playdown.say(sessions.clone()).await;
        playdown.say(windows.clone()).await;
        for socket in [&mut one, &mut other] {
            assert_eq!(first_frame(socket).await, sessions);
            assert_eq!(first_frame(socket).await, windows);
        }
        let mut late = s.connected(&format!("/ws?token={TOKEN}"), &[]).await;
        assert_eq!(first_frame(&mut late).await, sessions);
        assert_eq!(first_frame(&mut late).await, windows);
    }

    /// What reaches Playdown up to its answer to a `sessions` sent now: the
    /// `detach` lines among them.
    async fn detaches_until_sessions(playdown: &mut Playdown, socket: &mut tokio::net::TcpStream) -> Vec<serde_json::Value> {
        say(socket, json!({ "op": "sessions" })).await;
        let mut out = Vec::new();
        loop {
            let line = playdown.line().await;
            if line["op"] == "sessions" {
                return out;
            }
            if line["op"] == "detach" {
                out.push(line);
            }
        }
    }

    /// Playdown greets the companion; known to it once an app hears a line
    /// Playdown sent after the greeting.
    async fn greet(playdown: &mut Playdown, hello: serde_json::Value, app: &mut tokio::net::TcpStream) {
        playdown.say(hello).await;
        let marker = json!({ "ev": "workspaces", "workspaces": [] });
        playdown.say(marker.clone()).await;
        assert_eq!(first_frame(app).await, marker);
    }

    #[tokio::test]
    async fn a_replay_goes_only_to_the_connection_that_asked_for_it() {
        let (s, mut playdown) = server_and_playdown(false).await;
        let mut one = s.connected(&format!("/ws?token={TOKEN}"), &[]).await;
        let mut other = s.connected(&format!("/ws?token={TOKEN}"), &[]).await;
        let replay = json!({ "data": "aGk=", "ev": "scrollback", "id": "t1" });
        let output = json!({ "data": "aGk=", "ev": "output", "id": "t1" });

        say(&mut one, json!({ "op": "attach", "id": "t1" })).await;
        assert_eq!(playdown.next("attach").await["id"], "t1");
        playdown.say(replay.clone()).await;
        assert_eq!(first_frame(&mut one).await, replay);

        // A second device opens the same terminal: the replay Playdown sends
        // it does not reset the first one's screen.
        say(&mut other, json!({ "op": "attach", "id": "t1", "redraw": false })).await;
        let asked = playdown.next("attach").await;
        assert_eq!(asked["redraw"], false, "attach goes to Playdown as it came");
        playdown.say(replay.clone()).await;
        assert_eq!(first_frame(&mut other).await, replay);
        assert_eq!(frame_soon(&mut one).await, None);
        // A replay nobody asked for (any more) reaches nobody.
        playdown.say(replay.clone()).await;
        assert_eq!(frame_soon(&mut one).await, None);
        assert_eq!(frame_soon(&mut other).await, None);

        // Live output still goes to everyone who shows the terminal.
        playdown.say(output.clone()).await;
        assert_eq!(first_frame(&mut one).await, output);
        assert_eq!(first_frame(&mut other).await, output);

        // Attaching again (the app came back to it) asks for one more.
        say(&mut one, json!({ "op": "attach", "id": "t1" })).await;
        playdown.next("attach").await;
        playdown.say(replay.clone()).await;
        assert_eq!(first_frame(&mut one).await, replay);
        assert_eq!(frame_soon(&mut other).await, None);
    }

    #[tokio::test]
    async fn letting_go_of_a_terminal_stops_its_output_and_playdown_hears_when_nobody_shows_it() {
        let (s, mut playdown) = server_and_playdown(false).await;
        let mut sizer = s.connected(&format!("/ws?token={TOKEN}"), &[]).await;
        let mut watcher = s.connected(&format!("/ws?token={TOKEN}"), &[]).await;
        greet(&mut playdown, json!({ "ev": "hello", "v": 1, "app": "playdown", "version": "9", "caps": ["detach", "redraw"] }), &mut sizer).await;
        let _ = first_frame(&mut watcher).await; // the marker

        say(&mut sizer, json!({ "op": "attach", "id": "t1" })).await;
        say(&mut sizer, json!({ "op": "resize", "id": "t1", "cols": 80, "rows": 24 })).await;
        assert_eq!(playdown.next("resize").await["cols"], 80);
        say(&mut watcher, json!({ "op": "attach", "id": "t1" })).await;
        // The watcher lets go while the other still shows it: Playdown hears nothing.
        say(&mut watcher, json!({ "op": "detach", "id": "t1" })).await;
        assert_eq!(detaches_until_sessions(&mut playdown, &mut watcher).await, Vec::<serde_json::Value>::new());
        let output = json!({ "data": "aGk=", "ev": "output", "id": "t1" });
        playdown.say(output.clone()).await;
        assert_eq!(first_frame(&mut sizer).await, output);
        assert_eq!(frame_soon(&mut watcher).await, None, "no output after detach");

        // The last one lets go: Playdown is told, once, in the companion's words.
        say(&mut sizer, json!({ "op": "detach", "id": "t1", "extra": "never passed on" })).await;
        assert_eq!(detaches_until_sessions(&mut playdown, &mut sizer).await, vec![json!({ "op": "detach", "id": "t1" })]);
        say(&mut sizer, json!({ "op": "detach", "id": "t1" })).await;
        assert_eq!(detaches_until_sessions(&mut playdown, &mut sizer).await, Vec::<serde_json::Value>::new());
        playdown.say(output.clone()).await;
        assert_eq!(frame_soon(&mut sizer).await, None);

        // The one that sized it goes; while the other still shows it, the
        // cover stays. When that one goes away too, Playdown hears of it.
        say(&mut sizer, json!({ "op": "attach", "id": "t2" })).await;
        say(&mut sizer, json!({ "op": "resize", "id": "t2", "cols": 80, "rows": 24 })).await;
        say(&mut watcher, json!({ "op": "attach", "id": "t2" })).await;
        // (Two connections: their requests are in order only once Playdown has them.)
        assert_eq!(playdown.next("attach").await["id"], "t2");
        assert_eq!(playdown.next("attach").await["id"], "t2");
        say(&mut sizer, json!({ "op": "detach", "id": "t2" })).await;
        assert_eq!(detaches_until_sessions(&mut playdown, &mut sizer).await, Vec::<serde_json::Value>::new());
        drop(watcher);
        assert_eq!(playdown.next("detach").await, json!({ "op": "detach", "id": "t2" }));
    }

    #[tokio::test]
    async fn an_older_playdown_is_never_sent_detach() {
        let (s, mut playdown) = server_and_playdown(false).await;
        let mut app = s.connected(&format!("/ws?token={TOKEN}"), &[]).await;
        // Its greeting lists no `caps`: it would answer `unknown op` to every app.
        greet(&mut playdown, json!({ "ev": "hello", "v": 1, "app": "playdown", "version": "1" }), &mut app).await;
        say(&mut app, json!({ "op": "attach", "id": "t1" })).await;
        say(&mut app, json!({ "op": "resize", "id": "t1", "cols": 80, "rows": 24 })).await;
        say(&mut app, json!({ "op": "detach", "id": "t1" })).await;
        assert_eq!(detaches_until_sessions(&mut playdown, &mut app).await, Vec::<serde_json::Value>::new());
        // The output stops here all the same.
        playdown.say(json!({ "data": "aGk=", "ev": "output", "id": "t1" })).await;
        assert_eq!(frame_soon(&mut app).await, None);
    }

    #[tokio::test]
    async fn a_device_that_may_only_look_sizes_nothing_but_may_let_go() {
        let (s, mut playdown) = server_and_playdown(false).await;
        let mut looks = s.connected(&format!("/ws?dt={}", s.app(Access::View).await), &[]).await;
        greet(&mut playdown, json!({ "ev": "hello", "v": 1, "app": "playdown", "caps": ["detach"] }), &mut looks).await;
        say(&mut looks, json!({ "op": "attach", "id": "t1" })).await;
        say(&mut looks, json!({ "op": "resize", "id": "t1", "cols": 80, "rows": 24 })).await;
        say(&mut looks, json!({ "op": "detach", "id": "t1" })).await;
        say(&mut looks, json!({ "op": "sessions" })).await;
        let mut seen = Vec::new();
        loop {
            let line = playdown.line().await;
            if line["op"] == "sessions" {
                break;
            }
            seen.push(line["op"].as_str().unwrap_or("").to_string());
        }
        assert_eq!(seen.iter().filter(|op| *op == "attach" || *op == "detach").collect::<Vec<_>>(), ["attach", "detach"], "{seen:?}");
        assert!(!seen.iter().any(|op| op == "resize"), "{seen:?}");
    }

    #[tokio::test]
    async fn naming_a_tab_is_for_those_who_may_type() {
        let (s, mut playdown) = server_and_playdown(false).await;
        let mut looks = s.connected(&format!("/ws?dt={}", s.app(Access::View).await), &[]).await;
        let mut full = s.connected(&format!("/ws?dt={}", s.app(Access::Full).await), &[]).await;
        say(&mut looks, json!({ "op": "rename", "id": "t1", "name": "not mine to name" })).await;
        say(&mut looks, json!({ "op": "sessions" })).await;
        say(&mut full, json!({ "op": "rename", "id": "t1", "name": "build" })).await;
        let mut names = Vec::new();
        loop {
            let line = playdown.line().await;
            if line["op"] == "rename" {
                names.push(line["name"].as_str().unwrap().to_string());
                break;
            }
        }
        assert_eq!(names, ["build"]);
    }

    #[tokio::test]
    async fn stopping_a_terminal_is_for_those_who_may_type() {
        let (s, mut playdown) = server_and_playdown(false).await;
        let mut looks = s.connected(&format!("/ws?dt={}", s.app(Access::View).await), &[]).await;
        let mut full = s.connected(&format!("/ws?dt={}", s.app(Access::Full).await), &[]).await;
        say(&mut looks, json!({ "op": "interrupt", "id": "t1" })).await;
        say(&mut looks, json!({ "op": "sessions" })).await;
        say(&mut full, json!({ "op": "interrupt", "id": "t2" })).await;
        let mut ids = Vec::new();
        loop {
            let line = playdown.line().await;
            if line["op"] == "interrupt" {
                ids.push(line["id"].as_str().unwrap().to_string());
                break;
            }
        }
        assert_eq!(ids, ["t2"]);
    }

    #[tokio::test]
    async fn an_app_can_ask_whether_it_is_still_paired() {
        let s = server().await;
        let token = s.app(Access::View).await;
        let cookie = s.pair("iPhone").await;
        let status = |query: String| {
            let request = s.http.get(format!("{}/auth?{query}", s.base)).send();
            async move { request.await.unwrap().status().as_u16() }
        };
        assert_eq!(status(format!("dt={token}")).await, 204);
        assert_eq!(status("dt=0000".into()).await, 401);
        assert_eq!(status("dt=".into()).await, 401);
        // A browser's secret is no app token, here as on the socket.
        let secret = cookie.split('=').nth(1).unwrap();
        assert_eq!(status(format!("dt={secret}")).await, 401);
        // A wrong `dt` is not made good by the link's token beside it.
        assert_eq!(status(format!("dt=0000&token={TOKEN}")).await, 401);
        assert_eq!(status(format!("token={TOKEN}")).await, 204);
        let id = s.ctl.devices.snapshot().iter().find(|d| d.kind == Kind::App).unwrap().id.clone();
        s.ctl.run(crate::control::Command::Revoke(id));
        assert_eq!(status(format!("dt={token}")).await, 401);
    }

    #[test]
    fn a_silent_connection_is_let_go_after_three_missed_questions() {
        let t0 = std::time::Instant::now();
        let secs = std::time::Duration::from_secs;
        assert!(!idle_expired(t0, t0 + secs(44), idle_limit(None)));
        assert!(idle_expired(t0, t0 + secs(46), idle_limit(None)));
        // A clock that steps back does not close anything.
        assert!(!idle_expired(t0 + secs(5), t0, IDLE_LIMIT));
        // An app that asks less often gets three as well, up to 15 minutes.
        assert_eq!(idle_limit(Some(1)), IDLE_LIMIT);
        assert_eq!(idle_limit(Some(120)), secs(360));
        assert_eq!(idle_limit(Some(u64::MAX)), secs(900));
        // The page asks every 10 seconds and an app every 15: three fit.
        assert!(IDLE_LIMIT >= secs(45) && IDLE_CHECK < IDLE_LIMIT);
    }

    #[test]
    fn only_listed_commands_pass_and_writing_needs_a_device_that_may() {
        assert_eq!(rpc_refusal("read_file", 100, false, true), None);
        assert_eq!(rpc_refusal("write_file", 100, false, false), None);
        assert_eq!(rpc_refusal("write_file", 100, false, true), Some("this device is view-only"));
        assert_eq!(rpc_refusal("workspace_open", 100, false, true), Some("this device is view-only"));
        assert_eq!(rpc_refusal("term_open", 100, false, false), Some("not available remotely"));
        assert_eq!(rpc_refusal("", 100, false, false), Some("not available remotely"));
        assert_eq!(rpc_refusal("read_file", MAX_RPC + 1, false, false), Some("request too large"));
        assert!(RPC_READ.iter().all(|c| !RPC_WRITE.contains(c)), "nothing is both");
        // proto 5: a folder browser only reads, so a device that looks only may.
        assert_eq!(rpc_refusal("list_dir", 100, false, true), None);
        // Waves 4 and 5 of playdown-mobile: three reads and one write, by class.
        for read in ["git_status", "stat", "limits", "fs_watch", "fs_unwatch", "list_dir"] {
            assert_eq!(rpc_refusal(read, 100, false, true), None, "{read} only reads");
        }
        for cmd in RPC_PAGE {
            assert!(RPC_READ.contains(cmd), "{cmd}: the page only reads");
            assert_eq!(rpc_refusal(cmd, 100, true, true), None);
        }
        assert_eq!(rpc_refusal("agent_login", 100, false, false), None);
        assert_eq!(rpc_refusal("agent_login", 100, false, true), Some("this device is view-only"));
        // Not on the desktop's list either: still refused here.
        for denied in ["quota_read", "quota_auth", "open_in_browser", "is_text_file", "path_info"] {
            assert_eq!(rpc_refusal(denied, 100, false, false), Some("not available remotely"), "{denied}");
        }
    }

    #[test]
    fn only_a_device_that_may_write_names_a_folder_for_its_history() {
        let asked = json!({ "op": "ui_history", "cwd": "/Users/me/code/x", "q": 7, "ws": null });
        assert_eq!(history_refusal(&asked, false), None);
        assert_eq!(
            history_refusal(&asked, true),
            Some(json!({ "ev": "ui_history", "cwd": "/Users/me/code/x", "q": 7, "sessions": [], "error": "this device is view-only" }))
        );
        // An open window, or the old way without either: it only reads.
        assert_eq!(history_refusal(&json!({ "op": "ui_history", "ws": "win-1", "q": "a" }), true), None);
        assert_eq!(history_refusal(&json!({ "op": "ui_history" }), true), None);
        assert_eq!(history_refusal(&json!({ "op": "ui_history", "cwd": null }), true), None);
    }

    #[test]
    fn terminal_lines_are_told_apart_whatever_the_order_of_their_keys() {
        let sorted = r#"{"data":"aGk=","ev":"output","id":"t1"}"#;
        let other = r#"{"ev":"scrollback","id":"t2","data":"aGk="}"#;
        assert!(is_terminal_data(sorted) && is_terminal_data(other));
        assert_eq!((term_id(sorted), term_id(other)), (Some("t1"), Some("t2")));
        assert!(!is_terminal_data(r#"{"ev":"sessions","sessions":[{"id":"t1"}]}"#));
        assert!(!is_terminal_data(r#"{"ev":"workspaces","workspaces":[]}"#));
        // Words in a chat cannot pass for one: a quote inside a text is escaped.
        assert!(!is_terminal_data(r#"{"ev":"ui","id":"c1","turns":[{"u":"\"ev\":\"output\""}]}"#));
    }

    #[test]
    fn only_tailscale_and_its_https_address_count_as_encrypted() {
        let none = headers(&[]);
        let https = headers(&[("x-forwarded-proto", "https")]);
        let from = |addr: &str| addr.parse::<SocketAddr>().unwrap();
        assert_eq!(way_in(&from("127.0.0.1:50000"), &https), "https");
        // The header from the network is anyone's to send.
        assert_eq!(way_in(&from("192.168.1.20:50000"), &https), "lan");
        assert_eq!(way_in(&from("192.168.1.20:50000"), &none), "lan");
        assert_eq!(way_in(&from("10.0.0.7:50000"), &none), "lan");
        assert_eq!(way_in(&from("127.0.0.1:50000"), &none), "lan");
        assert_eq!(way_in(&from("[::1]:50000"), &none), "lan");
        assert_eq!(way_in(&from("100.128.0.1:50000"), &none), "lan", "just outside Tailscale's range");
        // A peer in Tailscale's range counts only when this computer is on a tailnet.
        let expect = if crate::net::tailscale_ips().is_empty() { "lan" } else { "tailscale" };
        assert_eq!(way_in(&from("100.90.1.2:50000"), &none), expect);
        assert_eq!(way_in(&from("[::ffff:100.90.1.2]:50000"), &none), expect);
    }

    /// Width, height and colour type from the first chunk of a PNG.
    fn png_shape(bytes: &[u8]) -> (u32, u32, u8) {
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n", "not a PNG");
        assert_eq!(&bytes[12..16], b"IHDR");
        let number = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
        (number(16), number(20), bytes[25])
    }
    /// Colour type of a PNG without transparency.
    const OPAQUE: u8 = 2;

    async fn fetch(s: &Server, path: &str) -> reqwest::Response {
        s.http.get(format!("{}{path}", s.base)).send().await.unwrap()
    }

    #[tokio::test]
    async fn the_manifest_names_icons_that_are_there_in_the_size_it_says() {
        let s = server().await;
        let res = fetch(&s, "/manifest.webmanifest").await;
        assert_eq!(res.status(), 200);
        assert_eq!(res.headers()["content-type"], "application/manifest+json");
        let m: serde_json::Value = res.json().await.unwrap();
        // The app starts from an address without a secret: the key is the cookie.
        assert_eq!(m["start_url"], "/");
        assert_eq!(m["scope"], "/");
        assert_eq!(m["display"], "standalone");
        let icons = m["icons"].as_array().unwrap();
        let mut seen = Vec::new();
        for icon in icons {
            let res = fetch(&s, icon["src"].as_str().unwrap()).await;
            assert_eq!(res.status(), 200, "{icon}");
            assert_eq!(res.headers()["content-type"], "image/png");
            let (w, h, colour) = png_shape(&res.bytes().await.unwrap());
            assert_eq!(icon["sizes"], format!("{w}x{h}"), "{icon}");
            let maskable = icon["purpose"] == "maskable";
            // Android cuts a maskable icon to its own shape: it has to fill the square.
            if maskable {
                assert_eq!(colour, OPAQUE, "{icon}");
            }
            seen.push((w, maskable));
        }
        // Chrome offers the install only with a 192 and a 512 icon.
        assert!(seen.contains(&(192, false)) && seen.contains(&(512, false)) && seen.contains(&(512, true)), "{seen:?}");
    }

    #[tokio::test]
    async fn ios_finds_its_home_screen_icon_under_both_names() {
        let s = server().await;
        for path in ["/apple-touch-icon.png", "/apple-touch-icon-precomposed.png"] {
            let res = fetch(&s, path).await;
            assert_eq!(res.status(), 200, "{path}");
            assert_eq!(res.headers()["content-type"], "image/png");
            // iOS paints see-through corners black by itself; do not leave it to that.
            assert_eq!(png_shape(&res.bytes().await.unwrap()), (180, 180, OPAQUE), "{path}");
        }
    }

    #[tokio::test]
    async fn the_kept_copy_is_tied_to_the_version_and_all_of_it_is_there() {
        let s = server().await;
        let res = fetch(&s, "/sw.js").await;
        assert_eq!(res.status(), 200);
        assert_eq!(res.headers()["content-type"], "application/javascript");
        assert_eq!(res.headers()["cache-control"], "no-cache");
        let text = res.text().await.unwrap();
        assert!(text.contains(&format!("\"playdown-remote-{}\"", env!("CARGO_PKG_VERSION"))), "{text}");
        assert!(!text.contains("__VERSION__"));
        let list = text.split("const SHELL = [").nth(1).unwrap().split(']').next().unwrap();
        let paths: Vec<&str> = list.split(',').map(|p| p.trim().trim_matches('"')).collect();
        assert!(paths.contains(&"/") && paths.contains(&"/assets/xterm.js"), "{paths:?}");
        for path in &paths {
            // One file that is not there and the browser keeps nothing at all.
            assert_eq!(fetch(&s, path).await.status(), 200, "{path}");
            // What is live or guarded is never kept on the phone.
            assert!(!["/ws", "/auth", "/api", "/sw.js"].iter().any(|live| path.starts_with(live)), "{path}");
        }
    }

    #[tokio::test]
    async fn a_plain_http_address_cannot_be_kept_as_an_app() {
        let s = server().await;
        let https = s.proxied(reqwest::Method::GET, "/").send().await.unwrap().text().await.unwrap();
        let plain = fetch(&s, "/").await.text().await.unwrap();
        // The header alone does not make it the HTTPS address: anyone on the
        // network can send it, but then not from this computer.
        for tag in ["rel=\"manifest\"", "apple-mobile-web-app-capable", "mobile-web-app-capable", "apple-touch-icon", "<!--app", "<!--/app"] {
            assert!(https.contains(tag) || tag.starts_with("<!--/"), "{tag}");
            assert!(!plain.contains(tag), "{tag} is in the plain http page");
        }
        // Nothing else is missing: the rest of the page is the same.
        assert_eq!(without_app_tags(&https), plain);
        assert!(plain.contains("<link rel=\"icon\"") && plain.contains("<link rel=\"stylesheet\""));
        assert!(https.len() - plain.len() > 300);
    }

    #[tokio::test]
    async fn the_page_is_asked_for_every_time_and_everything_it_points_at_is_there() {
        let s = server().await;
        let res = s.proxied(reqwest::Method::GET, "/").send().await.unwrap();
        assert_eq!(res.status(), 200);
        assert_eq!(res.headers()["cache-control"], "no-cache");
        assert!(res.headers()["content-type"].to_str().unwrap().starts_with("text/html"));
        let page = res.text().await.unwrap();
        for part in [
            r#"<link rel="manifest" href="/manifest.webmanifest" />"#,
            r#"<link rel="apple-touch-icon" href="/apple-touch-icon.png" />"#,
            r#"<meta name="apple-mobile-web-app-capable" content="yes" />"#,
            r#"navigator.serviceWorker.register("/sw.js")"#,
        ] {
            assert!(page.contains(part), "{part}");
        }
        // The same request with "?fresh", as the page asks to replace its copy.
        let fresh = s.proxied(reqwest::Method::GET, "/?fresh=1").send().await.unwrap();
        assert_eq!(fresh.text().await.unwrap(), page);
        let mut local = Vec::new();
        for mark in [r#"href="/"#, r#"src="/"#] {
            for rest in page.split(mark).skip(1) {
                local.push(format!("/{}", rest.split('"').next().unwrap()));
            }
        }
        assert!(local.len() >= 7, "{local:?}");
        for path in local {
            assert_eq!(fetch(&s, &path).await.status(), 200, "{path}");
        }
    }

    #[tokio::test]
    async fn an_app_can_forget_itself_with_its_token() {
        let s = server().await;
        let cookie = s.pair("iPhone").await;
        // A device that may look only may still forget itself.
        let token = s.app(Access::View).await;
        let mut socket = s.connected(&format!("/ws?dt={token}"), &[]).await;
        let unpair = |body: String| s.http.post(format!("{}/unpair", s.base)).body(body).send();

        // Without a token, or with something that is not an app's token: nothing happens.
        let secret = cookie.split_once('=').unwrap().1.to_string();
        assert_eq!(unpair(String::new()).await.unwrap().status(), 400);
        assert_eq!(unpair(r#"{"dt":""}"#.into()).await.unwrap().status(), 400);
        for wrong in [secret.as_str(), "nope", &token[..token.len() - 1]] {
            let res = unpair(json!({ "dt": wrong }).to_string()).await.unwrap();
            assert_eq!(res.status(), 401, "{wrong}");
            assert_eq!(res.json::<serde_json::Value>().await.unwrap(), json!({ "error": "not_paired" }));
        }
        assert_eq!(s.ctl.devices.snapshot().len(), 2);

        // With it: straight to the port, no cookie, no origin.
        let res = unpair(json!({ "dt": token }).to_string()).await.unwrap();
        assert_eq!(res.status(), 204);
        assert_eq!(first_frame(&mut socket).await, json!({ "ev": "bye", "why": "unpaired" }));
        assert!(closes(&mut socket).await);
        let left = s.ctl.devices.snapshot();
        assert_eq!(left.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(), ["iPhone"]);
        assert_eq!(s.ws_status(&format!("/ws?dt={token}"), &[]).await, 401);
        // Asked again (the answer was lost): not paired, which an app takes as done.
        assert_eq!(unpair(json!({ "dt": token }).to_string()).await.unwrap().status(), 401);

        // The token may come as `?dt=` as well.
        let other = s.app(Access::Full).await;
        let res = s.http.post(format!("{}/unpair?dt={other}", s.base)).send().await.unwrap();
        assert_eq!(res.status(), 204);
        assert_eq!(s.ctl.devices.snapshot().len(), 1);
    }

    #[tokio::test]
    async fn an_app_can_forget_itself_over_its_connection() {
        let s = server().await;
        let token = s.app(Access::View).await;
        let mut socket = s.connected(&format!("/ws?dt={token}"), &[]).await;
        let mut second = s.connected(&format!("/ws?dt={token}"), &[]).await;
        // On the link of this run there is no device to remove.
        let mut link = s.connected(&format!("/ws?token={TOKEN}"), &[]).await;
        say(&mut link, json!({ "op": "unpair" })).await;
        assert_eq!(frame_soon(&mut link).await, None);
        assert_eq!(s.ctl.devices.snapshot().len(), 1);

        say(&mut socket, json!({ "op": "unpair" })).await;
        assert_eq!(first_frame(&mut socket).await, json!({ "ev": "bye", "why": "unpaired" }));
        assert!(closes(&mut socket).await);
        // Its other connection is told the same.
        assert_eq!(first_frame(&mut second).await, json!({ "ev": "bye", "why": "unpaired" }));
        assert!(closes(&mut second).await);
        assert!(s.ctl.devices.snapshot().is_empty());
        assert_eq!(s.ws_status(&format!("/ws?dt={token}"), &[]).await, 401);
        assert!(!closes(&mut link).await);
    }

    #[tokio::test]
    async fn an_app_is_told_why_its_connection_closes() {
        let s = server().await;
        let token = s.app(Access::Full).await;
        let id = s.ctl.devices.snapshot()[0].id.clone();

        // What it may do changed: told the new access, and it comes back in.
        let mut socket = s.connected(&format!("/ws?dt={token}"), &[]).await;
        s.ctl.run(crate::control::Command::Access { id: id.clone(), access: Access::View });
        assert_eq!(first_frame(&mut socket).await, json!({ "ev": "bye", "why": "access", "access": "view" }));
        assert!(closes(&mut socket).await);
        let (status, mut socket) = s.ws(&format!("/ws?dt={token}"), &[]).await;
        assert_eq!(status, 101);
        assert_eq!(first_frame(&mut socket).await["view_only"], true);
        s.ctl.run(crate::control::Command::Access { id: id.clone(), access: Access::Full });
        assert_eq!(first_frame(&mut socket).await, json!({ "ev": "bye", "why": "access", "access": "full" }));
        assert!(closes(&mut socket).await);

        // Removed on the computer: told so, and the token is of no use.
        let mut socket = s.connected(&format!("/ws?dt={token}"), &[]).await;
        s.ctl.run(crate::control::Command::Revoke(id));
        assert_eq!(first_frame(&mut socket).await, json!({ "ev": "bye", "why": "revoked" }));
        assert!(closes(&mut socket).await);
        assert_eq!(s.ws_status(&format!("/ws?dt={token}"), &[]).await, 401);
    }

    #[tokio::test]
    async fn an_app_is_told_where_to_find_this_computer_now() {
        let s = server().await;
        s.open_pairing();
        let (status, body) = s.ask_and_answer(&s.app_code(), true, Access::Full).await;
        assert_eq!(status, 200, "{body}");
        let token = body["token"].as_str().unwrap().to_string();
        let addrs = body["addrs"].as_array().expect("addrs in the answer to /pair").clone();
        // The test server's HTTPS address is up, so it is the last one.
        assert_eq!(addrs.last().unwrap(), &json!({ "addr": "mac.tail1234.ts.net:443", "kind": "https" }));
        assert!(addrs.len() <= 6);
        for a in &addrs {
            assert!(["lan", "tailscale", "https"].contains(&a["kind"].as_str().unwrap()), "{a}");
            assert_eq!(a.as_object().unwrap().len(), 2, "{a}");
        }
        assert_eq!(serde_json::Value::Array(addrs.clone()), s.ctl.reach());

        // In every hello.
        let (_, mut socket) = s.ws(&format!("/ws?dt={token}"), &[]).await;
        let hello = first_frame(&mut socket).await;
        assert_eq!(hello["addrs"], serde_json::Value::Array(addrs.clone()));
        assert!(hello["proto"].as_u64().is_some_and(|p| p >= 4), "{hello}");

        // In /info only for a paired app that sends its token.
        let s = &s;
        let info = |path: String| async move { s.http.get(format!("{}{path}", s.base)).send().await.unwrap().json::<serde_json::Value>().await.unwrap() };
        assert_eq!(info(format!("/info?dt={token}")).await["addrs"], serde_json::Value::Array(addrs));
        for path in ["/info".to_string(), "/info?dt=nope".into(), format!("/info?dt={}", &token[..token.len() - 1])] {
            let open = info(path.clone()).await;
            assert!(open.get("addrs").is_none(), "{path}: {open}");
            assert_eq!(open.as_object().unwrap().len(), 4);
        }
    }

    /// One binary frame as a client sends it (see `say`).
    async fn put(stream: &mut tokio::net::TcpStream, bytes: &[u8]) {
        assert!(bytes.len() < 126);
        let mut frame = vec![0x82, 0x80 | bytes.len() as u8, 0, 0, 0, 0];
        frame.extend_from_slice(bytes);
        stream.write_all(&frame).await.unwrap();
    }

    /// The bytes of the binary frames up to the close frame.
    async fn until_closed(stream: &mut tokio::net::TcpStream) -> Vec<u8> {
        let mut got = Vec::new();
        loop {
            let mut head = [0u8; 2];
            stream.read_exact(&mut head).await.unwrap();
            let len = match head[1] & 0x7f {
                126 => stream.read_u16().await.unwrap() as usize,
                127 => stream.read_u64().await.unwrap() as usize,
                n => n as usize,
            };
            let mut body = vec![0u8; len];
            stream.read_exact(&mut body).await.unwrap();
            match head[0] & 0x0f {
                2 => got.extend(body),
                8 => return got,
                op => panic!("unexpected frame {op}"),
            }
        }
    }

    /// `GET /file` over reqwest: status, headers, body (`Err`: broken off).
    async fn file(s: &Server, token: &str, path: &std::path::Path, extra: &[(&str, &str)]) -> (u16, HeaderMap, Result<Bytes, ()>) {
        let url = reqwest::Url::parse_with_params(&format!("{}/file", s.base), [("dt", token), ("path", path.to_str().unwrap())]).unwrap();
        let mut ask = reqwest::Client::new().get(url);
        for (k, v) in extra {
            ask = ask.header(*k, *v);
        }
        let res = ask.send().await.unwrap();
        (res.status().as_u16(), res.headers().clone(), res.bytes().await.map_err(|_| ()))
    }

    #[tokio::test]
    async fn an_app_gets_a_file_whole_or_from_where_it_stopped() {
        let s = server().await;
        let token = s.app(Access::Full).await;
        let dir = std::env::temp_dir().join(format!("playdown-remote-test-file-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a b+é.bin");
        let data: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &data).unwrap();

        let (status, headers, body) = file(&s, &token, &path, &[]).await;
        assert_eq!((status, headers["content-length"].to_str().unwrap()), (200, "3000000"));
        assert!(body.unwrap() == data);
        let tag = headers["etag"].to_str().unwrap().to_string();
        let (status, headers, body) = file(&s, &token, &path, &[("Range", "bytes=2999990-"), ("If-Range", &tag)]).await;
        assert_eq!((status, headers["content-range"].to_str().unwrap()), (206, "bytes 2999990-2999999/3000000"));
        assert_eq!(body.unwrap(), data[2_999_990..]);
        assert_eq!(file(&s, &token, &path, &[("Range", "bytes=3000001-")]).await.0, 416);
        // Another version by now: from the start again.
        std::fs::write(&path, b"new").unwrap();
        let (status, _, body) = file(&s, &token, &path, &[("Range", "bytes=2-"), ("If-Range", &tag)]).await;
        assert_eq!((status, body.unwrap().as_ref()), (200, &b"new"[..]));
        std::fs::write(&path, b"").unwrap();
        assert_eq!(file(&s, &token, &path, &[]).await.2.unwrap().len(), 0);

        assert_eq!(file(&s, &token, &dir, &[]).await.0, 400);
        assert_eq!(file(&s, &token, &dir.join("none"), &[]).await.0, 404);
        assert_eq!(file(&s, &token, std::path::Path::new("a.txt"), &[]).await.0, 400);
        assert_eq!(file(&s, "junk", &path, &[]).await.0, 401);
        assert_eq!(file(&s, TOKEN, &path, &[]).await.0, 401);
        let pipe = std::ffi::CString::new(dir.join("pipe").to_str().unwrap()).unwrap();
        unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) };
        assert_eq!(file(&s, &token, &dir.join("pipe"), &[]).await.0, 400);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_look_only_app_gets_files_of_the_open_folders_only() {
        let s = server().await;
        let token = s.app(Access::View).await;
        let dir = std::env::temp_dir().join(format!("playdown-remote-test-look-{}", std::process::id()));
        let open = dir.join("open");
        std::fs::create_dir_all(&open).unwrap();
        std::fs::write(open.join("a.txt"), "in").unwrap();
        std::fs::write(dir.join("b.txt"), "out").unwrap();
        let _ = std::os::unix::fs::symlink(dir.join("b.txt"), open.join("link"));
        assert_eq!(file(&s, &token, &open.join("a.txt"), &[]).await.0, 403, "nothing is open yet");
        *s.hub.last_workspaces.lock().unwrap() = Some(json!({ "ev": "workspaces", "workspaces": [{ "root": open }, { "root": "" }] }).to_string());
        assert_eq!(file(&s, &token, &open.join("a.txt"), &[]).await.2.unwrap(), "in");
        for outside in [dir.join("b.txt"), open.join("link"), open.join("../b.txt"), dir.join("none"), dir.join("openx")] {
            assert_eq!(file(&s, &token, &outside, &[]).await.0, 403, "{outside:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn an_app_gets_the_list_of_a_folder_it_may_read() {
        let s = server().await;
        let full = s.app(Access::Full).await;
        let dir = std::env::temp_dir().join(format!("playdown-remote-test-files-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("open")).unwrap();
        std::fs::write(dir.join("open/a.txt"), "in").unwrap();
        std::fs::write(dir.join("b.txt"), "out").unwrap();
        let ask = |token: String, root: std::path::PathBuf| {
            let url = reqwest::Url::parse_with_params(&format!("{}/files", s.base), [("dt", token.as_str()), ("root", root.to_str().unwrap())]).unwrap();
            async move {
                let res = reqwest::get(url).await.unwrap();
                (res.status().as_u16(), res.json::<serde_json::Value>().await.unwrap_or_default())
            }
        };
        let (status, all) = ask(full.clone(), dir.clone()).await;
        assert_eq!((status, all["files"].as_array().unwrap().len(), &all["bytes"]), (200, 2, &json!(5)));
        // The version is the one `/file` names.
        let f = all["files"][1].clone();
        assert_eq!(f[0], "open/a.txt");
        let tag = file(&s, &full, &dir.join("open/a.txt"), &[]).await.1["etag"].to_str().unwrap().to_string();
        assert_eq!(tag, format!("\"{:x}-{:x}\"", f[1].as_u64().unwrap(), f[2].as_u64().unwrap()));
        assert_eq!(ask(full.clone(), dir.join("b.txt")).await.0, 400);
        assert_eq!(ask(full.clone(), dir.join("none")).await.0, 404);
        assert_eq!(ask("junk".into(), dir.clone()).await.0, 401);
        // The home folder is not walked, nor what is around it.
        let home = std::path::PathBuf::from(home_folder().unwrap());
        assert_eq!(ask(full.clone(), home.clone()).await.0, 400);
        assert_eq!(ask(full.clone(), home.parent().unwrap().to_path_buf()).await.0, 400);

        let look = s.app(Access::View).await;
        *s.hub.last_workspaces.lock().unwrap() = Some(json!({ "ev": "workspaces", "workspaces": [{ "root": dir.join("open") }] }).to_string());
        assert_eq!(ask(look.clone(), dir.join("open")).await.0, 200);
        assert_eq!(ask(look, dir.clone()).await.0, 403);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_file_on_its_way_is_cut_when_the_device_goes() {
        let s = server().await;
        let token = s.app(Access::Full).await;
        let path = std::env::temp_dir().join(format!("playdown-remote-test-cut-{}", std::process::id()));
        // Sparse, and more than any buffer on the way holds.
        std::fs::File::create(&path).unwrap().set_len(1 << 30).unwrap();
        let url = reqwest::Url::parse_with_params(&format!("{}/file", s.base), [("dt", token.as_str()), ("path", path.to_str().unwrap())]).unwrap();
        let mut res = reqwest::get(url).await.unwrap();
        let mut got = res.chunk().await.unwrap().unwrap().len();
        s.ctl.devices.revoke(token.split_once('.').unwrap().0);
        let cut = loop {
            match res.chunk().await {
                Ok(Some(c)) => got += c.len(),
                Ok(None) => break false,
                Err(_) => break true,
            }
        };
        assert!(cut && got < 1 << 30, "{got}");
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn an_app_reaches_a_server_through_this_computer() {
        let s = server().await;
        let token = s.app(Access::Full).await;
        let site = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = site.local_addr().unwrap().port();
        // Larger than any buffer on the way, and closed right after.
        let page: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
        let sent = page.clone();
        tokio::spawn(async move {
            let (mut c, _) = site.accept().await.unwrap();
            let mut ask = [0u8; 5];
            c.read_exact(&mut ask).await.unwrap();
            assert_eq!(&ask, b"hello");
            c.write_all(&sent).await.unwrap();
        });
        let (status, mut socket) = s.ws(&format!("/tunnel?dt={token}&to=localhost%3A{port}"), &[]).await;
        assert_eq!(status, 101);
        put(&mut socket, b"hel").await;
        put(&mut socket, b"lo").await;
        assert!(until_closed(&mut socket).await == page);
    }

    #[tokio::test]
    async fn an_http_page_goes_through_the_proxy_of_this_computer() {
        let s = server().await;
        let token = s.app(Access::Full).await;
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = crate::proxy::Server { host: "127.0.0.1".into(), port: l.local_addr().unwrap().port(), login: None };
        crate::proxy::tests::SET.lock().unwrap().push(("by-proxy.test".into(), crate::proxy::Way::Http(server)));
        let asked = tokio::spawn(async move {
            let (mut c, _) = l.accept().await.unwrap();
            let mut all = vec![];
            while !all.ends_with(b"body") {
                all.push(c.read_u8().await.unwrap());
            }
            c.write_all(b"HTTP/1.1 200 OK\r\n\r\nok").await.unwrap();
            String::from_utf8(all).unwrap()
        });
        let (status, mut socket) = s.ws(&format!("/tunnel?dt={token}&to=by-proxy.test%3A80&plain=1"), &[]).await;
        assert_eq!(status, 101);
        put(&mut socket, b"POST /a").await;
        put(&mut socket, b"/b HTTP/1.1\r\nHost: by-proxy.test\r\n\r\n").await;
        put(&mut socket, b"body").await;
        assert_eq!(until_closed(&mut socket).await, b"HTTP/1.1 200 OK\r\n\r\nok");
        assert_eq!(asked.await.unwrap(), "POST http://by-proxy.test/a/b HTTP/1.1\r\nHost: by-proxy.test\r\n\r\nbody");
    }

    #[tokio::test]
    async fn a_tunnel_is_for_a_paired_app_that_may_do_everything() {
        let s = server().await;
        let site = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let to = format!("to=127.0.0.1%3A{}", site.local_addr().unwrap().port());
        let looks = s.app(Access::View).await;
        let full = s.app(Access::Full).await;
        assert_eq!(s.ws_status(&format!("/tunnel?dt={looks}&{to}"), &[]).await, 403);
        assert_eq!(s.ws_status(&format!("/tunnel?dt=junk&{to}"), &[]).await, 401);
        // Neither the link of this run nor a browser's cookie is a way in.
        assert_eq!(s.ws_status(&format!("/tunnel?token={TOKEN}&{to}"), &[]).await, 401);
        let cookie = s.pair("Browser").await;
        let origin = s.origin();
        let extra = [("X-Forwarded-Proto", "https"), ("Origin", origin.as_str()), ("Cookie", cookie.as_str())];
        assert_eq!(s.ws_status(&format!("/tunnel?{to}"), &extra).await, 401);
        assert_eq!(s.ws_status(&format!("/tunnel?dt={full}"), &[]).await, 400);
        assert_eq!(s.ws_status(&format!("/tunnel?dt={full}&to=nope"), &[]).await, 400);
        assert_eq!(s.ws_status(&format!("/tunnel?dt={full}&to=no-such-name.invalid%3A80"), &[]).await, 404);
        assert_eq!(s.ws_status(&format!("/tunnel?dt={full}&{to}"), &[]).await, 101);
        drop(site);
        assert_eq!(s.ws_status(&format!("/tunnel?dt={full}&{to}"), &[]).await, 502);

        // The companion's own --view-only holds for every app.
        let (s, _) = serve_test(true, false).await;
        let full = s.app(Access::Full).await;
        assert_eq!(s.ws_status(&format!("/tunnel?dt={full}&to=127.0.0.1%3A1"), &[]).await, 403);
    }

    /// The id in a paired browser's cookie.
    fn cookie_id(cookie: &str) -> String {
        cookie.split_once('=').unwrap().1.split_once('.').unwrap().0.to_string()
    }

    #[tokio::test]
    async fn the_web_tab_is_for_who_may_do_everything() {
        let s = server().await;
        assert_eq!(s.ws_status("/web", &[]).await, 401);
        assert_eq!(s.ws_status("/web?token=junk", &[]).await, 401);
        assert_eq!(s.ws_status(&format!("/web?token={TOKEN}"), &[]).await, 101);
        // An app has a way of its own.
        let app = s.app(Access::Full).await;
        assert_eq!(s.ws_status(&format!("/web?dt={app}"), &[]).await, 401);

        let origin = s.origin();
        let (full, looks) = (s.pair("Phone").await, s.pair("Tablet").await);
        s.ctl.devices.set_access(&cookie_id(&looks), Access::View);
        let from = |origin, cookie| [("X-Forwarded-Proto", "https"), ("Origin", origin), ("Cookie", cookie)];
        assert_eq!(s.ws_status("/web", &from(&origin, &full)).await, 101);
        assert_eq!(s.ws_status("/web", &from(&origin, &looks)).await, 403);
        // Another site's page in that same browser is not ours.
        assert_eq!(s.ws_status("/web", &from("https://evil.example", &full)).await, 401);
        assert_eq!(s.ws_status("/web", &[("Cookie", full.as_str())]).await, 401);

        // The page is told why, so it can say so.
        for (cookie, why) in [(&full, serde_json::Value::Null), (&looks, json!("view-only"))] {
            let (_, mut socket) = s.ws("/ws", &from(&origin, cookie)).await;
            assert_eq!(first_frame(&mut socket).await["web"], why);
        }

        // The companion's own --view-only holds for the link too.
        let (s, _) = serve_test(true, false).await;
        assert_eq!(s.ws_status(&format!("/web?token={TOKEN}"), &[]).await, 403);
    }

    #[test]
    fn the_web_tab_is_not_shown_over_a_network_that_all_can_read() {
        let none = headers(&[]);
        for (peer, why) in [
            ("127.0.0.1:5000", None),
            ("100.101.102.103:5000", None), // Tailscale carries it encrypted
            ("192.168.1.20:5000", Some("unencrypted")),
            ("10.0.0.7:5000", Some("unencrypted")),
        ] {
            let unseen = unseen_way(&peer.parse().unwrap(), &none);
            assert_eq!(web_refusal(false, unseen), why, "{peer}");
        }
        // Whoever comes over the Wi-Fi may write any header.
        let claims = headers(&[("x-forwarded-proto", "https")]);
        assert!(!unseen_way(&"192.168.1.20:5000".parse().unwrap(), &claims));
    }

    #[tokio::test]
    async fn the_web_tab_is_cut_when_the_device_may_no_longer_use_it() {
        let s = server().await;
        let origin = s.origin();
        let mut open = Vec::new();
        for name in ["Removed", "Limited"] {
            let cookie = s.pair(name).await;
            let extra = [("X-Forwarded-Proto", "https"), ("Origin", origin.as_str()), ("Cookie", cookie.as_str())];
            let (status, mut socket) = s.ws("/web", &extra).await;
            assert_eq!(status, 101);
            assert_eq!(first_frame(&mut socket).await["ev"], "marks");
            say(&mut socket, json!({ "op": "size", "w": 390, "h": 700, "dpr": 3 })).await;
            assert_eq!(first_frame(&mut socket).await["open"], false);
            if name == "Removed" {
                s.ctl.devices.revoke(&cookie_id(&cookie));
            } else {
                s.ctl.devices.set_access(&cookie_id(&cookie), Access::View);
            }
            assert!(closes(&mut socket).await, "{name}");
            open.push(socket);
        }
    }

    #[tokio::test]
    async fn the_web_tab_shows_on_one_device_and_says_what_is_missing() {
        let s = server().await;
        let path = format!("/web?token={TOKEN}");
        let (_, mut one) = s.ws(&path, &[]).await;
        assert_eq!(first_frame(&mut one).await["list"], json!([]));
        say(&mut one, json!({ "op": "size", "w": 390, "h": 700, "dpr": 2 })).await;
        assert_eq!(first_frame(&mut one).await["open"], false);
        say(&mut one, json!({ "op": "open", "url": "file:///etc/hosts" })).await;
        assert!(first_frame(&mut one).await["text"].as_str().unwrap().contains("not a web address"));
        say(&mut one, json!({ "op": "open", "url": "localhost:1" })).await;
        let opening = first_frame(&mut one).await;
        assert_eq!((&opening["url"], &opening["loading"]), (&json!("http://localhost:1"), &json!(true)));
        assert!(first_frame(&mut one).await["text"].as_str().unwrap().contains("needs Google Chrome"));
        // The address stays, to try again once there is one.
        let without = first_frame(&mut one).await;
        assert_eq!((&without["url"], &without["asleep"]), (&json!("http://localhost:1"), &json!(true)));
        say(&mut one, json!({ "op": "mark", "url": "localhost:1", "title": "Mine" })).await;
        let marks = json!([{ "url": "http://localhost:1", "title": "Mine" }]);
        assert_eq!(first_frame(&mut one).await["list"], marks);

        // On another device: the same bookmarks and tabs.
        let (_, mut two) = s.ws(&path, &[]).await;
        assert_eq!(first_frame(&mut one).await["ev"], "taken");
        assert!(closes(&mut one).await);
        assert_eq!(first_frame(&mut two).await["list"], marks);
        say(&mut two, json!({ "op": "ping" })).await;
        assert_eq!(first_frame(&mut two).await["ev"], "pong");
    }

    #[tokio::test]
    async fn an_open_tunnel_is_cut_when_the_device_may_no_longer_use_it() {
        let s = server().await;
        let site = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let to = format!("to=127.0.0.1%3A{}", site.local_addr().unwrap().port());
        let (removed, limited, stays) = (s.app(Access::Full).await, s.app(Access::Full).await, s.app(Access::Full).await);
        let mut open = Vec::new();
        for token in [&removed, &limited, &stays] {
            let (status, socket) = s.ws(&format!("/tunnel?dt={token}&{to}"), &[]).await;
            assert_eq!(status, 101);
            open.push((socket, site.accept().await.unwrap().0));
        }
        let id = |token: &str| token.split_once('.').unwrap().0.to_string();
        s.ctl.devices.revoke(&id(&removed));
        s.ctl.devices.set_access(&id(&limited), Access::View);
        // Both ends: the phone's, and the connection to the site.
        for (phone, site) in &mut open[..2] {
            assert!(closes(phone).await);
            assert!(closes(site).await);
        }
        put(&mut open[2].0, b"still here").await;
        let mut got = [0u8; 10];
        open[2].1.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"still here");
        // The phone goes: the site's connection does too.
        let (phone, mut site) = open.pop().unwrap();
        drop(phone);
        assert!(closes(&mut site).await);
    }
}
