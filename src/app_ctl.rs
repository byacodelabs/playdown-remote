//! Pairing and device management: the glue between Playdown's Settings (which
//! speaks over the bridge socket), the pairing window, the device store and the
//! two HTTP endpoints a new device uses (`GET /info`, `POST /pair`).
//!
//! Direction note: on this capability the usual bridge roles are swapped for the
//! lines that carry a person's decisions. Playdown sends `ev` lines
//! (`pair_open`, `pair_cancel`, `pair_decision`, `device_revoke`,
//! `device_rename`, `devices_get`); we answer with `op` lines (`pair_code`,
//! `pair_request`, `pair_end`, `devices`). See BRIDGE_PROTOCOL.md.

use crate::bridge::Hub;
use crate::app_devices::{Access, Devices};
use crate::app_pairing::{self, Decision, Pairing};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::broadcast;

pub struct Ctl {
    pub devices: Devices,
    pub pairing: Pairing,
    pub hub: Arc<Hub>,
    pub port: u16,
    /// Device ids removed from the store: their open connections must close.
    pub revoke: broadcast::Sender<String>,
    pub name: String,
}

/// Lines from Playdown that are for us, never for the phones.
pub fn is_ctl_event(line: &str) -> bool {
    ["pair_open", "pair_cancel", "pair_decision", "device_revoke", "device_rename", "devices_get"]
        .iter()
        .any(|e| line.contains(&format!("\"ev\":\"{e}\"")))
}

pub fn computer_name() -> String {
    std::env::var("PLAYDOWN_NAME")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            std::process::Command::new("hostname")
                .output()
                .ok()
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .map(|s| s.trim().trim_end_matches(".local").to_string())
        })
        .filter(|s| !s.is_empty())
        .map(|s| crate::app_devices::clean_name(&s))
        .unwrap_or_else(|| "Computer".into())
}

fn pct(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The deep link a QR carries. Tailscale addresses first: they work anywhere
/// and are encrypted.
pub fn payload(code: &str, addrs: &[(String, String)], name: &str) -> String {
    let mut s = format!("playdown://pair?c={}", pct(&app_pairing::display(code)));
    for (a, _) in addrs {
        s.push_str(&format!("&a={}", pct(a)));
    }
    s.push_str(&format!("&n={}", pct(name)));
    s
}

fn qr_svg(text: &str) -> Option<String> {
    qrcode::QrCode::new(text.as_bytes()).ok().map(|c| {
        c.render::<qrcode::render::svg::Color>().min_dimensions(220, 220).quiet_zone(true).build()
    })
}

/// Where `ip` came from: Tailscale's range is 100.64.0.0/10.
pub fn via_of(ip: std::net::IpAddr) -> &'static str {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let o = v4.octets();
            if o[0] == 100 && (64..128).contains(&o[1]) { "tailscale" } else { "lan" }
        }
        _ => "lan",
    }
}

impl Ctl {
    pub fn new(devices: Devices, hub: Arc<Hub>, port: u16) -> Arc<Ctl> {
        Arc::new(Ctl {
            devices,
            pairing: Pairing::default(),
            hub,
            port,
            revoke: broadcast::channel(16).0,
            name: computer_name(),
        })
    }

    fn send(&self, v: Value) {
        let _ = self.hub.to_bridge.try_send(v.to_string());
    }

    /// Tell Playdown the paired devices (on connect and whenever they change).
    pub fn announce_devices(&self) {
        self.send(json!({ "op": "devices", "devices": self.devices.to_json() }));
    }

    fn pair_end(&self, reason: &str) {
        self.send(json!({ "op": "pair_end", "reason": reason }));
    }

    /// Playdown asked for a code.
    pub fn open_pairing(self: &Arc<Self>) {
        let (code, gen, ttl) = self.pairing.open();
        let addrs = crate::host_addrs(self.port);
        let link = payload(&code, &addrs, &self.name);
        self.send(json!({
            "op": "pair_code",
            "code": app_pairing::display(&code),
            "ttl": ttl.as_secs(),
            "name": self.name,
            "addrs": addrs.iter().map(|(a, k)| json!({ "addr": a, "kind": k })).collect::<Vec<_>>(),
            "payload": link,
            "qr_svg": qr_svg(&link),
        }));
        let me = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(ttl).await;
            if me.pairing.expired_at(gen, Instant::now()) && me.pairing.close(gen) {
                me.pair_end("expired");
            }
        });
    }

    /// One line from Playdown for us (already known to be `is_ctl_event`).
    pub fn handle(self: &Arc<Self>, line: &str) {
        let Ok(v) = serde_json::from_str::<Value>(line) else { return };
        match v["ev"].as_str().unwrap_or("") {
            "pair_open" => self.open_pairing(),
            "pair_cancel" => {
                if self.pairing.cancel() {
                    self.pair_end("cancelled");
                }
            }
            "pair_decision" => {
                let access = v["access"].as_str().and_then(Access::parse).unwrap_or(Access::View);
                if let Some(pid) = v["pid"].as_u64() {
                    self.pairing.decide(pid, Decision { approve: v["approve"].as_bool() == Some(true), access });
                }
            }
            "device_revoke" => {
                if let Some(id) = v["id"].as_str() {
                    if self.devices.revoke(id) {
                        let _ = self.revoke.send(id.to_string());
                        self.announce_devices();
                    }
                }
            }
            "device_rename" => {
                if let (Some(id), Some(name)) = (v["id"].as_str(), v["name"].as_str()) {
                    if self.devices.rename(id, name) {
                        self.announce_devices();
                    }
                }
            }
            "devices_get" => self.announce_devices(),
            _ => {}
        }
    }

    /// `GET /info`: enough for an app to check versions before sending a code.
    pub fn info(&self) -> Value {
        json!({
            "name": self.name,
            "proto": crate::web::PROTO,
            "version": env!("CARGO_PKG_VERSION"),
            "pairing": self.pairing.is_open(),
        })
    }

    /// `POST /pair`. Returns the HTTP status and body. Waits (up to two
    /// minutes) for the person on the computer to answer.
    pub async fn pair(self: &Arc<Self>, body: &Value, from: std::net::IpAddr) -> (u16, Value) {
        let text = |k: &str, max: usize| body[k].as_str().filter(|s| s.len() <= max).map(str::to_string);
        let (Some(code), Some(nonce)) = (text("code", 32), text("nonce", 64)) else {
            return (400, json!({ "error": "bad_request" }));
        };
        let device_name = crate::app_devices::clean_name(&text("deviceName", 200).unwrap_or_default());
        let platform = text("platform", 32).unwrap_or_default();

        let Ok(ticket) = self.pairing.attempt(&code) else {
            // Wrong, expired, used, blocked, or no window: one answer for all.
            return (403, json!({ "error": "invalid_or_expired" }));
        };
        let gen = ticket.gen;
        let via = via_of(from);
        let confirm = app_pairing::confirm_code(&code, &nonce);
        self.send(json!({
            "op": "pair_request", "pid": ticket.pid, "deviceName": device_name, "platform": platform,
            "via": via, "encrypted": via == "tailscale", "confirm": confirm,
        }));

        // If the device gives up while waiting, the window must not stay open
        // with a dialog nobody can finish.
        struct Waiting(Arc<Ctl>, u64, bool);
        impl Drop for Waiting {
            fn drop(&mut self) {
                if self.2 && self.0.pairing.close(self.1) {
                    self.0.pair_end("device_left");
                }
            }
        }
        let mut waiting = Waiting(self.clone(), gen, true);

        let outcome = tokio::time::timeout(app_pairing::DECISION_WAIT, ticket.rx).await;
        waiting.2 = false;
        self.pairing.close(gen);
        match outcome {
            Ok(Ok(d)) if d.approve => {
                let (dev, token) = self.devices.add(&device_name, &platform, d.access, via);
                self.pair_end("approved");
                self.announce_devices();
                (200, json!({ "token": token, "access": d.access.as_str(), "deviceId": dev.id, "computerName": self.name }))
            }
            Ok(Ok(_)) => {
                self.pair_end("denied");
                (403, json!({ "error": "declined" }))
            }
            Ok(Err(_)) => (410, json!({ "error": "cancelled" })),
            Err(_) => {
                self.pair_end("timeout");
                (408, json!({ "error": "timeout" }))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_qr_payload_lists_tailscale_first_and_escapes_the_name() {
        let addrs = vec![("100.88.14.7:7423".to_string(), "tailscale".to_string()), ("192.168.1.20:7423".into(), "lan".into())];
        assert_eq!(
            payload("K7Q29XMF", &addrs, "Aditya's Mac"),
            "playdown://pair?c=K7Q2-9XMF&a=100.88.14.7%3A7423&a=192.168.1.20%3A7423&n=Aditya%27s%20Mac"
        );
    }

    #[test]
    fn addresses_are_told_apart_by_range() {
        let ip = |s: &str| s.parse::<std::net::IpAddr>().unwrap();
        assert_eq!(via_of(ip("100.88.14.7")), "tailscale");
        assert_eq!(via_of(ip("100.127.0.1")), "tailscale");
        assert_eq!(via_of(ip("100.128.0.1")), "lan", "outside 100.64.0.0/10");
        assert_eq!(via_of(ip("192.168.1.20")), "lan");
        assert_eq!(via_of(ip("::1")), "lan");
    }

    #[test]
    fn only_the_control_lines_are_kept_from_the_phones() {
        assert!(is_ctl_event(r#"{"ev":"pair_decision","pid":1,"approve":true}"#));
        assert!(is_ctl_event(r#"{"ev":"device_revoke","id":"ab"}"#));
        assert!(!is_ctl_event(r#"{"ev":"sessions","sessions":[]}"#));
        assert!(!is_ctl_event(r#"{"ev":"output","id":"pair_open"}"#));
    }
}
