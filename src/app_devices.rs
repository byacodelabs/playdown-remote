//! Paired devices: a phone or tablet that was approved on the computer gets a
//! long-lived token of its own. Only the SHA-256 of the token is kept here
//! (`~/.playdown/app-devices.json`, mode 0600), so a copy of the file cannot be
//! used to connect. Revoking a device deletes its entry.

use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Access {
    Full,
    View,
}

impl Access {
    pub fn as_str(self) -> &'static str {
        match self {
            Access::Full => "full",
            Access::View => "view",
        }
    }
    pub fn parse(s: &str) -> Option<Access> {
        match s {
            "full" => Some(Access::Full),
            "view" => Some(Access::View),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub platform: String,
    pub access: Access,
    /// SHA-256 of the device token, hex.
    pub token_hash: String,
    /// Unix seconds.
    pub created: u64,
    pub last_seen: u64,
    /// How it paired: "tailscale" | "lan".
    pub via: String,
}

/// What a connection that presented a device token is allowed to do.
#[derive(Clone, Debug)]
pub struct Grant {
    pub id: String,
    pub access: Access,
}

pub struct Devices {
    path: Option<PathBuf>,
    list: Mutex<Vec<Device>>,
    /// Connections open right now, per device id.
    online: Mutex<HashMap<String, u32>>,
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn hash_token(token: &str) -> String {
    hex(&Sha256::digest(token.as_bytes()))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// 256 random bits, hex.
pub fn new_token() -> String {
    use rand::RngCore;
    let mut b = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut b);
    hex(&b)
}

pub fn new_id() -> String {
    use rand::RngCore;
    let mut b = [0u8; 6];
    rand::thread_rng().fill_bytes(&mut b);
    hex(&b)
}

/// Equal-length comparison without an early exit.
fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// A name from a device is shown in a dialog on the computer: keep it short and
/// free of control characters.
pub fn clean_name(s: &str) -> String {
    let t: String = s.chars().filter(|c| !c.is_control()).take(48).collect();
    let t = t.trim();
    if t.is_empty() { "Unnamed device".into() } else { t.to_string() }
}

impl Devices {
    /// `path = None` keeps everything in memory (tests).
    pub fn load(path: Option<PathBuf>) -> Devices {
        let list = path.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).map(|t| parse(&t)).unwrap_or_default();
        Devices { path, list: Mutex::new(list), online: Mutex::new(HashMap::new()) }
    }

    fn save(&self, list: &[Device]) {
        let Some(path) = &self.path else { return };
        let json = serde_json::json!({ "version": 1, "devices": list.iter().map(to_stored).collect::<Vec<_>>() });
        let tmp = path.with_extension("json.tmp");
        // Create 0600 from the start: the file must never be readable by others,
        // not even for a moment.
        let written = (|| -> std::io::Result<()> {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
            f.write_all(serde_json::to_string_pretty(&json).unwrap_or_default().as_bytes())?;
            f.sync_all()?;
            std::fs::rename(&tmp, path)
        })();
        if let Err(e) = written {
            eprintln!("[devices] could not save {}: {e}", path.display());
        }
    }

    pub fn add(&self, name: &str, platform: &str, access: Access, via: &str) -> (Device, String) {
        let token = new_token();
        let d = Device {
            id: new_id(),
            name: clean_name(name),
            platform: platform.chars().filter(|c| c.is_ascii_alphanumeric() || *c == ' ').take(16).collect(),
            access,
            token_hash: hash_token(&token),
            created: now(),
            last_seen: now(),
            via: via.to_string(),
        };
        let mut l = self.list.lock().unwrap();
        l.push(d.clone());
        self.save(&l);
        (d, token)
    }

    /// Who does this token belong to, if anyone?
    pub fn find(&self, token: &str) -> Option<Grant> {
        if token.is_empty() || token.len() > 128 {
            return None;
        }
        let h = hash_token(token);
        self.list.lock().unwrap().iter().find(|d| same(&d.token_hash, &h)).map(|d| Grant { id: d.id.clone(), access: d.access })
    }

    pub fn exists(&self, id: &str) -> bool {
        self.list.lock().unwrap().iter().any(|d| d.id == id)
    }

    pub fn revoke(&self, id: &str) -> bool {
        let mut l = self.list.lock().unwrap();
        let before = l.len();
        l.retain(|d| d.id != id);
        let gone = l.len() != before;
        if gone {
            self.save(&l);
        }
        gone
    }

    pub fn rename(&self, id: &str, name: &str) -> bool {
        let mut l = self.list.lock().unwrap();
        let Some(d) = l.iter_mut().find(|d| d.id == id) else { return false };
        d.name = clean_name(name);
        self.save(&l);
        true
    }

    /// A device connected (`+1`) or left (`-1`). Remembers when it was last seen.
    pub fn presence(&self, id: &str, joined: bool) {
        {
            let mut o = self.online.lock().unwrap();
            let n = o.entry(id.to_string()).or_insert(0);
            if joined {
                *n += 1;
            } else {
                *n = n.saturating_sub(1);
            }
            if *n == 0 {
                o.remove(id);
            }
        }
        let mut l = self.list.lock().unwrap();
        if let Some(d) = l.iter_mut().find(|d| d.id == id) {
            d.last_seen = now();
            self.save(&l);
        }
    }

    /// For Playdown's Settings: never includes the token or its hash.
    pub fn to_json(&self) -> serde_json::Value {
        let online = self.online.lock().unwrap();
        let l = self.list.lock().unwrap();
        l.iter()
            .map(|d| {
                serde_json::json!({
                    "id": d.id, "name": d.name, "platform": d.platform, "access": d.access.as_str(),
                    "created": d.created, "last_seen": d.last_seen, "via": d.via,
                    "online": online.contains_key(&d.id),
                })
            })
            .collect()
    }
}

fn to_stored(d: &Device) -> serde_json::Value {
    serde_json::json!({
        "id": d.id, "name": d.name, "platform": d.platform, "access": d.access.as_str(),
        "token_hash": d.token_hash, "created": d.created, "last_seen": d.last_seen, "via": d.via,
    })
}

fn parse(text: &str) -> Vec<Device> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else { return vec![] };
    v["devices"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|d| {
                    Some(Device {
                        id: d["id"].as_str()?.to_string(),
                        name: d["name"].as_str()?.to_string(),
                        platform: d["platform"].as_str().unwrap_or("").to_string(),
                        access: Access::parse(d["access"].as_str()?)?,
                        token_hash: d["token_hash"].as_str()?.to_string(),
                        created: d["created"].as_u64().unwrap_or(0),
                        last_seen: d["last_seen"].as_u64().unwrap_or(0),
                        via: d["via"].as_str().unwrap_or("").to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pdr-dev-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d.join("app-devices.json")
    }

    #[test]
    fn a_token_finds_its_device_and_nothing_else() {
        let s = Devices::load(None);
        let (d, token) = s.add("Pixel Tablet", "android", Access::Full, "lan");
        let g = s.find(&token).expect("found");
        assert_eq!((g.id.as_str(), g.access), (d.id.as_str(), Access::Full));
        assert!(s.find("").is_none());
        assert!(s.find(&new_token()).is_none());
        assert!(s.find(&"a".repeat(500)).is_none());
        // The hash, not the token, is what is kept.
        assert_ne!(d.token_hash, token);
        assert_eq!(d.token_hash, hash_token(&token));
    }

    #[test]
    fn revoking_removes_the_device() {
        let s = Devices::load(None);
        let (d, token) = s.add("Phone", "android", Access::View, "tailscale");
        assert!(s.revoke(&d.id));
        assert!(s.find(&token).is_none());
        assert!(!s.revoke(&d.id), "already gone");
    }

    #[test]
    fn the_file_is_private_survives_a_restart_and_holds_no_token() {
        let p = tmp("file");
        let s = Devices::load(Some(p.clone()));
        let (d, token) = s.add("Pixel Tablet", "android", Access::View, "lan");
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(!text.contains(&token), "the token itself must never be written");
        assert!(text.contains(&d.token_hash));
        let again = Devices::load(Some(p.clone()));
        assert_eq!(again.find(&token).map(|g| g.access), Some(Access::View));
        let json = again.to_json().to_string();
        assert!(!json.contains(&d.token_hash) && !json.contains("token"), "the Settings list never carries the hash");
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn presence_counts_connections_and_names_are_cleaned() {
        let s = Devices::load(None);
        let (d, _) = s.add("  Tab\u{7}let\n ", "android; rm", Access::Full, "lan");
        assert_eq!(d.name, "Tablet");
        assert_eq!(d.platform, "android rm");
        assert_eq!(clean_name("\u{0}\u{1}"), "Unnamed device");
        s.presence(&d.id, true);
        s.presence(&d.id, true);
        assert_eq!(s.to_json()[0]["online"], true);
        s.presence(&d.id, false);
        assert_eq!(s.to_json()[0]["online"], true, "still one connection");
        s.presence(&d.id, false);
        assert_eq!(s.to_json()[0]["online"], false);
        assert!(s.rename(&d.id, "Work iPad"));
        assert_eq!(s.to_json()[0]["name"], "Work iPad");
    }
}
