//! Web server: token-gated WebSocket bridge + embedded mobile terminal page.
//! Everything is served from the binary — no CDN, no external requests.
//!
//! Two ways in. The link of this run carries a token and works on every
//! address. A paired device carries a cookie instead, which is taken only from
//! requests that came through the HTTPS address (Tailscale Serve on this
//! computer).

use crate::app_ctl::Ctl as AppCtl;
use crate::app_devices::{Access, Grant};
use crate::bridge::Hub;
use crate::control::{Control, Paired};
use crate::devices::DeviceInfo;
use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, DefaultBodyLimit, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use serde_json::json;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

const PAGE: &str = include_str!("page.html");
const XTERM_JS: &str = include_str!("../assets/xterm.js");
const XTERM_CSS: &str = include_str!("../assets/xterm.css");
const FIT_JS: &str = include_str!("../assets/addon-fit.js");
const WEBGL_JS: &str = include_str!("../assets/addon-webgl.js");

/// Wire protocol this companion speaks to its clients (page and app). Sent in
/// `hello`; a client that needs more than this shows "update Playdown".
/// 1 = the original web remote + heartbeat (`ping`/`pong`).
/// 2 = adds `rpc` (allowlisted file / meter commands, answered by `rpc_result`).
pub const PROTO: u32 = 2;

/// `rpc` commands a device may send, by class. Playdown checks the same list
/// again (src-tauri/src/rpc.rs): this one stops a bad request early and keeps
/// view-only devices from writing even if that side had a bug.
const RPC_READ: &[&str] = &[
    "list_dir_tree", "is_dir", "read_file", "fs_read_stamped", "read_image_data_url",
    "search_in_files", "is_git_repo", "git_head_content", "sys_sample", "top_processes",
    "agent_meters", "agent_usage", "agent_providers", "default_shell", "fs_watch", "fs_unwatch",
];
const RPC_WRITE: &[&str] = &[
    "write_file", "fs_write_stamped", "create_file", "create_dir", "rename_path", "delete_path",
    "kill_process", "workspace_open", "import_file",
];

/// Largest `rpc` request forwarded (a saved file travels inside one).
const MAX_RPC: usize = 16 * 1024 * 1024;

/// Why an `rpc` request is refused here, if it is.
fn rpc_refusal(cmd: &str, len: usize, view_only: bool) -> Option<&'static str> {
    if len > MAX_RPC {
        Some("request too large")
    } else if RPC_READ.contains(&cmd) {
        None
    } else if RPC_WRITE.contains(&cmd) {
        view_only.then_some("this device is view-only")
    } else {
        Some("not available remotely")
    }
}

/// Connection ids: each device behind this companion gets its own, so an
/// `rpc_result` goes only to the device that asked.
static NEXT_CID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// A client that sends nothing for this long is gone (sleeping phone, dead
/// Wi-Fi: no FIN ever arrives). Clients ping every 15 s, so three misses.
const IDLE_LIMIT: Duration = Duration::from_secs(45);
const IDLE_CHECK: Duration = Duration::from_secs(10);

fn idle_expired(last_rx: Instant, now: Instant) -> bool {
    now.saturating_duration_since(last_rx) > IDLE_LIMIT
}

/// The cookie of a paired device. `__Host-` makes the browser hold it to this
/// host over HTTPS only, whatever the attributes say.
const COOKIE: &str = "__Host-playdown_device";
/// 400 days, the longest a browser keeps a cookie. Renewed on every visit.
const COOKIE_AGE: u64 = 34_560_000;

#[derive(Clone)]
struct AppState {
    hub: Arc<Hub>,
    token: Arc<String>,
    view_only: bool,
    ctl: Arc<Control>,
    /// Devices paired from the Playdown mobile app (see `app_ctl`).
    app: Arc<AppCtl>,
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
    app: Arc<AppCtl>,
) {
    let state = AppState { hub, token: Arc::new(token), view_only, ctl, app };
    let app = Router::new()
        .route("/", get(page))
        .route("/assets/xterm.js", get(|| async { js(XTERM_JS) }))
        .route("/assets/addon-fit.js", get(|| async { js(FIT_JS) }))
        .route("/assets/addon-webgl.js", get(|| async { js(WEBGL_JS) }))
        .route("/assets/xterm.css", get(|| async { css(XTERM_CSS) }))
        .route("/auth", get(auth))
        .route("/info", get(info))
        .route("/pair", post(pair))
        .route("/ws", get(ws_upgrade))
        .route("/api/session", get(api_session))
        .route("/api/pair", post(api_pair).layer(DefaultBodyLimit::max(4096)))
        .route("/api/unpair", post(api_unpair).layer(DefaultBodyLimit::max(4096)))
        .with_state(state);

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

/// The paired device this request comes from, with its cookie value.
fn device_of<'a>(peer: &SocketAddr, headers: &'a HeaderMap, st: &AppState) -> Option<(&'a str, DeviceInfo)> {
    if !via_https(peer, headers) {
        return None;
    }
    let value = cookie_value(headers, COOKIE)?;
    Some((value, st.ctl.devices.verify(value)?))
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
                "view_only": st.view_only,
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

fn js(body: &'static str) -> Response {
    ([(header::CONTENT_TYPE, "application/javascript")], body).into_response()
}
fn css(body: &'static str) -> Response {
    ([(header::CONTENT_TYPE, "text/css")], body).into_response()
}

async fn page(State(st): State<AppState>) -> Html<String> {
    // The token itself never reaches the server via the page URL (it lives in
    // the #fragment); only the WS handshake carries it.
    Html(
        PAGE.replace("__VIEW_ONLY__", if st.view_only { "true" } else { "false" })
            .replace("__VERSION__", env!("CARGO_PKG_VERSION")),
    )
}

/// Constant-time-ish comparison (length check + XOR fold).
pub(crate) fn same_secret(given: &str, expected: &str) -> bool {
    let (a, b) = (given.as_bytes(), expected.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Who is knocking: the per-run token (the browser page) or an app device's
/// token (`dt`). None = refused; Some(None) = the run token.
fn authenticate(q: &HashMap<String, String>, st: &AppState) -> Option<Option<Grant>> {
    if let Some(dt) = q.get("dt") {
        return st.app.devices.find(dt).map(Some);
    }
    let given = q.get("token").map(String::as_str).unwrap_or("");
    same_secret(given, &st.token).then_some(None)
}

/// Lets the page tell a wrong token (a link from an earlier run - the token
/// changes on every start) apart from an unreachable server: a refused
/// WebSocket looks the same either way. The app uses it to tell a revoked
/// device from an unreachable computer.
async fn auth(Query(q): Query<HashMap<String, String>>, State(st): State<AppState>) -> StatusCode {
    if authenticate(&q, &st).is_some() {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::UNAUTHORIZED
    }
}

/// `GET /info`: no secrets, enough for an app to check versions.
async fn info(State(st): State<AppState>) -> axum::Json<serde_json::Value> {
    axum::Json(st.app.info())
}

/// `POST /pair`: trade a pairing code for a device token (after approval).
async fn pair(
    State(st): State<AppState>,
    ConnectInfo(from): ConnectInfo<SocketAddr>,
    axum::Json(body): axum::Json<serde_json::Value>,
) -> Response {
    let (status, json) = st.app.pair(&body, from.ip()).await;
    (StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), axum::Json(json)).into_response()
}

async fn ws_upgrade(
    ws: WebSocketUpgrade,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    State(st): State<AppState>,
) -> Response {
    // A device paired from the Playdown app: its own token.
    if q.contains_key("dt") {
        return match authenticate(&q, &st) {
            Some(grant) => ws.on_upgrade(move |socket| client(socket, st, None, grant)),
            None => (StatusCode::UNAUTHORIZED, "bad token").into_response(),
        };
    }
    // The link of this run: a token, good on every address.
    if let Some(given) = q.get("token") {
        if !same_secret(given, &st.token) {
            return (StatusCode::UNAUTHORIZED, "bad token").into_response();
        }
        return ws.on_upgrade(move |socket| client(socket, st, None, None));
    }
    // A paired device: its cookie, through the HTTPS address, from our page.
    if same_origin(&headers) {
        if let Some((_, device)) = device_of(&peer, &headers, &st) {
            return ws.on_upgrade(move |socket| client(socket, st, Some(device), None));
        }
    }
    (StatusCode::UNAUTHORIZED, "bad token").into_response()
}

async fn client(socket: WebSocket, st: AppState, device: Option<DeviceInfo>, grant: Option<Grant>) {
    // A device paired as view-only never writes, whatever the companion's own mode.
    let view_only = st.view_only || grant.as_ref().is_some_and(|g| g.access == Access::View);
    // A paired device shows as online for as long as it is attached, and is
    // cut off the moment it is removed. Listening starts before the device is
    // counted in, so a removal in between is not missed.
    let mut removals = st.ctl.devices.removals();
    let _online = match &device {
        Some(d) => match st.ctl.devices.connect(&d.id) {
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
    let cid = NEXT_CID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);

    // An app device: count it, remember when it was last here, and leave when
    // it is revoked.
    struct DeviceGuard(Arc<AppCtl>, String);
    impl Drop for DeviceGuard {
        fn drop(&mut self) {
            self.0.devices.presence(&self.1, false);
            self.0.announce_devices();
        }
    }
    let _app_device = grant.as_ref().map(|g| {
        st.app.devices.presence(&g.id, true);
        st.app.announce_devices();
        DeviceGuard(st.app.clone(), g.id.clone())
    });
    let mut revoked = st.app.revoke.subscribe();
    // Playdown keeps a folder watcher per device: tell it when this one leaves.
    struct Gone(tokio::sync::mpsc::Sender<String>, u64);
    impl Drop for Gone {
        fn drop(&mut self) {
            let _ = self.0.try_send(serde_json::json!({ "op": "client_gone", "cid": self.1 }).to_string());
        }
    }
    let _gone = Gone(st.hub.to_bridge.clone(), cid);

    let (mut tx, mut rx) = {
        use futures_util_split::split_ws;
        split_ws(socket)
    };

    // Where "localhost" links can be reached over Tailscale, for a phone that
    // came in over the LAN. Sent only after the token check, so the page
    // itself never shows this address to anyone.
    let tailscale = crate::tailscale_ips().first().map(|ip| ip.to_string());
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
    });
    if tx.send_text(hello.to_string()).await.is_err() {
        return;
    }

    // Replay the latest session list so the UI renders instantly.
    // (Clone out first — a MutexGuard held across .await makes the future !Send.)
    let snap = st.hub.last_sessions.lock().unwrap().clone();
    if let Some(snap) = snap {
        if tx.send_text(snap).await.is_err() {
            return;
        }
    }

    let snap = st.hub.last_workspaces.lock().unwrap().clone();
    if let Some(snap) = snap {
        if tx.send_text(snap).await.is_err() {
            return;
        }
    }
    // Terminals this device has attached: only their output is sent to it
    // (with three projects open, everything to everyone is a waste of battery).
    let mut attached: std::collections::HashSet<String> = Default::default();

    // Chat-UI sessions this phone watches, released on every exit path.
    struct UiWatch(std::sync::Arc<crate::bridge::Hub>, std::collections::HashSet<String>);
    impl Drop for UiWatch {
        fn drop(&mut self) {
            for id in self.1.drain() {
                self.0.ui_detach(&id);
            }
        }
    }
    let mut watching = UiWatch(st.hub.clone(), Default::default());

    let mut events = st.hub.events.subscribe();
    let mut last_rx = Instant::now();
    let mut idle_tick = tokio::time::interval(IDLE_CHECK);
    loop {
        tokio::select! {
            // Revoked on the computer: close now. (Lagged = missed a message,
            // so check the store instead of trusting the channel.)
            _ = revoked.recv() => {
                if let Some(g) = &grant {
                    if !st.app.devices.exists(&g.id) { break; }
                }
            }
            _ = idle_tick.tick() => {
                // Free the viewer slot and every watch (the guards above run
                // on this break) instead of waiting for a FIN that never comes.
                if idle_expired(last_rx, Instant::now()) { break; }
            }
            gone = removals.recv(), if watch_removals => {
                use tokio::sync::broadcast::error::RecvError;
                let mine = device.as_ref().map(|d| d.id.as_str()).unwrap_or("");
                match gone {
                    Ok(id) if id == mine => break,
                    Ok(_) => {}
                    // Some removals went by unseen: look instead.
                    Err(RecvError::Lagged(_)) => {
                        if !st.ctl.devices.contains(mine) { break; }
                    }
                    Err(RecvError::Closed) => watch_removals = false,
                }
            }
            ev = events.recv() => {
                match ev {
                    Ok(line) => {
                        // An rpc answer is for one device only.
                        if (line.contains("\"ev\":\"rpc_result\"") || line.contains("\"ev\":\"fs_change\"")) && !is_for(&line, cid) { continue; }
                        if is_terminal_data(&line) && !term_id(&line).is_some_and(|i| attached.contains(i)) { continue; }
                        if tx.send_text(line).await.is_err() { break; }
                    }
                    // This phone fell behind and missed some updates: the
                    // chats it watches are sent whole again.
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        for id in &watching.1 {
                            st.hub.ui_reask(id);
                        }
                    }
                    Err(_) => break,
                }
            }
            msg = rx.next_msg() => {
                let Some(Ok(m)) = msg else { break };
                last_rx = Instant::now(); // any frame proves the client is alive
                let text = match m {
                    Message::Text(t) => t,
                    Message::Close(_) => break,
                    // Ping/Pong frames (native clients) and binary: not requests.
                    _ => continue,
                };
                let Ok(req) = serde_json::from_str::<serde_json::Value>(text.as_str()) else { continue };
                match req["op"].as_str().unwrap_or("") {
                    // Run an allowlisted command on the computer (files, meters).
                    // The answer comes back as `rpc_result` with the same `rid`.
                    "rpc" => {
                        let rid = req["rid"].clone();
                        let cmd = req["cmd"].as_str().unwrap_or("");
                        if let Some(why) = rpc_refusal(cmd, text.len(), view_only) {
                            let ev = serde_json::json!({ "ev": "rpc_result", "rid": rid, "ok": false, "error": why });
                            if tx.send_text(ev.to_string()).await.is_err() { break; }
                            continue;
                        }
                        // Our id, never the device's: it must not read another's answers.
                        let mut fwd = req.clone();
                        fwd["cid"] = serde_json::json!(cid);
                        // Playdown refuses writes for this device too (second layer).
                        fwd["ro"] = serde_json::json!(view_only);
                        let _ = st.hub.to_bridge.send(fwd.to_string()).await;
                    }
                    // Heartbeat: lets the client tell a live link from a dead
                    // one (a sleeping phone or a switched network keeps its
                    // socket "open" for minutes).
                    "ping" => {
                        if tx.send_text("{\"ev\":\"pong\"}".to_string()).await.is_err() { break; }
                    }
                    "sessions" => {
                        let _ = st.hub.to_bridge.send(text.to_string()).await;
                    }
                    "attach" => {
                        if let Some(id) = ui_id(&req) {
                            // Bounded: a client cannot grow this without limit.
                            if attached.len() < 64 { attached.insert(id.to_string()); }
                        }
                        let _ = st.hub.to_bridge.send(text.to_string()).await;
                    }
                    // Watching a chat-UI session changes nothing on the
                    // computer, so view-only phones may do it.
                    "ui_attach" => {
                        if let Some(id) = ui_id(&req) {
                            if watching.1.insert(id.to_string()) {
                                st.hub.ui_attach(id);
                            } else {
                                // Reopened, or out of step: ask for the whole chat again.
                                st.hub.ui_reask(id);
                            }
                        }
                    }
                    "ui_detach" => {
                        if let Some(id) = ui_id(&req) {
                            if watching.1.remove(id) {
                                st.hub.ui_detach(id);
                            }
                        }
                    }
                    // Listing past Claude sessions only reads: view-only phones may.
                    "ui_history" if text.len() <= 4096 => {
                        let _ = st.hub.to_bridge.send(text.to_string()).await;
                    }
                    // Opening a picture from the chat only reads: view-only phones may.
                    "ui_pic" if ui_id(&req).is_some() && text.len() <= 4096 => {
                        let _ = st.hub.to_bridge.send(text.to_string()).await;
                    }
                    // Reading every step of a workflow agent only reads: view-only phones may.
                    "ui_steps" if ui_id(&req).is_some() && text.len() <= 4096 => {
                        let _ = st.hub.to_bridge.send(text.to_string()).await;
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
                    // tab management) is blocked for view-only watchers.
                    "input" | "resize" | "open" | "close" | "rename" if !view_only => {
                        let _ = st.hub.to_bridge.send(text.to_string()).await;
                    }
                    _ => {}
                }
            }
        }
    }
}

/// Terminal bytes (live output, or the replay after `attach`).
fn is_terminal_data(line: &str) -> bool {
    // Keys come sorted (`data`, `ev`, `id`); base64 holds no quotes, so a plain
    // search cannot be fooled by the payload.
    line.contains("\"ev\":\"output\"") || line.contains("\"ev\":\"scrollback\"")
}

/// The session id of an `output`/`scrollback` line (`"id":"..."`, no escapes).
fn term_id(line: &str) -> Option<&str> {
    let i = line.find("\"id\":\"")? + 6;
    let rest = &line[i..];
    Some(&rest[..rest.find('"')?])
}

/// Does this `rpc_result` line belong to device `cid`?
fn is_for(line: &str, cid: u64) -> bool {
    serde_json::from_str::<serde_json::Value>(line)
        .ok()
        .and_then(|v| v["cid"].as_u64())
        == Some(cid)
}

/// Largest `ui_*` request forwarded (a message with attachments, base64).
const MAX_UI_REQUEST: usize = 16 * 1024 * 1024;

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
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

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
    }

    impl Drop for Server {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    async fn server() -> Server {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("playdown-remote-test-web-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let devices = Devices::load(dir.join("remote-devices.json"));
        let ready = https::State::Ready { url: "https://mac.tail1234.ts.net/".into() };
        let ctl = Control::new(true, false, TOKEN.into(), devices, ready);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = listener.local_addr().unwrap().to_string();
        let hub = crate::bridge::start(dir.join("no-bridge.sock").to_string_lossy().into_owned(), false);
        let app = crate::app_ctl::Ctl::new(crate::app_devices::Devices::load(Some(dir.join("app-devices.json"))), hub.clone(), 0);
        let _ = hub.ctl.set(app.clone());
        tokio::spawn(serve(listener, TOKEN.into(), hub, false, ctl.clone(), app));
        Server { base: format!("http://{host}"), host, ctl, dir, http: reqwest::Client::new() }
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
}

#[cfg(test)]
mod app_tests {
    use super::*;

    #[test]
    fn a_silent_client_is_dropped_only_after_the_idle_limit() {
        let t0 = Instant::now();
        assert!(!idle_expired(t0, t0 + Duration::from_secs(44)));
        assert!(idle_expired(t0, t0 + Duration::from_secs(46)));
        // Clock oddities never underflow.
        assert!(!idle_expired(t0 + Duration::from_secs(5), t0));
    }

    #[test]
    fn rpc_is_allowlisted_and_writes_need_a_writable_device() {
        assert_eq!(rpc_refusal("read_file", 100, true), None);
        assert_eq!(rpc_refusal("write_file", 100, false), None);
        assert_eq!(rpc_refusal("write_file", 100, true), Some("this device is view-only"));
        assert_eq!(rpc_refusal("term_open", 100, false), Some("not available remotely"));
        assert_eq!(rpc_refusal("", 100, false), Some("not available remotely"));
        assert_eq!(rpc_refusal("read_file", MAX_RPC + 1, false), Some("request too large"));
        // No command is both readable and writable.
        assert!(RPC_READ.iter().all(|c| !RPC_WRITE.contains(c)));
    }

    #[test]
    fn an_answer_goes_only_to_the_device_that_asked() {
        let line = r#"{"cid":4,"ev":"rpc_result","ok":true,"result":1,"rid":9}"#;
        assert!(is_for(line, 4));
        assert!(!is_for(line, 5));
        assert!(!is_for(r#"{"ev":"rpc_result","ok":true}"#, 4), "no cid: nobody");
        assert!(!is_for("not json", 4));
    }

    #[test]
    fn three_missed_pings_fit_inside_the_limit() {
        // Clients ping every 15 s: two lost pings are tolerated, the third is not.
        assert!(IDLE_LIMIT > Duration::from_secs(30) && IDLE_LIMIT <= Duration::from_secs(60));
        assert!(IDLE_CHECK < IDLE_LIMIT);
    }

    #[test]
    fn terminal_lines_are_recognised_whatever_the_key_order() {
        let a = r#"{"data":"aGk=","ev":"output","id":"t1"}"#;
        let b = r#"{"ev":"scrollback","id":"t2","data":"aGk="}"#;
        assert!(is_terminal_data(a) && is_terminal_data(b));
        assert_eq!(term_id(a), Some("t1"));
        assert_eq!(term_id(b), Some("t2"));
        assert!(!is_terminal_data(r#"{"ev":"sessions","sessions":[{"id":"t1"}]}"#));
        assert!(!is_terminal_data(r#"{"ev":"workspaces","workspaces":[]}"#));
    }
}
