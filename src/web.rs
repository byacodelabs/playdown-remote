//! Web server: token-gated WebSocket bridge + embedded mobile terminal page.
//! Everything is served from the binary — no CDN, no external requests.

use crate::bridge::Hub;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::{header, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use std::collections::HashMap;
use std::sync::Arc;

const PAGE: &str = include_str!("page.html");
const XTERM_JS: &str = include_str!("../assets/xterm.js");
const XTERM_CSS: &str = include_str!("../assets/xterm.css");
const FIT_JS: &str = include_str!("../assets/addon-fit.js");
const WEBGL_JS: &str = include_str!("../assets/addon-webgl.js");

#[derive(Clone)]
struct AppState {
    hub: Arc<Hub>,
    token: Arc<String>,
    view_only: bool,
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

pub async fn serve(listener: tokio::net::TcpListener, token: String, hub: Arc<Hub>, view_only: bool) {
    let state = AppState { hub, token: Arc::new(token), view_only };
    let app = Router::new()
        .route("/", get(page))
        .route("/assets/xterm.js", get(|| async { js(XTERM_JS) }))
        .route("/assets/addon-fit.js", get(|| async { js(FIT_JS) }))
        .route("/assets/addon-webgl.js", get(|| async { js(WEBGL_JS) }))
        .route("/assets/xterm.css", get(|| async { css(XTERM_CSS) }))
        .route("/auth", get(auth))
        .route("/ws", get(ws_upgrade))
        .with_state(state);

    axum::serve(listener, app).await.expect("server error");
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
fn token_ok(given: &str, expected: &str) -> bool {
    let (a, b) = (given.as_bytes(), expected.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Lets the page tell a wrong token (a link from an earlier run - the token
/// changes on every start) apart from an unreachable server: a refused
/// WebSocket looks the same either way.
async fn auth(Query(q): Query<HashMap<String, String>>, State(st): State<AppState>) -> StatusCode {
    let given = q.get("token").map(String::as_str).unwrap_or("");
    if token_ok(given, &st.token) {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::UNAUTHORIZED
    }
}

async fn ws_upgrade(
    ws: WebSocketUpgrade,
    Query(q): Query<HashMap<String, String>>,
    State(st): State<AppState>,
) -> Response {
    let given = q.get("token").map(String::as_str).unwrap_or("");
    if !token_ok(given, &st.token) {
        return (StatusCode::UNAUTHORIZED, "bad token").into_response();
    }
    ws.on_upgrade(move |socket| client(socket, st))
}

async fn client(socket: WebSocket, st: AppState) {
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

    let (mut tx, mut rx) = {
        use futures_util_split::split_ws;
        split_ws(socket)
    };

    // Where "localhost" links can be reached over Tailscale, for a phone that
    // came in over the LAN. Sent only after the token check, so the page
    // itself never shows this address to anyone.
    let tailscale = crate::tailscale_ips().first().map(|ip| ip.to_string());
    let hello = serde_json::json!({ "ev": "hello", "tailscale": tailscale });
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
    loop {
        tokio::select! {
            ev = events.recv() => {
                match ev {
                    Ok(line) => {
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
                let Some(Ok(Message::Text(text))) = msg else { break };
                let Ok(req) = serde_json::from_str::<serde_json::Value>(text.as_str()) else { continue };
                match req["op"].as_str().unwrap_or("") {
                    "sessions" | "attach" => {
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
                        if !st.view_only && text.len() <= MAX_UI_REQUEST =>
                    {
                        let _ = st.hub.to_bridge.send(text.to_string()).await;
                    }
                    // Anything that mutates the desktop (typing, PTY reflow,
                    // tab management) is blocked for view-only watchers.
                    "input" | "resize" | "open" | "close" if !st.view_only => {
                        let _ = st.hub.to_bridge.send(text.to_string()).await;
                    }
                    _ => {}
                }
            }
        }
    }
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
