//! Pairing mode: a short window in which a 6-digit code lets a device in.
//!
//! The window is opened on the computer (Settings, or `pair` in the terminal).
//! While it is open the code works for more than one device: on iOS the
//! browser and the home screen app do not share storage, so both have to pair.
//! A few wrong codes close it.

use rand::Rng;
use std::sync::Mutex;

/// How long a window stays open, in seconds.
pub const OPEN_FOR: u64 = 600;
/// Wrong codes a window takes before it closes.
pub const TRIES: u32 = 5;

struct Window {
    code: String,
    expires: u64,
    wrong: u32,
    serial: u64,
}

/// An open window, for whoever shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Open {
    pub code: String,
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
        let code = format!("{:06}", rand::thread_rng().gen_range(0..1_000_000u32));
        let open = Open { code: code.clone(), expires: now + OPEN_FOR, serial: inner.1 };
        inner.0 = Some(Window { code, expires: open.expires, wrong: 0, serial: open.serial });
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
        Some(Open { code: w.code.clone(), expires: w.expires, serial: w.serial })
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

    pub fn check(&self, code: &str, now: u64) -> Check {
        let mut inner = self.inner.lock().unwrap();
        let Some(w) = inner.0.as_mut().filter(|w| now < w.expires) else { return Check::Closed };
        if crate::web::same_secret(code.trim(), &w.code) {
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

#[cfg(test)]
mod tests {
    use super::*;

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
