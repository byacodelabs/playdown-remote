//! Paired devices: a phone that may come back without a link.
//!
//! Each device holds a secret in a cookie. This side keeps only the SHA-256 of
//! it, so the file is of no use to someone who gets a copy (a backup, synced
//! dotfiles). Removing a device takes effect at once: its open connections
//! are told to close.

use base64::Engine;
use rand::RngCore;
use serde_json::{json, Value};
use std::collections::HashMap;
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
const NAME_MAX: usize = 40;

pub fn now() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[derive(Clone, Debug, PartialEq)]
struct Device {
    id: String,
    name: String,
    /// SHA-256 of the secret, hex.
    key: String,
    created: u64,
    seen: u64,
}

/// What others may know about a device: everything but its key.
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    pub created: u64,
    pub seen: u64,
    pub online: bool,
}

impl DeviceInfo {
    pub fn to_json(&self) -> Value {
        json!({ "id": self.id, "name": self.name, "created": self.created, "seen": self.seen, "online": self.online })
    }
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
        .map(|d| json!({ "id": d.id, "name": d.name, "key": d.key, "created": d.created, "seen": d.seen }))
        .collect();
    let mut text = serde_json::to_string_pretty(&json!({ "v": 1, "devices": devices })).unwrap_or_default();
    text.push('\n');
    text
}

fn stamp_of(path: &Path) -> Option<Stamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// Write the whole file through a private temporary file and a rename: a
/// reader sees the old list or the new one, never half of one.
fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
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
    /// be read is put aside, not written over.
    pub fn load(path: PathBuf) -> Arc<Devices> {
        let mut list = Vec::new();
        let mut rewrite = false;
        if let Ok(text) = std::fs::read_to_string(&path) {
            match parse(&text, now()) {
                Some(found) => {
                    // Forgotten or broken entries leave the file as well.
                    rewrite = render(&found) != text;
                    list = found;
                }
                None => {
                    let aside = path.with_extension("json.unreadable");
                    let _ = std::fs::rename(&path, &aside);
                    let _ = writeln!(
                        std::io::stderr(),
                        "[devices] {} could not be read; it was moved to {}",
                        path.display(),
                        aside.display()
                    );
                }
            }
        }
        let saved_seen = list.iter().map(|d| (d.id.clone(), d.seen)).collect();
        let devices = Arc::new(Devices {
            inner: Mutex::new(Inner { list, live: HashMap::new(), saved_seen, stamp: stamp_of(&path) }),
            path,
            removed: broadcast::channel(16).0,
            changed: Notify::new(),
        });
        if rewrite {
            devices.save(&mut devices.inner.lock().unwrap());
        }
        devices
    }

    fn save(&self, inner: &mut Inner) {
        match write_private(&self.path, &render(&inner.list)) {
            Ok(()) => {
                inner.saved_seen = inner.list.iter().map(|d| (d.id.clone(), d.seen)).collect();
                inner.stamp = stamp_of(&self.path);
            }
            Err(e) => {
                let _ = writeln!(std::io::stderr(), "[devices] could not write {}: {e}", self.path.display());
            }
        }
    }

    /// Take the file's list over when something else wrote it: a second
    /// companion on another port shares the file (and, in the browser, the
    /// cookie). What it removed is closed here too.
    fn refresh(&self, inner: &mut Inner) {
        let stamp = stamp_of(&self.path);
        if stamp == inner.stamp {
            return;
        }
        inner.stamp = stamp;
        let found = match std::fs::read_to_string(&self.path) {
            Ok(text) => match parse(&text, now()) {
                Some(found) => found,
                None => return, // not ours to read: keep what we have
            },
            Err(_) => Vec::new(), // the file was deleted
        };
        for gone in inner.list.iter().filter(|d| !found.iter().any(|f| f.id == d.id)) {
            let _ = self.removed.send(gone.id.clone());
        }
        inner.saved_seen = found.iter().map(|d| (d.id.clone(), d.seen)).collect();
        inner.list = found;
        self.changed.notify_one();
    }

    fn info(inner: &Inner, d: &Device) -> DeviceInfo {
        DeviceInfo {
            id: d.id.clone(),
            name: d.name.clone(),
            created: d.created,
            seen: d.seen,
            online: inner.live.get(&d.id).copied().unwrap_or(0) > 0,
        }
    }

    /// Pair a new device. Returns it and the value for its cookie, which
    /// holds the secret: it is given out here once and never stored.
    pub fn add(&self, name: &str) -> Result<(DeviceInfo, String), Full> {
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
        let device =
            Device { id: id.clone(), name: clean_name(name), key: sha256_hex(secret.as_bytes()), created: at, seen: at };
        let info = Self::info(&inner, &device);
        inner.list.push(device);
        self.save(&mut inner);
        self.changed.notify_one();
        Ok((info, format!("{id}.{secret}")))
    }

    /// The device a cookie value belongs to, if its secret is the right one.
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

    /// Remove a device: its cookie stops working and its connections close.
    pub fn revoke(&self, id: &str) -> Option<DeviceInfo> {
        let mut inner = self.inner.lock().unwrap();
        self.refresh(&mut inner);
        let at = inner.list.iter().position(|d| d.id == id)?;
        let info = Self::info(&inner, &inner.list[at]);
        inner.list.remove(at);
        self.save(&mut inner);
        let _ = self.removed.send(id.to_string());
        self.changed.notify_one();
        Some(info)
    }

    /// Every device, oldest first.
    pub fn snapshot(&self) -> Vec<DeviceInfo> {
        let mut inner = self.inner.lock().unwrap();
        self.refresh(&mut inner);
        let mut all: Vec<DeviceInfo> = inner.list.iter().map(|d| Self::info(&inner, d)).collect();
        all.sort_by(|a, b| a.created.cmp(&b.created).then_with(|| a.id.cmp(&b.id)));
        all
    }

    /// Ids of devices as they are removed. Subscribe before `connect`, so a
    /// removal in between is not missed.
    pub fn removals(&self) -> broadcast::Receiver<String> {
        self.removed.subscribe()
    }

    pub fn contains(&self, id: &str) -> bool {
        self.inner.lock().unwrap().list.iter().any(|d| d.id == id)
    }

    /// Resolves when the list, or who is online, has changed.
    pub async fn changed(&self) {
        self.changed.notified().await;
    }

    /// A connection of this device opened. `None`: it was removed meanwhile.
    pub fn connect(self: &Arc<Self>, id: &str) -> Option<Online> {
        let mut inner = self.inner.lock().unwrap();
        if !inner.list.iter().any(|d| d.id == id) {
            return None;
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

    #[tokio::test]
    async fn a_change_wakes_whoever_shows_the_list() {
        let file = TempFile::new();
        let devices = Devices::load(file.0.clone());
        devices.add("iPhone").unwrap();
        // The change came before anyone waited: it is not lost.
        tokio::time::timeout(std::time::Duration::from_secs(1), devices.changed()).await.unwrap();
    }
}
