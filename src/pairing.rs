//! Pairing mode: a short window in which a code lets a device in.
//!
//! The window is opened on the computer (Settings, or `pair` in the terminal).
//! It has two codes. Six digits for the page, typed on the HTTPS address:
//! while the window is open they work for more than one device, because on
//! iOS the browser and the home screen app do not share storage and both have
//! to pair. And eight characters for an app, which reads them from a QR; an
//! app is let in only after a person on the computer has said yes. A few
//! wrong codes of either kind close the window.

use rand::Rng;
use std::sync::Mutex;

/// How long a window stays open, in seconds.
pub const OPEN_FOR: u64 = 600;
/// Wrong codes a window takes before it closes.
pub const TRIES: u32 = 5;

/// The letters and digits of an app code: none that look like another
/// (no 0 and O, no 1, I and L).
const APP_ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";

/// A code as it is compared: letters and digits only, upper case. So
/// "k7q2 9xmf" and "K7Q2-9XMF" are the same code.
pub fn plain(code: &str) -> String {
    code.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_uppercase()).collect()
}

/// The six digits that the computer and the device both show before a person
/// lets the device in. They are made from the code and from a number the
/// device picked, so two devices that ask with the same code show different
/// digits, and the person can tell which one they are answering.
pub fn confirm_code(code: &str, nonce: &str) -> String {
    let hash = ring::digest::digest(&ring::digest::SHA256, format!("{}:{nonce}", plain(code)).as_bytes());
    let h = hash.as_ref();
    format!("{:06}", u32::from_be_bytes([h[0], h[1], h[2], h[3]]) % 1_000_000)
}

struct Window {
    code: String,
    /// The app's code, plain (no dash).
    app_code: String,
    expires: u64,
    wrong: u32,
    serial: u64,
}

/// An open window, for whoever shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Open {
    pub code: String,
    /// The code for an app, as it is shown: `K7Q2-9XMF`.
    pub app_code: String,
    /// Unix seconds.
    pub expires: u64,
    /// Tells this window from an earlier one that was closed.
    pub serial: u64,
}

#[derive(Debug, PartialEq)]
pub enum Check {
    Ok,
    /// Not the code. `left` tries remain; at 0 the window has closed.
    Wrong { left: u32 },
    /// No window is open.
    Closed,
}

#[derive(Default)]
pub struct Pairing {
    inner: Mutex<(Option<Window>, u64)>,
}

impl Pairing {
    /// Open a window with a new code. One that was open is replaced.
    pub fn open(&self, now: u64) -> Open {
        let mut inner = self.inner.lock().unwrap();
        inner.1 += 1;
        let mut rng = rand::thread_rng();
        let code = format!("{:06}", rng.gen_range(0..1_000_000u32));
        let app_code: String = (0..8).map(|_| APP_ALPHABET[rng.gen_range(0..APP_ALPHABET.len())] as char).collect();
        let open = Open { code: code.clone(), app_code: shown(&app_code), expires: now + OPEN_FOR, serial: inner.1 };
        inner.0 = Some(Window { code, app_code, expires: open.expires, wrong: 0, serial: open.serial });
        open
    }

    /// Close the window. `false`: none was open.
    pub fn close(&self) -> bool {
        self.inner.lock().unwrap().0.take().is_some()
    }

    /// The window that is open now.
    pub fn status(&self, now: u64) -> Option<Open> {
        let inner = self.inner.lock().unwrap();
        let w = inner.0.as_ref().filter(|w| now < w.expires)?;
        Some(Open { code: w.code.clone(), app_code: shown(&w.app_code), expires: w.expires, serial: w.serial })
    }

    /// Close window `serial` if it has run out. `true`: it did, just now.
    pub fn expire(&self, serial: u64, now: u64) -> bool {
        let mut inner = self.inner.lock().unwrap();
        let ran_out = inner.0.as_ref().is_some_and(|w| w.serial == serial && now >= w.expires);
        if ran_out {
            inner.0 = None;
        }
        ran_out
    }

    /// Window `serial` is gone: closed, replaced, or run out.
    pub fn is_over(&self, serial: u64) -> bool {
        self.inner.lock().unwrap().0.as_ref().is_none_or(|w| w.serial != serial)
    }

    /// The six digits, typed on the page.
    pub fn check(&self, code: &str, now: u64) -> Check {
        self.check_with(code.trim(), now, |w| &w.code)
    }

    /// The eight characters an app read from the QR.
    pub fn check_app(&self, code: &str, now: u64) -> Check {
        self.check_with(&plain(code), now, |w| &w.app_code)
    }

    /// One count of wrong codes for both kinds: five in all close the window.
    fn check_with(&self, code: &str, now: u64, right: impl Fn(&Window) -> &String) -> Check {
        let mut inner = self.inner.lock().unwrap();
        let Some(w) = inner.0.as_mut().filter(|w| now < w.expires) else { return Check::Closed };
        if crate::web::same_secret(code, right(w)) {
            return Check::Ok;
        }
        w.wrong += 1;
        let left = TRIES.saturating_sub(w.wrong);
        if left == 0 {
            inner.0 = None;
        }
        Check::Wrong { left }
    }
}

/// `K7Q29XMF` as it is shown: `K7Q2-9XMF`.
fn shown(app_code: &str) -> String {
    format!("{}-{}", &app_code[..4], &app_code[4..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_code_is_eight_plain_characters_shown_in_two_halves() {
        let p = Pairing::default();
        let mut seen = std::collections::HashSet::new();
        for _ in 0..50 {
            let open = p.open(100);
            assert_eq!(open.app_code.len(), 9);
            assert_eq!(&open.app_code[4..5], "-");
            let plain_code = plain(&open.app_code);
            assert_eq!(plain_code.len(), 8);
            assert!(plain_code.bytes().all(|b| APP_ALPHABET.contains(&b)), "{plain_code}");
            assert_eq!(p.status(100).unwrap().app_code, open.app_code);
            seen.insert(open.app_code);
        }
        assert_eq!(seen.len(), 50);
    }

    #[test]
    fn an_app_code_is_the_same_however_it_is_written() {
        let p = Pairing::default();
        let open = p.open(100);
        let lower = open.app_code.to_ascii_lowercase().replace('-', " ");
        assert_eq!(p.check_app(&open.app_code, 101), Check::Ok);
        assert_eq!(p.check_app(&format!("  {lower} "), 101), Check::Ok);
        assert_eq!(p.check_app(&plain(&open.app_code), 101), Check::Ok);
        // Neither code opens the other door.
        assert_eq!(p.check_app(&open.code, 101), Check::Wrong { left: TRIES - 1 });
        assert_eq!(p.check(&open.app_code, 101), Check::Wrong { left: TRIES - 2 });
    }

    #[test]
    fn wrong_codes_of_both_kinds_are_counted_together() {
        let p = Pairing::default();
        let open = p.open(100);
        for n in 1..TRIES {
            let check = if n % 2 == 0 { p.check("x", 101) } else { p.check_app("AAAAAAAA", 101) };
            assert_eq!(check, Check::Wrong { left: TRIES - n });
        }
        assert_eq!(p.check_app("AAAA-AAAA", 101), Check::Wrong { left: 0 });
        assert_eq!(p.check_app(&open.app_code, 101), Check::Closed);
        assert_eq!(p.check(&open.code, 101), Check::Closed);
    }

    #[test]
    fn the_digits_to_compare_are_the_ones_the_app_computes() {
        // The vector the Android app tests against (mobile/src-tauri/src/pair.rs).
        let a = confirm_code("K7Q2-9XMF", "nonce-a");
        assert_eq!(a, "129724");
        // The example in the README, with a nonce as an app sends it.
        assert_eq!(confirm_code("K7Q2-9XMF", "0123456789abcdef0123456789abcdef"), "302636");
        assert_eq!(a, confirm_code(" k7q29xmf ", "nonce-a"));
        assert_ne!(a, confirm_code("K7Q2-9XMF", "nonce-b"));
        assert_eq!(confirm_code("", "").len(), 6);
    }

    fn wrong_code(code: &str) -> String {
        if code == "000000" { "000001".into() } else { "000000".into() }
    }

    #[test]
    fn the_code_is_six_digits_and_new_each_time() {
        let p = Pairing::default();
        let mut seen = std::collections::HashSet::new();
        for _ in 0..50 {
            let open = p.open(100);
            assert_eq!(open.code.len(), 6);
            assert!(open.code.bytes().all(|b| b.is_ascii_digit()));
            assert_eq!(open.expires, 100 + OPEN_FOR);
            seen.insert(open.code);
        }
        // 50 draws out of a million: all the same would mean no randomness.
        assert!(seen.len() > 40);
    }

    #[test]
    fn the_right_code_works_for_several_devices_while_the_window_is_open() {
        let p = Pairing::default();
        let open = p.open(100);
        assert_eq!(p.check(&open.code, 101), Check::Ok);
        assert_eq!(p.check(&format!(" {} ", open.code), 200), Check::Ok);
        assert_eq!(p.status(200), Some(open));
    }

    #[test]
    fn five_wrong_codes_close_the_window_even_for_the_right_one() {
        let p = Pairing::default();
        let open = p.open(100);
        let wrong = wrong_code(&open.code);
        for left in [4, 3, 2, 1] {
            assert_eq!(p.check(&wrong, 101), Check::Wrong { left });
        }
        // A right code in between does not give the tries back.
        assert_eq!(p.check(&open.code, 101), Check::Ok);
        assert_eq!(p.check(&wrong, 101), Check::Wrong { left: 0 });
        assert_eq!(p.check(&open.code, 101), Check::Closed);
        assert_eq!(p.status(101), None);
        assert!(p.is_over(open.serial));
    }

    #[test]
    fn nothing_that_is_not_the_code_gets_in() {
        let p = Pairing::default();
        let open = p.open(100);
        for bad in ["", "12345", &format!("{}0", open.code), &open.code[..5]] {
            assert!(matches!(p.check(bad, 101), Check::Wrong { .. }), "for {bad:?}");
        }
    }

    #[test]
    fn a_window_runs_out() {
        let p = Pairing::default();
        let open = p.open(100);
        assert_eq!(p.check(&open.code, 100 + OPEN_FOR - 1), Check::Ok);
        assert_eq!(p.check(&open.code, 100 + OPEN_FOR), Check::Closed);
        assert_eq!(p.status(100 + OPEN_FOR), None);
        // The timer is the one that clears it, so it can say so once.
        assert!(!p.expire(open.serial, 100 + OPEN_FOR - 1));
        assert!(p.expire(open.serial, 100 + OPEN_FOR));
        assert!(!p.expire(open.serial, 100 + OPEN_FOR));
    }

    #[test]
    fn closing_ends_it_and_a_new_window_is_not_the_old_one() {
        let p = Pairing::default();
        assert!(!p.close());
        assert_eq!(p.check("123456", 100), Check::Closed);
        let first = p.open(100);
        assert!(p.close());
        assert_eq!(p.check(&first.code, 101), Check::Closed);
        let second = p.open(200);
        assert_ne!(first.serial, second.serial);
        assert!(p.is_over(first.serial));
        assert!(!p.is_over(second.serial));
        // The first window's timer fires late: it must leave the second alone.
        assert!(!p.expire(first.serial, 100 + OPEN_FOR));
        assert_eq!(p.check(&second.code, 100 + OPEN_FOR), Check::Ok);
    }
}
