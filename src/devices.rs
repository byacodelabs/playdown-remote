//! Paired devices: a phone that may come back without a link.
//!
//! Each device holds a secret in a cookie. This side keeps only the SHA-256 of
//! it, so the file is of no use to someone who gets a copy (a backup, synced
//! dotfiles). Removing a device takes effect at once: its open connections
//! are told to close.

use base64::Engine;
use rand::RngCore;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;
use tokio::sync::{broadcast, Notify};

pub const MAX_DEVICES: usize = 12;
/// A device that has not come back for this long is forgotten.
const FORGET_AFTER: u64 = 400 * 24 * 3600;
/// `seen` goes to the file at most this often per device.
const SEEN_SAVE_EVERY: u64 = 600;
/// A write that failed is tried again this often.
const RETRY_SAVE_EVERY: u64 = 30;
const NAME_MAX: usize = 40;

pub fn now() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// How a device gets in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The page, in a browser or on the home screen: a cookie that the
    /// browser sends, on the HTTPS address only.
    Browser,
    /// An app: a token it keeps and sends itself, on any address.
    App,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Browser => "browser",
            Kind::App => "app",
        }
    }
}

/// What a device may do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Full,
    /// Look, but change nothing: no typing, no answers, no new sessions.
    View,
}

impl Access {
    pub fn as_str(self) -> &'static str {
        match self {
            Access::Full => "full",
            Access::View => "view",
        }
    }

    /// As someone chose it. Anything that is not plainly "full" is the lesser.
    pub fn chosen(word: &str) -> Access {
        if word == "full" {
            Access::Full
        } else {
            Access::View
        }
    }
}

const PLATFORM_MAX: usize = 32;

/// What a device says it runs on ("Android 14"), as it is stored and shown.
pub fn clean_platform(raw: &str) -> String {
    let plain: String = raw.chars().filter(|c| !c.is_control()).collect();
    plain.trim().chars().take(PLATFORM_MAX).collect::<String>().trim_end().to_string()
}

/// How a connection reached us, as it is stored and shown.
fn clean_via(raw: &str) -> &'static str {
    match raw {
        "https" => "https",
        "tailscale" => "tailscale",
        "lan" => "lan",
        _ => "",
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Device {
    id: String,
    name: String,
    /// SHA-256 of the secret, hex.
    key: String,
    created: u64,
    seen: u64,
    kind: Kind,
    access: Access,
    platform: String,
    /// How it last came in: "https" | "tailscale" | "lan", or "" (not yet).
    via: &'static str,
}

/// What others may know about a device: everything but its key.
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    pub created: u64,
    pub seen: u64,
    pub online: bool,
    pub kind: Kind,
    pub access: Access,
    pub platform: String,
    pub via: &'static str,
}

impl DeviceInfo {
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "created": self.created,
            "seen": self.seen,
            "online": self.online,
            "kind": self.kind.as_str(),
            "access": self.access.as_str(),
            "platform": self.platform,
            "via": self.via,
        })
    }
}

/// Where a device stands (`Devices::standing`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Standing {
    /// Still paired, and allowed this much.
    Paired(Access),
    /// Removed on the computer (or from the file by another companion).
    Removed,
    /// It removed itself.
    Unpaired,
}

/// The list is full: one has to be removed first.
#[derive(Debug, PartialEq)]
pub struct Full;

/// The file as it was when we last read or wrote it.
type Stamp = (SystemTime, u64);

struct Inner {
    list: Vec<Device>,
    /// Open connections per device id.
    live: HashMap<String, u32>,
    /// `seen` as the file has it.
    saved_seen: HashMap<String, u64>,
    stamp: Option<Stamp>,
    /// Removed in this run. They stay out until a restart, whatever the file
    /// says: a removal that could not be saved has to hold all the same.
    revoked: HashSet<String>,
    /// Of those, the ones that removed themselves (an app's "Forget"), so
    /// their other connections are told why they close.
    unpaired: HashSet<String>,
    /// The file that is there now is not ours to read: a later version wrote
    /// it, or it is damaged. It appeared while we run, so something else is
    /// using it, and it is never written over.
    foreign: bool,
    /// Why the list in memory is not in the file, when it is not.
    unsaved: Option<String>,
    /// When a write that failed is tried again.
    retry_at: u64,
}

pub struct Devices {
    path: PathBuf,
    inner: Mutex<Inner>,
    removed: broadcast::Sender<String>,
    changed: Notify,
}

/// A device's open connection. Dropping it says the connection is gone.
pub struct Online {
    devices: Arc<Devices>,
    id: String,
}

impl Drop for Online {
    fn drop(&mut self) {
        self.devices.left(&self.id);
    }
}

fn sha256_hex(data: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, data).as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A name as it is stored and shown: one line, no control characters, short.
pub fn clean_name(raw: &str) -> String {
    let plain: String = raw.chars().filter(|c| !c.is_control()).collect();
    let short: String = plain.trim().chars().take(NAME_MAX).collect();
    let short = short.trim_end();
    if short.is_empty() {
        "Device".to_string()
    } else {
        short.to_string()
    }
}

/// The devices in a file's text. `None` when the text is not ours to read: a
/// broken file, or one written by a later version.
fn parse(text: &str, now: u64) -> Option<Vec<Device>> {
    let v: Value = serde_json::from_str(text).ok()?;
    if v["v"].as_u64() != Some(1) {
        return None;
    }
    let mut list: Vec<Device> = Vec::new();
    for d in v["devices"].as_array()? {
        let (Some(id), Some(key)) = (d["id"].as_str(), d["key"].as_str()) else { continue };
        if !is_hex(id, 16) || !is_hex(key, 64) || list.iter().any(|known| known.id == id) {
            continue;
        }
        let seen = d["seen"].as_u64().unwrap_or(0);
        if now.saturating_sub(seen) > FORGET_AFTER {
            continue;
        }
        list.push(Device {
            id: id.to_string(),
            name: clean_name(d["name"].as_str().unwrap_or("")),
            key: key.to_string(),
            created: d["created"].as_u64().unwrap_or(seen),
            seen,
            kind: if d["kind"].as_str() == Some("app") { Kind::App } else { Kind::Browser },
            // Not there at all: a browser device from before access was kept
            // per device, and those could do everything. A word we do not
            // know is never read as "full".
            access: d["access"].as_str().map_or(Access::Full, Access::chosen),
            platform: clean_platform(d["platform"].as_str().unwrap_or("")),
            via: clean_via(d["via"].as_str().unwrap_or("")),
        });
        if list.len() == MAX_DEVICES {
            break;
        }
    }
    Some(list)
}

fn render(list: &[Device]) -> String {
    let devices: Vec<Value> = list
        .iter()
        .map(|d| {
            json!({
                "id": d.id,
                "name": d.name,
                "key": d.key,
                "created": d.created,
                "seen": d.seen,
                "kind": d.kind.as_str(),
                "access": d.access.as_str(),
                "platform": d.platform,
                "via": d.via,
            })
        })
        .collect();
    let mut text = serde_json::to_string_pretty(&json!({ "v": 1, "devices": devices })).unwrap_or_default();
    text.push('\n');
    text
}

/// What is at the file's place.
enum OnDisk {
    Nothing,
    /// A list of this version, and the text it was read from.
    Ours(Vec<Device>, String),
    /// Something we cannot read: damaged, not text, no permission, or written
    /// by a later version.
    NotOurs,
}

fn read_file(path: &Path) -> OnDisk {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return OnDisk::Nothing,
        Err(_) => return OnDisk::NotOurs,
    };
    let Ok(text) = String::from_utf8(bytes) else { return OnDisk::NotOurs };
    match parse(&text, now()) {
        Some(list) => OnDisk::Ours(list, text),
        None => OnDisk::NotOurs,
    }
}

fn stamp_of(path: &Path) -> Option<Stamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// Write the whole file through a private temporary file and a rename: a
/// reader sees the old list or the new one, never half of one.
pub(crate) fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let dir = path.parent().unwrap_or(Path::new("."));
    if !dir.exists() {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("devices");
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let written = (|| {
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

impl Devices {
    /// Read the list at `path`. No file is an empty list. A file that cannot
    /// be read (damaged, not text, or from a later version) is put aside, not
    /// written over.
    pub fn load(path: PathBuf) -> Arc<Devices> {
        let mut list = Vec::new();
        let mut rewrite = false;
        match read_file(&path) {
            OnDisk::Nothing => {}
            OnDisk::Ours(found, text) => {
                // Forgotten or broken entries leave the file as well.
                rewrite = render(&found) != text;
                list = found;
            }
            OnDisk::NotOurs => {
                let aside = path.with_extension("json.unreadable");
                let moved = std::fs::rename(&path, &aside).is_ok();
                let _ = writeln!(
                    std::io::stderr(),
                    "[devices] {} could not be read; {} {}",
                    path.display(),
                    if moved { "it was moved to" } else { "it could not be moved to" },
                    aside.display()
                );
            }
        }
        let saved_seen = list.iter().map(|d| (d.id.clone(), d.seen)).collect();
        let devices = Arc::new(Devices {
            inner: Mutex::new(Inner {
                list,
                live: HashMap::new(),
                saved_seen,
                stamp: stamp_of(&path),
                revoked: HashSet::new(),
                unpaired: HashSet::new(),
                foreign: false,
                unsaved: None,
                retry_at: 0,
            }),
            path,
            removed: broadcast::channel(16).0,
            changed: Notify::new(),
        });
        if rewrite {
            devices.save(&mut devices.inner.lock().unwrap());
        }
        devices
    }

    /// Write the list to the file. `false`: it is not there, and `unsaved`
    /// says why. Whoever shows the list is woken when that changes.
    fn save(&self, inner: &mut Inner) -> bool {
        let result = if inner.foreign {
            Err(format!(
                "{} is not a file of this version (a later one wrote it, or it is damaged) and is left alone",
                self.path.display()
            ))
        } else {
            write_private(&self.path, &render(&inner.list))
                .map_err(|e| format!("could not write {}: {e}", self.path.display()))
        };
        let was_saved = inner.unsaved.is_none();
        match result {
            Ok(()) => {
                inner.saved_seen = inner.list.iter().map(|d| (d.id.clone(), d.seen)).collect();
                inner.stamp = stamp_of(&self.path);
                inner.unsaved = None;
            }
            Err(why) => {
                // Said once per reason, not on every try.
                if inner.unsaved.as_deref() != Some(why.as_str()) {
                    let _ = writeln!(std::io::stderr(), "[devices] {why}");
                }
                inner.unsaved = Some(why);
                inner.retry_at = now() + RETRY_SAVE_EVERY;
            }
        }
        if was_saved != inner.unsaved.is_none() {
            self.changed.notify_one();
        }
        inner.unsaved.is_none()
    }

    fn refresh(&self, inner: &mut Inner) {
        self.refresh_at(inner, now());
    }

    /// Take the file's list over when something else wrote it: a second
    /// companion on another port shares the file (and, in the browser, the
    /// cookie). What it removed is closed here too. And try a write that
    /// failed again, now and then.
    fn refresh_at(&self, inner: &mut Inner, at: u64) {
        let stamp = stamp_of(&self.path);
        if stamp != inner.stamp {
            inner.stamp = stamp;
            self.follow(inner);
        }
        if inner.unsaved.is_some() && !inner.foreign && at >= inner.retry_at {
            self.save(inner);
        }
    }

    /// The file changed under us.
    fn follow(&self, inner: &mut Inner) {
        let mut found = match read_file(&self.path) {
            OnDisk::Nothing => Vec::new(), // deleted: every device is forgotten
            OnDisk::Ours(found, _) => found,
            OnDisk::NotOurs => {
                // Keep what we have, and leave the file to whoever wrote it.
                if !inner.foreign {
                    let _ = writeln!(
                        std::io::stderr(),
                        "[devices] {} changed into something this version cannot read; it is left alone",
                        self.path.display()
                    );
                }
                inner.foreign = true;
                return;
            }
        };
        inner.foreign = false;
        // What was removed here stays out, also when the file still has it:
        // then our removal never reached the file, and it is written again.
        let listed = found.len();
        found.retain(|d| !inner.revoked.contains(&d.id));
        let file_is_behind = found.len() != listed;
        for gone in inner.list.iter().filter(|d| !found.iter().any(|f| f.id == d.id)) {
            let _ = self.removed.send(gone.id.clone());
        }
        inner.saved_seen = found.iter().map(|d| (d.id.clone(), d.seen)).collect();
        inner.list = found;
        if file_is_behind {
            self.save(inner);
        } else {
            // The list in memory is the file's again.
            inner.unsaved = None;
        }
        self.changed.notify_one();
    }

    fn info(inner: &Inner, d: &Device) -> DeviceInfo {
        DeviceInfo {
            id: d.id.clone(),
            name: d.name.clone(),
            created: d.created,
            seen: d.seen,
            online: inner.live.get(&d.id).copied().unwrap_or(0) > 0,
            kind: d.kind,
            access: d.access,
            platform: d.platform.clone(),
            via: d.via,
        }
    }

    /// Pair a new browser device. Returns it and the value for its cookie,
    /// which holds the secret: it is given out here once and never stored.
    pub fn add(&self, name: &str) -> Result<(DeviceInfo, String), Full> {
        self.add_device(name, Kind::Browser, Access::Full, "")
    }

    /// Pair a new app. Returns it and its token, given out here once.
    pub fn add_app(&self, name: &str, platform: &str, access: Access) -> Result<(DeviceInfo, String), Full> {
        self.add_device(name, Kind::App, access, platform)
    }

    fn add_device(&self, name: &str, kind: Kind, access: Access, platform: &str) -> Result<(DeviceInfo, String), Full> {
        let mut inner = self.inner.lock().unwrap();
        self.refresh(&mut inner);
        if inner.list.len() >= MAX_DEVICES {
            return Err(Full);
        }
        let mut rng = rand::thread_rng();
        let (mut id_bytes, mut secret_bytes) = ([0u8; 8], [0u8; 32]);
        rng.fill_bytes(&mut id_bytes);
        rng.fill_bytes(&mut secret_bytes);
        let id: String = id_bytes.iter().map(|b| format!("{b:02x}")).collect();
        let secret = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(secret_bytes);
        let at = now();
        let device = Device {
            id: id.clone(),
            name: clean_name(name),
            key: sha256_hex(secret.as_bytes()),
            created: at,
            seen: at,
            kind,
            access,
            platform: clean_platform(platform),
            via: "",
        };
        let info = Self::info(&inner, &device);
        inner.list.push(device);
        self.save(&mut inner);
        self.changed.notify_one();
        Ok((info, format!("{id}.{secret}")))
    }

    /// The device a cookie value or a token belongs to, if its secret is the
    /// right one. Which of the two it may be is the caller's to check
    /// (`kind`): a browser device gets in by cookie only, an app by token only.
    pub fn verify(&self, cookie: &str) -> Option<DeviceInfo> {
        let (id, secret) = cookie.split_once('.')?;
        if !is_hex(id, 16) || secret.is_empty() || secret.len() > 128 {
            return None;
        }
        let given = sha256_hex(secret.as_bytes());
        let mut inner = self.inner.lock().unwrap();
        self.refresh(&mut inner);
        let device = inner.list.iter().find(|d| d.id == id)?;
        if !crate::web::same_secret(&given, &device.key) {
            return None;
        }
        Some(Self::info(&inner, device))
    }

    pub fn rename(&self, id: &str, name: &str) -> bool {
        let mut inner = self.inner.lock().unwrap();
        self.refresh(&mut inner);
        let Some(device) = inner.list.iter_mut().find(|d| d.id == id) else { return false };
        device.name = clean_name(name);
        self.save(&mut inner);
        self.changed.notify_one();
        true
    }

    /// Change what a device may do. Its connections close, and come back by
    /// themselves in the new mode. `false`: no such device.
    pub fn set_access(&self, id: &str, access: Access) -> bool {
        let mut inner = self.inner.lock().unwrap();
        self.refresh(&mut inner);
        let Some(device) = inner.list.iter_mut().find(|d| d.id == id) else { return false };
        if device.access != access {
            device.access = access;
            self.save(&mut inner);
            let _ = self.removed.send(id.to_string());
            self.changed.notify_one();
        }
        true
    }

    /// Remove a device: its cookie or token stops working and its connections close.
    pub fn revoke(&self, id: &str) -> Option<DeviceInfo> {
        self.remove(id, false)
    }

    /// The device removes itself (an app's "Forget"). The same as `revoke`,
    /// but its connections are told it was its own doing.
    pub fn unpair(&self, id: &str) -> Option<DeviceInfo> {
        self.remove(id, true)
    }

    fn remove(&self, id: &str, by_itself: bool) -> Option<DeviceInfo> {
        let mut inner = self.inner.lock().unwrap();
        self.refresh(&mut inner);
        let at = inner.list.iter().position(|d| d.id == id)?;
        let info = Self::info(&inner, &inner.list[at]);
        inner.list.remove(at);
        inner.revoked.insert(id.to_string());
        if by_itself {
            inner.unpaired.insert(id.to_string());
        }
        self.save(&mut inner);
        let _ = self.removed.send(id.to_string());
        self.changed.notify_one();
        Some(info)
    }

    /// Where a device stands now, for a connection of it that is closed:
    /// why it closes is said to the app first (`bye`).
    pub fn standing(&self, id: &str) -> Standing {
        let mut inner = self.inner.lock().unwrap();
        self.refresh(&mut inner);
        match inner.list.iter().find(|d| d.id == id) {
            Some(device) => Standing::Paired(device.access),
            None if inner.unpaired.contains(id) => Standing::Unpaired,
            None => Standing::Removed,
        }
    }

    /// Every device, oldest first.
    pub fn snapshot(&self) -> Vec<DeviceInfo> {
        let mut inner = self.inner.lock().unwrap();
        self.refresh(&mut inner);
        let mut all: Vec<DeviceInfo> = inner.list.iter().map(|d| Self::info(&inner, d)).collect();
        all.sort_by(|a, b| a.created.cmp(&b.created).then_with(|| a.id.cmp(&b.id)));
        all
    }

    /// Why the list is not in the file, when it is not: a full disk, a folder
    /// that cannot be written, a file of a later version. Until it is saved, a
    /// restart brings back the list as the file has it, so a device removed
    /// now would be let in again.
    pub fn unsaved(&self) -> Option<String> {
        self.inner.lock().unwrap().unsaved.clone()
    }

    /// Look at the file now. Called every few seconds: a device that another
    /// companion removed is cut without waiting for its next request, and a
    /// write that failed is tried again. Costs nothing while no device is
    /// connected and everything is saved.
    pub fn poll(&self) {
        self.poll_at(now());
    }

    fn poll_at(&self, at: u64) {
        let mut inner = self.inner.lock().unwrap();
        if inner.live.is_empty() && inner.unsaved.is_none() {
            return;
        }
        self.refresh_at(&mut inner, at);
    }

    /// Ids of devices whose connections have to close: removed, or allowed
    /// something else from now on. Subscribe before `connect`, so one in
    /// between is not missed.
    pub fn removals(&self) -> broadcast::Receiver<String> {
        self.removed.subscribe()
    }

    #[cfg(test)]
    pub fn contains(&self, id: &str) -> bool {
        self.inner.lock().unwrap().list.iter().any(|d| d.id == id)
    }

    /// Resolves when the list, or who is online, has changed.
    pub async fn changed(&self) {
        self.changed.notified().await;
    }

    /// A connection of this device opened. `None`: it was removed meanwhile.
    #[cfg(test)]
    pub fn connect(self: &Arc<Self>, id: &str) -> Option<Online> {
        self.connect_via(id, "")
    }

    /// The same, and how the connection reached us ("https" | "tailscale" | "lan").
    pub fn connect_via(self: &Arc<Self>, id: &str, via: &str) -> Option<Online> {
        let mut inner = self.inner.lock().unwrap();
        let device = inner.list.iter_mut().find(|d| d.id == id)?;
        if !clean_via(via).is_empty() {
            device.via = clean_via(via);
        }
        *inner.live.entry(id.to_string()).or_insert(0) += 1;
        self.touch(&mut inner, id);
        self.changed.notify_one();
        Some(Online { devices: self.clone(), id: id.to_string() })
    }

    fn left(&self, id: &str) {
        let mut inner = self.inner.lock().unwrap();
        match inner.live.get_mut(id) {
            Some(n) if *n > 1 => *n -= 1,
            _ => {
                inner.live.remove(id);
            }
        }
        self.touch(&mut inner, id);
        self.changed.notify_one();
    }

    /// The device was here just now. Written to the file only now and then:
    /// a phone that drops in and out must not make it a busy file.
    fn touch(&self, inner: &mut Inner, id: &str) {
        let at = now();
        let Some(device) = inner.list.iter_mut().find(|d| d.id == id) else { return };
        device.seen = at;
        let saved = inner.saved_seen.get(id).copied().unwrap_or(0);
        if at.saturating_sub(saved) >= SEEN_SAVE_EVERY {
            self.refresh(inner);
            // The refresh may have taken the file's older time over.
            if let Some(device) = inner.list.iter_mut().find(|d| d.id == id) {
                device.seen = at;
                self.save(inner);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A file path of its own in the system's temporary folder, removed again
    /// when the test ends. Nothing here goes near the real ~/.playdown.
    struct TempFile(PathBuf);
    impl TempFile {
        fn new() -> TempFile {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("playdown-remote-test-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            TempFile(dir.join("remote-devices.json"))
        }
    }
    impl Drop for TempFile {
        fn drop(&mut self) {
            if let Some(dir) = self.0.parent() {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }

    fn entry(id: &str, seen: u64) -> Value {
        json!({ "id": id, "name": "Phone", "key": "a".repeat(64), "created": 100, "seen": seen })
    }

    #[test]
    fn a_new_device_gets_in_with_its_cookie_and_only_with_it() {
        let file = TempFile::new();
        let devices = Devices::load(file.0.clone());
        let (info, cookie) = devices.add("iPhone").unwrap();
        assert_eq!(devices.verify(&cookie).map(|d| d.id), Some(info.id.clone()));

        let (id, secret) = cookie.split_once('.').unwrap();
        assert_eq!(id, info.id);
        assert!(is_hex(id, 16));
        assert_eq!(secret.len(), 43); // 32 bytes, base64url without padding
        let mut wrong_secret = secret.to_string();
        wrong_secret.replace_range(0..1, if secret.starts_with('A') { "B" } else { "A" });
        assert_eq!(devices.verify(&format!("{id}.{wrong_secret}")), None);
        assert_eq!(devices.verify(&format!("0000000000000000.{secret}")), None);
        assert_eq!(devices.verify(&format!("{id}{secret}")), None); // no dot
        assert_eq!(devices.verify(&format!("{id}.")), None);
        assert_eq!(devices.verify(""), None);
    }

    #[test]
    fn where_a_device_stands_says_why_its_connections_close() {
        let file = TempFile::new();
        let devices = Devices::load(file.0.clone());
        let (kept, _) = devices.add_app("Pixel 8", "Android 14", Access::Full).unwrap();
        let (removed, _) = devices.add_app("iPad", "iPadOS 18", Access::Full).unwrap();
        let (left, _) = devices.add_app("Tab S9", "Android 15", Access::Full).unwrap();
        assert_eq!(devices.standing(&kept.id), Standing::Paired(Access::Full));
        devices.set_access(&kept.id, Access::View);
        assert_eq!(devices.standing(&kept.id), Standing::Paired(Access::View));
        devices.revoke(&removed.id);
        assert_eq!(devices.standing(&removed.id), Standing::Removed);
        assert_eq!(devices.unpair(&left.id).map(|d| d.id), Some(left.id.clone()));
        assert_eq!(devices.standing(&left.id), Standing::Unpaired);
        assert_eq!(devices.unpair(&left.id), None);
        assert_eq!(devices.standing("0000000000000000"), Standing::Removed);
        // Both left the file.
        let reread = Devices::load(file.0.clone());
        assert_eq!(reread.snapshot().iter().map(|d| d.id.clone()).collect::<Vec<_>>(), [kept.id]);
    }

    #[test]
    fn the_file_holds_no_secret_and_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let file = TempFile::new();
        let devices = Devices::load(file.0.clone());
        let (_, cookie) = devices.add("iPhone").unwrap();
        let secret = cookie.split_once('.').unwrap().1;
        let text = std::fs::read_to_string(&file.0).unwrap();
        assert!(!text.contains(secret));
        assert!(text.contains(&sha256_hex(secret.as_bytes())));
        assert_eq!(std::fs::metadata(&file.0).unwrap().permissions().mode() & 0o777, 0o600);
        // The folder was made for us: private too, and no temporary file is left.
        let dir = file.0.parent().unwrap();
        assert_eq!(std::fs::metadata(dir).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(std::fs::read_dir(dir).unwrap().count(), 1);
    }

    #[test]
    fn a_saved_list_is_there_after_a_restart() {
        let file = TempFile::new();
        let (info, cookie) = Devices::load(file.0.clone()).add("iPad").unwrap();
        let again = Devices::load(file.0.clone());
        assert_eq!(again.verify(&cookie).map(|d| (d.id, d.name)), Some((info.id, "iPad".to_string())));
    }

    #[test]
    fn a_removed_device_is_out_at_once_and_its_connections_are_told() {
        let file = TempFile::new();
        let devices = Devices::load(file.0.clone());
        let (info, cookie) = devices.add("iPhone").unwrap();
        let mut removals = devices.removals();
        assert_eq!(devices.revoke(&info.id).map(|d| d.name), Some("iPhone".to_string()));
        assert_eq!(removals.try_recv().ok(), Some(info.id.clone()));
        assert_eq!(devices.verify(&cookie), None);
        assert!(devices.connect(&info.id).is_none());
        assert_eq!(devices.revoke(&info.id), None);
        assert_eq!(Devices::load(file.0.clone()).verify(&cookie), None);
    }

    #[test]
    fn the_list_stops_at_its_limit() {
        let file = TempFile::new();
        let devices = Devices::load(file.0.clone());
        for n in 0..MAX_DEVICES {
            devices.add(&format!("Device {n}")).unwrap();
        }
        assert_eq!(devices.add("One too many").err(), Some(Full));
        let first = devices.snapshot()[0].id.clone();
        devices.revoke(&first);
        assert!(devices.add("Fits again").is_ok());
    }

    #[test]
    fn a_device_shows_as_online_while_it_has_a_connection() {
        let file = TempFile::new();
        let devices = Devices::load(file.0.clone());
        let (info, _) = devices.add("iPhone").unwrap();
        assert!(!devices.snapshot()[0].online);
        let first = devices.connect(&info.id).unwrap();
        let second = devices.connect(&info.id).unwrap();
        assert!(devices.snapshot()[0].online);
        drop(first);
        assert!(devices.snapshot()[0].online);
        drop(second);
        assert!(!devices.snapshot()[0].online);
    }

    #[test]
    fn a_rename_is_kept_and_cleaned() {
        let file = TempFile::new();
        let devices = Devices::load(file.0.clone());
        let (info, _) = devices.add("iPhone").unwrap();
        assert!(devices.rename(&info.id, "  Work\tphone\n"));
        assert_eq!(Devices::load(file.0.clone()).snapshot()[0].name, "Workphone");
        assert!(!devices.rename("0000000000000000", "x"));
    }

    #[test]
    fn names_are_one_short_line() {
        assert_eq!(clean_name("  iPhone  "), "iPhone");
        assert_eq!(clean_name("a\u{0}b\nc\u{1b}[31m"), "abc[31m");
        assert_eq!(clean_name(""), "Device");
        assert_eq!(clean_name(" \n\t "), "Device");
        assert_eq!(clean_name(&"x".repeat(100)).chars().count(), 40);
        assert_eq!(clean_name(&"é".repeat(100)).chars().count(), 40);
        // Cutting must not leave a space at the end.
        assert_eq!(clean_name(&format!("{} tail", "x".repeat(39))), "x".repeat(39));
    }

    #[test]
    fn a_device_not_seen_for_400_days_is_forgotten() {
        let day = 24 * 3600;
        let now = 1_000 * day;
        let text = json!({ "v": 1, "devices": [
            entry("1111111111111111", now - 399 * day),
            entry("2222222222222222", now - 401 * day),
        ] })
        .to_string();
        let ids: Vec<String> = parse(&text, now).unwrap().into_iter().map(|d| d.id).collect();
        assert_eq!(ids, ["1111111111111111"]);
    }

    #[test]
    fn broken_entries_are_skipped_and_a_broken_file_is_not_read() {
        let text = json!({ "v": 1, "devices": [
            entry("1111111111111111", 50),
            entry("1111111111111111", 50),                    // twice
            entry("not-hex", 50),
            { "id": "3333333333333333", "name": "x", "key": "short", "created": 1, "seen": 50 },
            "nonsense",
        ] })
        .to_string();
        assert_eq!(parse(&text, 60).unwrap().len(), 1);
        assert!(parse("{ not json", 60).is_none());
        assert!(parse(r#"{"v":2,"devices":[]}"#, 60).is_none());
        assert!(parse(r#"{"v":1}"#, 60).is_none());
        // More than the limit (edited by hand): the first ones count.
        let many: Vec<Value> = (0..20).map(|n| entry(&format!("{n:016x}"), 50)).collect();
        assert_eq!(parse(&json!({ "v": 1, "devices": many }).to_string(), 60).unwrap().len(), MAX_DEVICES);
    }

    #[test]
    fn a_file_that_cannot_be_read_is_put_aside_not_written_over() {
        let file = TempFile::new();
        std::fs::create_dir_all(file.0.parent().unwrap()).unwrap();
        std::fs::write(&file.0, r#"{"v":2,"devices":[{"from":"a later version"}]}"#).unwrap();
        let devices = Devices::load(file.0.clone());
        assert!(devices.snapshot().is_empty());
        let aside = file.0.with_extension("json.unreadable");
        assert!(std::fs::read_to_string(&aside).unwrap().contains("a later version"));
        devices.add("iPhone").unwrap();
        assert!(std::fs::read_to_string(&aside).unwrap().contains("a later version"));
    }

    #[test]
    fn a_second_companion_on_the_same_file_is_followed() {
        let file = TempFile::new();
        let ours = Devices::load(file.0.clone());
        let theirs = Devices::load(file.0.clone());
        // Paired over there: its cookie works here.
        let (info, cookie) = theirs.add("iPhone").unwrap();
        assert_eq!(ours.verify(&cookie).map(|d| d.id), Some(info.id.clone()));
        // Pairing here must not drop what was paired there.
        let (mine, _) = ours.add("iPad").unwrap();
        assert_eq!(theirs.snapshot().len(), 2);
        // Removed over there: out here too, and our connection is told.
        let _open = ours.connect(&info.id).unwrap();
        let mut removals = ours.removals();
        theirs.revoke(&info.id);
        assert_eq!(ours.verify(&cookie), None);
        assert_eq!(removals.try_recv().ok(), Some(info.id));
        assert_eq!(ours.snapshot().into_iter().map(|d| d.id).collect::<Vec<_>>(), [mine.id]);
    }

    #[test]
    fn a_file_that_is_not_text_is_put_aside_too() {
        let file = TempFile::new();
        std::fs::create_dir_all(file.0.parent().unwrap()).unwrap();
        let bytes = [0xff, 0xfe, b'{', 0x80, b'}'];
        std::fs::write(&file.0, bytes).unwrap();
        let devices = Devices::load(file.0.clone());
        assert!(devices.snapshot().is_empty());
        let aside = file.0.with_extension("json.unreadable");
        assert_eq!(std::fs::read(&aside).unwrap(), bytes);
        devices.add("iPhone").unwrap();
        assert_eq!(devices.unsaved(), None);
        assert_eq!(std::fs::read(&aside).unwrap(), bytes);
    }

    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn a_removal_that_cannot_be_saved_holds_is_reported_and_is_saved_later() {
        let file = TempFile::new();
        let dir = file.0.parent().unwrap().to_path_buf();
        let devices = Devices::load(file.0.clone());
        let (info, cookie) = devices.add("Lost phone").unwrap();
        assert_eq!(devices.unsaved(), None);
        let _open = devices.connect(&info.id).unwrap();

        set_mode(&dir, 0o500); // the folder cannot be written any more
        assert_eq!(devices.revoke(&info.id).map(|d| d.name), Some("Lost phone".to_string()));
        let why = devices.unsaved();
        set_mode(&dir, 0o700);
        assert!(why.as_deref().unwrap_or("").contains("could not write"), "{why:?}");
        // Out for this run, although the file still lists it.
        assert_eq!(devices.verify(&cookie), None);
        assert!(std::fs::read_to_string(&file.0).unwrap().contains(&info.id));

        // Not tried again right away, then saved once the folder can be written.
        devices.poll_at(now());
        assert!(devices.unsaved().is_some());
        devices.poll_at(now() + RETRY_SAVE_EVERY);
        assert_eq!(devices.unsaved(), None);
        assert!(!std::fs::read_to_string(&file.0).unwrap().contains(&info.id));
        assert_eq!(Devices::load(file.0.clone()).verify(&cookie), None);
    }

    #[test]
    fn a_removed_device_stays_out_when_the_file_brings_it_back() {
        let file = TempFile::new();
        let dir = file.0.parent().unwrap().to_path_buf();
        let ours = Devices::load(file.0.clone());
        let (info, cookie) = ours.add("Lost phone").unwrap();
        let theirs = Devices::load(file.0.clone()); // a second companion, which knows the device
        set_mode(&dir, 0o500);
        ours.revoke(&info.id);
        set_mode(&dir, 0o700);
        // The other one writes the file, with the device still in it.
        theirs.add("iPad").unwrap();
        assert!(std::fs::read_to_string(&file.0).unwrap().contains(&info.id));
        // Here it stays out, and the file is put right.
        assert_eq!(ours.verify(&cookie), None);
        assert!(!std::fs::read_to_string(&file.0).unwrap().contains(&info.id));
        assert_eq!(ours.unsaved(), None);
        assert_eq!(ours.snapshot().len(), 1);
        // Which the other one follows.
        assert_eq!(theirs.verify(&cookie), None);
    }

    #[test]
    fn a_file_that_turns_unreadable_while_we_run_is_left_alone() {
        let file = TempFile::new();
        let devices = Devices::load(file.0.clone());
        let (first, _) = devices.add("iPhone").unwrap();
        for later in [r#"{"v":2,"devices":[{"from":"a later version"}]}"#.as_bytes(), &[0xff, 0xfe, 0x80][..]] {
            std::fs::write(&file.0, later).unwrap();
            // Still known here, and a change here does not touch the file.
            assert_eq!(devices.snapshot().len(), 1);
            assert!(devices.rename(&first.id, "Renamed"));
            assert_eq!(std::fs::read(&file.0).unwrap(), later);
            assert!(devices.unsaved().unwrap_or_default().contains("left alone"));
            // Not written over by a later try either.
            devices.poll_at(now() + RETRY_SAVE_EVERY);
            assert_eq!(std::fs::read(&file.0).unwrap(), later);
        }
        // A file of ours again is followed as before.
        std::fs::write(&file.0, json!({ "v": 1, "devices": [entry("1111111111111111", now())] }).to_string()).unwrap();
        assert_eq!(devices.snapshot().into_iter().map(|d| d.id).collect::<Vec<_>>(), ["1111111111111111"]);
        assert_eq!(devices.unsaved(), None);
    }

    #[test]
    fn a_device_the_other_companion_removed_is_cut_without_a_request() {
        let file = TempFile::new();
        let ours = Devices::load(file.0.clone());
        let theirs = Devices::load(file.0.clone());
        let (first, _) = ours.add("iPhone").unwrap();
        let mut removals = ours.removals();
        // Nobody connected and all saved: looking costs nothing and finds nothing.
        theirs.revoke(&first.id);
        ours.poll();
        assert!(removals.try_recv().is_err());
        assert!(ours.contains(&first.id));

        // The next use of the list follows the file, as before.
        let (info, _) = ours.add("iPad").unwrap();
        assert_eq!(removals.try_recv().ok(), Some(first.id));
        let _open = ours.connect(&info.id).unwrap();
        theirs.revoke(&info.id);
        ours.poll();
        assert_eq!(removals.try_recv().ok(), Some(info.id.clone()));
        assert!(!ours.contains(&info.id));
    }

    #[tokio::test]
    async fn a_change_wakes_whoever_shows_the_list() {
        let file = TempFile::new();
        let devices = Devices::load(file.0.clone());
        devices.add("iPhone").unwrap();
        // The change came before anyone waited: it is not lost.
        tokio::time::timeout(std::time::Duration::from_secs(1), devices.changed()).await.unwrap();
    }
}
