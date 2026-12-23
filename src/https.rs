//! The HTTPS address: `tailscale serve` in front of this server.
//!
//! Tailscale can answer `https://<machine>.<tailnet>.ts.net` inside the
//! tailnet, with a real certificate, and pass the requests on to a local
//! port. That gives a phone one address that stays the same at home and away,
//! and a page it can install as an app.
//!
//! This module only runs the local `tailscale` command: it opens no connection
//! of its own, and it never changes a serve setup that does not point at us.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;

/// Where the HTTPS address stands. A supervisor gets it as it changes.
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// Not asked for.
    Off,
    /// Asked for, not known yet.
    Starting,
    Ready { url: String },
    /// `error` says what is wrong, `hint` what the user can do about it.
    Error { error: String, hint: String },
}

impl State {
    pub fn to_json(&self) -> Value {
        match self {
            State::Off => json!({ "state": "off" }),
            State::Starting => json!({ "state": "starting" }),
            State::Ready { url } => json!({ "state": "ready", "url": url }),
            State::Error { error, hint } => json!({ "state": "error", "error": error, "hint": hint }),
        }
    }

    /// The line a supervisor gets when the state changes.
    pub fn to_event(&self) -> Value {
        let mut event = self.to_json();
        event["event"] = "https".into();
        event
    }

    /// Tailscale itself is not up (yet): worth another try once it is.
    pub fn tailscale_down(&self) -> bool {
        *self == not_running()
    }
}

/// HTTPS ports tried in this order. The first is the one with the short
/// address; the others are for a computer that already serves something else.
const PORTS: [u16; 3] = [443, 8443, 10000];

/// Reading Tailscale's state is quick or it is stuck.
const QUICK: Duration = Duration::from_secs(10);
/// Changing the serve setup can wait on the coordination server.
const SLOW: Duration = Duration::from_secs(30);
/// How long the output of a finished command may still take to arrive.
const GRACE: Duration = Duration::from_secs(2);

/// Outside PATH: an app started from the Dock gets a short PATH, and the
/// macOS app keeps its command inside the bundle.
const KNOWN_PLACES: [&str; 5] = [
    "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
    "/usr/local/bin/tailscale",
    "/opt/homebrew/bin/tailscale",
    "/usr/bin/tailscale",
    "/usr/sbin/tailscale",
];

fn find_cli() -> Option<PathBuf> {
    let on_path: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).map(|dir| dir.join("tailscale")).collect())
        .unwrap_or_default();
    on_path
        .into_iter()
        .chain(KNOWN_PLACES.iter().map(PathBuf::from))
        .find(|p| p.is_file())
}

/// The last part of what a command said, short enough to show in Settings.
fn tail(text: &str) -> String {
    let text = text.trim();
    let from = text.char_indices().rev().nth(399).map_or(0, |(i, _)| i);
    text[from..].to_string()
}

/// What one of the command's pipes carried. Something the command started can
/// hold a pipe open after the command itself is done: that is not waited for.
async fn collect(mut reader: tokio::task::JoinHandle<Vec<u8>>) -> String {
    match tokio::time::timeout(GRACE, &mut reader).await {
        Ok(Ok(bytes)) => String::from_utf8_lossy(&bytes).into_owned(),
        _ => {
            reader.abort();
            String::new()
        }
    }
}

/// The tailscale commands that are running right now, by process id.
static RUNNING: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());

/// A command's entry in `RUNNING`, taken out again when this is dropped.
struct Listed(Option<u32>);

impl Listed {
    fn new(pid: Option<u32>) -> Listed {
        if let Some(pid) = pid {
            RUNNING.lock().unwrap().push(pid);
        }
        Listed(pid)
    }
}

impl Drop for Listed {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            RUNNING.lock().unwrap().retain(|p| *p != pid);
        }
    }
}

fn kill_all(pids: &[u32]) {
    for pid in pids {
        let _ = std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Stop every tailscale command that is still running. For the moment we
/// leave through `process::exit`: the time limit in `run` goes with us, and
/// a command that waits for something would wait on with nobody to end it.
pub fn stop_running() {
    let pids = std::mem::take(&mut *RUNNING.lock().unwrap());
    kill_all(&pids);
}

/// Run the tailscale command and return what it printed. Past `limit` it is
/// killed and reaped: no call here may leave a process behind.
async fn run(cli: &Path, args: &[&str], limit: Duration) -> Result<String, String> {
    let mut child = tokio::process::Command::new(cli)
        .args(args)
        // The binary inside Tailscale.app is the app and the command in one.
        // It only acts as the command when its environment looks like a
        // terminal's (TERM, SHLVL). Started by an app that was opened from
        // the Dock it has neither: it then tries to open as the app, prints
        // "The Tailscale GUI failed to start" and exits with 0. This asks for
        // the command outright (seen with Tailscale 1.98 on macOS).
        .env("TAILSCALE_BE_CLI", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // If this future is dropped while it waits, the child goes with it.
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("Could not start {}: {e}", cli.display()))?;
    let listed = Listed::new(child.id());
    let (Some(mut stdout), Some(mut stderr)) = (child.stdout.take(), child.stderr.take()) else {
        let _ = child.kill().await;
        return Err("Could not read what tailscale says.".into());
    };
    // Read while it runs: a long answer would otherwise fill the pipe and
    // stop the command before it can exit.
    let out = tokio::spawn(async move {
        let mut bytes = Vec::new();
        let _ = stdout.read_to_end(&mut bytes).await;
        bytes
    });
    let err = tokio::spawn(async move {
        let mut bytes = Vec::new();
        let _ = stderr.read_to_end(&mut bytes).await;
        bytes
    });
    let status = match tokio::time::timeout(limit, child.wait()).await {
        Ok(Ok(status)) => status,
        Ok(Err(e)) => {
            out.abort();
            err.abort();
            return Err(e.to_string());
        }
        Err(_) => {
            let _ = child.kill().await; // kills, then waits for it
            // What it printed before it got stuck is the useful part: Tailscale
            // prints the link that turns a feature on, then waits for it.
            let said = collect(out).await + &collect(err).await;
            return Err(tail(&format!(
                "tailscale {} did not finish in {} seconds. {}",
                args.first().copied().unwrap_or(""),
                limit.as_secs(),
                said.trim()
            )));
        }
    };
    // It has ended and was reaped: its process id is no longer ours to signal.
    drop(listed);
    let (out, err) = (collect(out).await, collect(err).await);
    if status.success() {
        Ok(out)
    } else {
        Err(tail(if err.trim().is_empty() { &out } else { &err }))
    }
}

fn error(error: &str, hint: &str) -> State {
    State::Error { error: error.into(), hint: hint.into() }
}

fn not_installed() -> State {
    error(
        "Tailscale is not installed on this computer.",
        "Install Tailscale and sign in, then turn this on again.",
    )
}

fn not_running() -> State {
    error(
        "Tailscale is not running.",
        "Start Tailscale on this computer. This turns on by itself once it is up.",
    )
}

fn no_certificates() -> State {
    error(
        "HTTPS certificates are off for this tailnet.",
        "Turn on MagicDNS and HTTPS Certificates on the DNS page of the Tailscale admin console, then turn this on again.",
    )
}

fn ports_busy() -> State {
    error(
        "Tailscale Serve already uses ports 443, 8443 and 10000 on this computer.",
        "Free one of them with tailscale serve, then turn this on again. An address left from another --port of \
         playdown-remote goes away with: playdown-remote --port <that port> --https-off",
    )
}

fn open_to_internet(port: u16) -> State {
    error(
        "Tailscale Funnel opens this address to the whole internet.",
        &format!("Turn Funnel off for it: tailscale funnel --https={port} off"),
    )
}

/// The command ran and said no (or said something this version cannot read).
fn refused(said: &str) -> State {
    let hint = if cfg!(target_os = "linux") {
        "On Linux, Tailscale may need: sudo tailscale set --operator=$USER"
    } else {
        "Check Tailscale on this computer, then turn this on again."
    };
    let said = if said.trim().is_empty() { "Tailscale did not accept the change." } else { said };
    error(said, hint)
}

/// This computer's name for certificates, out of `tailscale status --json`.
fn parse_status(json: &str) -> Result<String, State> {
    let v: Value = serde_json::from_str(json).map_err(|_| refused("Tailscale's answer could not be read."))?;
    if v["BackendState"].as_str() != Some("Running") {
        return Err(not_running());
    }
    match v["CertDomains"].as_array().and_then(|names| names.first()).and_then(Value::as_str) {
        Some(name) if !name.trim_end_matches('.').is_empty() => Ok(name.trim_end_matches('.').to_string()),
        _ => Err(no_certificates()),
    }
}

#[derive(Debug, PartialEq)]
enum PortPlan {
    /// This port already passes requests on to us: nothing to change.
    Ours(u16),
    /// As `Ours`, but Funnel publishes the port to the internet.
    Public(u16),
    /// Nothing is served on this port yet.
    Free(u16),
    /// Every port we would use serves something else.
    Busy,
}

/// Pick the HTTPS port from `tailscale serve status --json`. `None` when that
/// answer cannot be read: then nothing is changed, because a port that only
/// looks free would be taken away from whatever it serves.
fn plan_port(serve_json: &str, host: &str, backend: u16) -> Option<PortPlan> {
    // No setup at all prints `null`, `{}` or nothing.
    let v: Value = if serve_json.trim().is_empty() { Value::Null } else { serde_json::from_str(serve_json).ok()? };
    if !v.is_null() && !v.is_object() {
        return None;
    }
    // Tailscale writes a bare port as 127.0.0.1; a target typed by hand can say localhost.
    let ours = [format!("http://127.0.0.1:{backend}"), format!("http://localhost:{backend}")];
    let site = |port: u16| format!("{host}:{port}");
    let funnel = |port: u16| v["AllowFunnel"][site(port)].as_bool() == Some(true);
    // A port that already points at us wins, wherever it is: the address a
    // phone has on its home screen must not move.
    for port in PORTS {
        // Served with HTTPS, or it is not the address we hand out: a port set
        // up by hand with --http would give a link that cannot open.
        let https = v["TCP"][port.to_string()]["HTTPS"].as_bool() == Some(true);
        let target = v["Web"][site(port)]["Handlers"]["/"]["Proxy"].as_str();
        if https && target.is_some_and(|t| ours.iter().any(|o| o == t.trim_end_matches('/'))) {
            return Some(if funnel(port) { PortPlan::Public(port) } else { PortPlan::Ours(port) });
        }
    }
    // A serve command left running in a terminal keeps its setup under
    // "Foreground", one entry per session.
    let in_foreground = |port: u16| {
        v["Foreground"]
            .as_object()
            .is_some_and(|sessions| sessions.values().any(|s| !s["TCP"][port.to_string()].is_null()))
    };
    for port in PORTS {
        let taken = !v["TCP"][port.to_string()].is_null()
            || !v["Web"][site(port)].is_null()
            || funnel(port)
            || in_foreground(port);
        if !taken {
            return Some(PortPlan::Free(port));
        }
    }
    Some(PortPlan::Busy)
}

fn url_for(host: &str, port: u16) -> String {
    if port == 443 {
        format!("https://{host}/")
    } else {
        format!("https://{host}:{port}/")
    }
}

/// Make sure Tailscale serves an HTTPS address for `backend` (our own port),
/// and return it. Safe to repeat: an address that already points at us is
/// reused as it is.
pub async fn ensure(backend: u16) -> State {
    let Some(cli) = find_cli() else { return not_installed() };
    // A status call that fails is Tailscale not answering at all.
    let Ok(status) = run(&cli, &["status", "--json"], QUICK).await else { return not_running() };
    let host = match parse_status(&status) {
        Ok(host) => host,
        Err(state) => return state,
    };
    let serving = match run(&cli, &["serve", "status", "--json"], QUICK).await {
        Ok(json) => json,
        Err(said) => return refused(&said),
    };
    let port = match plan_port(&serving, &host, backend) {
        None => return refused("Tailscale's serve setup could not be read."),
        Some(PortPlan::Busy) => return ports_busy(),
        Some(PortPlan::Public(port)) => return open_to_internet(port),
        Some(PortPlan::Ours(port)) => port,
        Some(PortPlan::Free(port)) => {
            let https = format!("--https={port}");
            let target = format!("http://127.0.0.1:{backend}");
            if let Err(said) = run(&cli, &["serve", "--bg", &https, &target], SLOW).await {
                return refused(&said);
            }
            // Believe the setup, not the exit code.
            let now = run(&cli, &["serve", "status", "--json"], QUICK).await.unwrap_or_default();
            match plan_port(&now, &host, backend) {
                Some(PortPlan::Ours(port)) => port,
                Some(PortPlan::Public(port)) => return open_to_internet(port),
                _ => return refused("Tailscale took the command, but the address is not in its setup."),
            }
        }
    };
    State::Ready { url: url_for(&host, port) }
}

/// Take our HTTPS address out of Tailscale again. `Ok` says what was done.
pub async fn off(backend: u16) -> Result<String, String> {
    let message = |state: State| match state {
        State::Error { error, hint } => format!("{error} {hint}"),
        _ => String::new(),
    };
    let cli = find_cli().ok_or_else(|| message(not_installed()))?;
    let status = run(&cli, &["status", "--json"], QUICK).await.map_err(|_| message(not_running()))?;
    let host = parse_status(&status).map_err(message)?;
    let ours = |serving: &str| match plan_port(serving, &host, backend) {
        None => Err("Tailscale's serve setup could not be read.".to_string()),
        Some(PortPlan::Ours(port)) | Some(PortPlan::Public(port)) => Ok(Some(port)),
        Some(PortPlan::Free(_)) | Some(PortPlan::Busy) => Ok(None),
    };
    let mut removed = Vec::new();
    // One port at a time, reading the setup again each time: it is what
    // Tailscale holds now that decides, not what it held a moment ago.
    let mut serving = run(&cli, &["serve", "status", "--json"], QUICK).await?;
    while let Some(port) = ours(&serving)? {
        // Only the handler on "/" is ours. Without the path, Tailscale takes
        // every handler on the port away, also one the user put beside it.
        run(&cli, &["serve", &format!("--https={port}"), "--set-path=/", "off"], SLOW).await?;
        serving = run(&cli, &["serve", "status", "--json"], QUICK).await?;
        if ours(&serving)? == Some(port) {
            return Err(format!("Tailscale took the command, but {} is still set.", url_for(&host, port)));
        }
        removed.push(url_for(&host, port));
    }
    Ok(if removed.is_empty() {
        "No HTTPS address of this port is set in Tailscale.".to_string()
    } else {
        format!("Removed {}", removed.join(", "))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: &str = "mac.tail1234.ts.net";

    fn status(backend: &str, certs: &str) -> String {
        format!(r#"{{"BackendState":"{backend}","CertDomains":{certs},"Self":{{"DNSName":"mac.tail1234.ts.net."}}}}"#)
    }

    /// A serve setup as `tailscale serve status --json` prints it (v1.98).
    fn serving(entries: &[(u16, &str)]) -> String {
        let mut tcp = serde_json::Map::new();
        let mut web = serde_json::Map::new();
        for (port, proxy) in entries {
            tcp.insert(port.to_string(), json!({ "HTTPS": true }));
            web.insert(format!("{HOST}:{port}"), json!({ "Handlers": { "/": { "Proxy": proxy } } }));
        }
        json!({ "TCP": tcp, "Web": web }).to_string()
    }

    #[test]
    fn the_name_comes_from_a_running_tailscale_with_certificates() {
        assert_eq!(parse_status(&status("Running", r#"["mac.tail1234.ts.net"]"#)), Ok(HOST.to_string()));
        // A trailing dot is DNS spelling, not part of the address.
        assert_eq!(parse_status(&status("Running", r#"["mac.tail1234.ts.net."]"#)), Ok(HOST.to_string()));
    }

    #[test]
    fn a_stopped_tailscale_and_a_tailnet_without_certificates_say_what_to_do() {
        assert_eq!(parse_status(&status("Stopped", r#"["mac.tail1234.ts.net"]"#)), Err(not_running()));
        assert_eq!(parse_status(&status("NeedsLogin", "null")), Err(not_running()));
        assert_eq!(parse_status(&status("Running", "null")), Err(no_certificates()));
        assert_eq!(parse_status(&status("Running", "[]")), Err(no_certificates()));
        assert!(matches!(parse_status("not json"), Err(State::Error { .. })));
    }

    #[test]
    fn the_first_port_is_taken_when_nothing_is_served() {
        for none in ["", "null", "{}", "\n"] {
            assert_eq!(plan_port(none, HOST, 7423), Some(PortPlan::Free(443)), "for {none:?}");
        }
    }

    #[test]
    fn a_port_that_points_at_us_is_reused() {
        let s = serving(&[(443, "http://127.0.0.1:7423")]);
        assert_eq!(plan_port(&s, HOST, 7423), Some(PortPlan::Ours(443)));
    }

    #[test]
    fn a_target_typed_by_hand_is_still_ours() {
        for target in ["http://localhost:7423", "http://127.0.0.1:7423/"] {
            let s = serving(&[(443, target)]);
            assert_eq!(plan_port(&s, HOST, 7423), Some(PortPlan::Ours(443)), "for {target}");
        }
        // Another host or scheme is not.
        for target in ["http://192.168.1.5:7423", "https://127.0.0.1:7423", "http://127.0.0.1:74230"] {
            let s = serving(&[(443, target)]);
            assert_eq!(plan_port(&s, HOST, 7423), Some(PortPlan::Free(8443)), "for {target}");
        }
    }

    #[test]
    fn a_port_served_as_plain_http_is_not_our_address() {
        // Typed by hand: tailscale serve --http=8443 <our port>.
        let s = json!({
            "TCP": { "8443": { "HTTP": true } },
            "Web": { format!("{HOST}:8443"): { "Handlers": { "/": { "Proxy": "http://127.0.0.1:7423" } } } },
        })
        .to_string();
        // Not ours, and not free either: we take another port and leave it be.
        assert_eq!(plan_port(&s, HOST, 7423), Some(PortPlan::Free(443)));
    }

    #[test]
    fn busy_ports_may_be_our_own_from_another_port() {
        let State::Error { hint, .. } = ports_busy() else { panic!("busy ports are an error") };
        assert!(hint.contains("--https-off"), "{hint}");
        assert!(!hint.contains("  "), "{hint}"); // the line break in the source adds no gap
    }

    #[test]
    fn a_port_that_serves_something_else_is_left_alone() {
        let s = serving(&[(443, "http://127.0.0.1:3000")]);
        assert_eq!(plan_port(&s, HOST, 7423), Some(PortPlan::Free(8443)));
        // The same port number on another backend is not ours either.
        let s = serving(&[(443, "http://127.0.0.1:7423")]);
        assert_eq!(plan_port(&s, HOST, 7424), Some(PortPlan::Free(8443)));
    }

    #[test]
    fn our_port_is_found_behind_ports_that_serve_something_else() {
        let s = serving(&[(443, "http://127.0.0.1:3000"), (8443, "http://127.0.0.1:7423")]);
        assert_eq!(plan_port(&s, HOST, 7423), Some(PortPlan::Ours(8443)));
    }

    #[test]
    fn no_port_is_taken_when_all_of_them_serve_something_else() {
        let s = serving(&[
            (443, "http://127.0.0.1:3000"),
            (8443, "http://127.0.0.1:3001"),
            (10000, "http://127.0.0.1:3002"),
        ]);
        assert_eq!(plan_port(&s, HOST, 7423), Some(PortPlan::Busy));
    }

    #[test]
    fn a_port_forwarded_as_plain_tcp_counts_as_taken() {
        let s = json!({ "TCP": { "443": { "TCPForward": "127.0.0.1:5432" } } }).to_string();
        assert_eq!(plan_port(&s, HOST, 7423), Some(PortPlan::Free(8443)));
    }

    #[test]
    fn a_serve_command_left_running_in_a_terminal_counts_as_taken() {
        let s = json!({ "Foreground": { "abc": { "TCP": { "443": { "HTTPS": true } } } } }).to_string();
        assert_eq!(plan_port(&s, HOST, 7423), Some(PortPlan::Free(8443)));
    }

    #[test]
    fn funnel_is_never_joined_and_is_reported_on_our_own_port() {
        // Funnel on a port we would take: a page there would be public.
        let s = json!({ "AllowFunnel": { format!("{HOST}:443"): true } }).to_string();
        assert_eq!(plan_port(&s, HOST, 7423), Some(PortPlan::Free(8443)));
        // Funnel switched on for the port that points at us.
        let mut v: Value = serde_json::from_str(&serving(&[(443, "http://127.0.0.1:7423")])).unwrap();
        v["AllowFunnel"] = json!({ format!("{HOST}:443"): true });
        assert_eq!(plan_port(&v.to_string(), HOST, 7423), Some(PortPlan::Public(443)));
    }

    #[test]
    fn an_answer_that_cannot_be_read_changes_nothing() {
        assert_eq!(plan_port("No serve config", HOST, 7423), None);
        assert_eq!(plan_port("[1, 2]", HOST, 7423), None);
    }

    #[test]
    fn the_address_leaves_the_usual_port_out() {
        assert_eq!(url_for(HOST, 443), "https://mac.tail1234.ts.net/");
        assert_eq!(url_for(HOST, 8443), "https://mac.tail1234.ts.net:8443/");
    }

    #[test]
    fn a_supervisor_reads_the_state_as_json() {
        assert_eq!(State::Off.to_json(), json!({ "state": "off" }));
        assert_eq!(State::Starting.to_json(), json!({ "state": "starting" }));
        assert_eq!(
            State::Ready { url: "https://mac.tail1234.ts.net/".into() }.to_json(),
            json!({ "state": "ready", "url": "https://mac.tail1234.ts.net/" })
        );
        let e = State::Error { error: "no".into(), hint: "do this".into() }.to_json();
        assert_eq!(e, json!({ "state": "error", "error": "no", "hint": "do this" }));
        // Playdown before this feature passes on every line that has "urls" in it as an address list.
        for s in [State::Off, State::Starting, State::Ready { url: "https://x/".into() }, not_running()] {
            assert!(!s.to_json().to_string().contains("\"urls\""));
        }
    }

    #[test]
    fn the_event_line_names_itself_and_keeps_the_state() {
        let ready = State::Ready { url: "https://mac.tail1234.ts.net/".into() };
        assert_eq!(
            ready.to_event(),
            json!({ "event": "https", "state": "ready", "url": "https://mac.tail1234.ts.net/" })
        );
        assert_eq!(State::Starting.to_event(), json!({ "event": "https", "state": "starting" }));
        assert!(!not_running().to_event().to_string().contains("\"urls\""));
    }

    #[test]
    fn only_a_tailscale_that_is_not_up_is_worth_waiting_for() {
        assert!(not_running().tailscale_down());
        for other in [not_installed(), no_certificates(), ports_busy(), State::Off, State::Starting] {
            assert!(!other.tailscale_down(), "{other:?}");
        }
    }

    #[test]
    fn a_long_complaint_is_cut_to_its_end() {
        let long = "x".repeat(1000) + "the last words";
        let cut = tail(&long);
        assert_eq!(cut.chars().count(), 400);
        assert!(cut.ends_with("the last words"));
        assert_eq!(tail("  short \n"), "short");
        // Cutting counts characters, so it cannot land inside one.
        assert_eq!(tail(&"é".repeat(500)).chars().count(), 400);
    }

    #[tokio::test]
    async fn a_command_that_hangs_is_stopped_at_the_limit() {
        let started = std::time::Instant::now();
        let r = run(Path::new("/bin/sleep"), &["30"], Duration::from_millis(200)).await;
        assert!(r.unwrap_err().contains("did not finish"));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn a_command_stopped_at_the_limit_still_says_what_it_printed() {
        // What Tailscale does when a feature is off: print the link, then wait.
        let script = "echo To enable, visit: https://example.test/f; exec sleep 30";
        let r = run(Path::new("/bin/sh"), &["-c", script], Duration::from_millis(300)).await;
        let said = r.unwrap_err();
        assert!(said.contains("did not finish"), "{said}");
        assert!(said.contains("https://example.test/f"), "{said}");
    }

    #[tokio::test]
    async fn the_app_binary_is_told_to_act_as_the_command() {
        // Whatever environment we were started with.
        let said = run(Path::new("/bin/sh"), &["-c", "echo be_cli=$TAILSCALE_BE_CLI"], QUICK).await;
        assert_eq!(said, Ok("be_cli=1\n".to_string()));
    }

    #[tokio::test]
    async fn a_running_command_can_be_stopped_from_outside_and_is_unlisted_after() {
        // A sleep nobody else here uses, so its process can be told apart.
        let job = tokio::spawn(run(Path::new("/bin/sleep"), &["31.7"], Duration::from_secs(20)));
        let mine = |pid: &u32| {
            let ps = std::process::Command::new("ps").args(["-o", "command=", "-p", &pid.to_string()]).output();
            ps.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("31.7"))
        };
        let mut pid = None;
        for _ in 0..100 {
            pid = RUNNING.lock().unwrap().clone().iter().find(|p| mine(p)).copied();
            if pid.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let pid = pid.expect("the running command is listed");
        // What stop_running does, for this one only: other tests run commands too.
        kill_all(&[pid]);
        let ended = tokio::time::timeout(Duration::from_secs(5), job).await.expect("it ended at once");
        assert!(ended.unwrap().is_err());
        assert!(!RUNNING.lock().unwrap().contains(&pid));
    }

    #[tokio::test]
    async fn a_command_gives_its_output_or_its_complaint() {
        assert_eq!(run(Path::new("/bin/echo"), &["hello"], QUICK).await, Ok("hello\n".to_string()));
        let e = run(Path::new("/bin/sh"), &["-c", "echo nope >&2; exit 3"], QUICK).await;
        assert_eq!(e, Err("nope".to_string()));
        assert!(run(Path::new("/no/such/tailscale"), &[], QUICK).await.is_err());
    }
}
