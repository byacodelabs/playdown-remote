//! Pairing window: one single-use code, shown as a QR on the computer, that a
//! phone or tablet trades for a device token — but only after a person on the
//! computer approves it.
//!
//! Rules (PLAN-tablet-android.md §10a):
//! - the code lives 5 minutes and is burned by the first device that presents it;
//! - 5 wrong codes close the window;
//! - a wrong, expired, used or absent code all look the same to the caller;
//! - the code alone never pairs: `decide(approve)` must follow.

use crate::app_devices::Access;
use sha2::{Digest, Sha256};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

pub const TTL: Duration = Duration::from_secs(300);
/// How long an approval dialog may stay unanswered.
pub const DECISION_WAIT: Duration = Duration::from_secs(120);
const MAX_FAILURES: u32 = 5;
/// No 0/O/1/I: a code read off a screen must not be ambiguous.
const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

#[derive(Debug)]
pub struct Decision {
    pub approve: bool,
    pub access: Access,
}

/// Why `attempt` said no. The caller must not tell the device which.
#[derive(Debug, PartialEq, Eq)]
pub struct Refused;

pub struct Ticket {
    pub pid: u64,
    /// The window this attempt belongs to.
    pub gen: u64,
    pub rx: oneshot::Receiver<Decision>,
}

struct Pending {
    pid: u64,
    tx: oneshot::Sender<Decision>,
}

struct Window {
    gen: u64,
    code: String,
    expires: Instant,
    failures: u32,
    burned: bool,
    pending: Option<Pending>,
}

#[derive(Default)]
struct Inner {
    win: Option<Window>,
    gen: u64,
    pid: u64,
}

#[derive(Default)]
pub struct Pairing {
    inner: Mutex<Inner>,
}

/// `K7Q2-9XMF` → `K7Q29XMF` (what is compared).
pub fn normalize(code: &str) -> String {
    code.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_uppercase()).collect()
}

fn random_code() -> String {
    use rand::Rng;
    let mut r = rand::thread_rng();
    (0..8).map(|_| ALPHABET[r.gen_range(0..ALPHABET.len())] as char).collect()
}

pub fn display(code: &str) -> String {
    format!("{}-{}", &code[..4], &code[4..])
}

/// The six digits both screens show, so a person can tell the dialog on the
/// computer is about the device in their hand. Derived from the code and the
/// device's nonce, which only the two ends have.
pub fn confirm_code(code: &str, nonce: &str) -> String {
    let h = Sha256::digest(format!("{}:{}", normalize(code), nonce).as_bytes());
    let n = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) % 1_000_000;
    format!("{n:06}")
}

fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

impl Pairing {
    /// Start a window (replacing any earlier one). Returns the code, the
    /// window's generation (for the expiry timer) and its lifetime.
    pub fn open(&self) -> (String, u64, Duration) {
        self.open_at(Instant::now(), TTL)
    }

    pub fn open_at(&self, now: Instant, ttl: Duration) -> (String, u64, Duration) {
        let mut i = self.inner.lock().unwrap();
        i.gen += 1;
        let code = random_code();
        let gen = i.gen;
        i.win = Some(Window { gen, code: code.clone(), expires: now + ttl, failures: 0, burned: false, pending: None });
        (code, gen, ttl)
    }

    /// Is there a window a device could still use?
    pub fn is_open(&self) -> bool {
        self.is_open_at(Instant::now())
    }

    pub fn is_open_at(&self, now: Instant) -> bool {
        matches!(&self.inner.lock().unwrap().win, Some(w) if !w.burned && now < w.expires && w.failures < MAX_FAILURES)
    }

    /// A device presents a code.
    pub fn attempt(&self, given: &str) -> Result<Ticket, Refused> {
        self.attempt_at(given, Instant::now())
    }

    pub fn attempt_at(&self, given: &str, now: Instant) -> Result<Ticket, Refused> {
        let mut i = self.inner.lock().unwrap();
        let pid = i.pid + 1;
        let Some(w) = i.win.as_mut() else { return Err(Refused) };
        if w.burned || now >= w.expires || w.failures >= MAX_FAILURES {
            return Err(Refused);
        }
        if !same(&normalize(given), &w.code) {
            w.failures += 1;
            return Err(Refused);
        }
        // The right code: spent from here on, whatever the person decides.
        w.burned = true;
        let (tx, rx) = oneshot::channel();
        w.pending = Some(Pending { pid, tx });
        let gen = w.gen;
        i.pid = pid;
        Ok(Ticket { pid, gen, rx })
    }

    /// The person on the computer answered. False if that request is gone.
    pub fn decide(&self, pid: u64, d: Decision) -> bool {
        let mut i = self.inner.lock().unwrap();
        let Some(w) = i.win.as_mut() else { return false };
        match w.pending.take() {
            Some(p) if p.pid == pid => p.tx.send(d).is_ok(),
            other => {
                w.pending = other;
                false
            }
        }
    }

    /// Close the window if it is still generation `gen` (the expiry timer, or
    /// the end of a request). Returns whether it closed something.
    pub fn close(&self, gen: u64) -> bool {
        let mut i = self.inner.lock().unwrap();
        match &i.win {
            Some(w) if w.gen == gen => {
                i.win = None;
                true
            }
            _ => false,
        }
    }

    /// Close whatever is open (the person pressed Cancel).
    pub fn cancel(&self) -> bool {
        self.inner.lock().unwrap().win.take().is_some()
    }

    /// Has the window outlived its time (and nobody is mid-approval)?
    pub fn expired_at(&self, gen: u64, now: Instant) -> bool {
        matches!(&self.inner.lock().unwrap().win, Some(w) if w.gen == gen && now >= w.expires && w.pending.is_none())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_unambiguous_and_formatted() {
        for _ in 0..200 {
            let c = random_code();
            assert_eq!(c.len(), 8);
            assert!(c.bytes().all(|b| ALPHABET.contains(&b)), "{c}");
        }
        assert_eq!(display("K7Q29XMF"), "K7Q2-9XMF");
        assert_eq!(normalize(" k7q2-9xmf "), "K7Q29XMF");
    }

    #[test]
    fn the_confirmation_code_is_the_same_on_both_ends_and_differs_per_device() {
        let a = confirm_code("K7Q2-9XMF", "nonce-a");
        // Fixed vector, also asserted in the app (playdown/mobile/src-tauri/src/pair.rs).
        assert_eq!(a, "129724");
        assert_eq!(a, confirm_code("k7q29xmf", "nonce-a"), "how the code was typed does not matter");
        assert_ne!(a, confirm_code("K7Q2-9XMF", "nonce-b"));
        assert_ne!(a, confirm_code("K7Q2-9XMG", "nonce-a"));
    }

    #[test]
    fn a_code_works_once() {
        let p = Pairing::default();
        let (code, _, _) = p.open();
        assert!(p.attempt(&code).is_ok());
        assert_eq!(p.attempt(&code).err(), Some(Refused), "burned by the first device");
        assert!(!p.is_open());
    }

    #[test]
    fn a_code_expires() {
        let p = Pairing::default();
        let t0 = Instant::now();
        let (code, gen, ttl) = p.open_at(t0, Duration::from_secs(300));
        assert_eq!(ttl.as_secs(), 300);
        assert!(p.is_open_at(t0 + Duration::from_secs(299)));
        assert!(p.attempt_at(&code, t0 + Duration::from_secs(301)).is_err());
        assert!(p.expired_at(gen, t0 + Duration::from_secs(301)));
        assert!(p.close(gen));
        assert!(!p.close(gen), "closed already");
    }

    #[test]
    fn five_wrong_codes_close_the_window_even_for_the_right_one() {
        let p = Pairing::default();
        let (code, _, _) = p.open();
        for _ in 0..5 {
            assert!(p.attempt("AAAA-AAAA").is_err());
        }
        assert!(p.attempt(&code).is_err(), "blocked");
        assert!(!p.is_open());
    }

    #[test]
    fn no_window_means_the_same_refusal() {
        let p = Pairing::default();
        assert_eq!(p.attempt("K7Q2-9XMF").err(), Some(Refused));
    }

    #[test]
    fn a_new_window_replaces_the_old_one() {
        let p = Pairing::default();
        let (old, g1, _) = p.open();
        let (new, g2, _) = p.open();
        assert_ne!(g1, g2);
        assert!(p.attempt(&old).is_err() || old == new);
        assert!(!p.close(g1), "an old timer must not close the new window");
        assert!(p.close(g2));
    }

    #[tokio::test]
    async fn approval_reaches_the_waiting_device_once() {
        let p = Pairing::default();
        let (code, _, _) = p.open();
        let t = p.attempt(&code).unwrap();
        assert!(!p.decide(t.pid + 1, Decision { approve: true, access: Access::Full }), "wrong request id");
        assert!(p.decide(t.pid, Decision { approve: true, access: Access::View }));
        let d = t.rx.await.unwrap();
        assert!(d.approve && d.access == Access::View);
        assert!(!p.decide(t.pid, Decision { approve: true, access: Access::Full }), "answered already");
    }

    #[test]
    fn cancel_closes_the_window() {
        let p = Pairing::default();
        let (code, _, _) = p.open();
        assert!(p.cancel());
        assert!(p.attempt(&code).is_err());
        assert!(!p.cancel());
    }
}
