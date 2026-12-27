//! Large requests of an app, in parts (proto 11).
//!
//! A photo on a slow phone network takes minutes to go up. As one message it
//! holds up everything behind it, also "still there?", so the connection was
//! taken for dead half way. In parts each one is a sign of life and is
//! answered, so the app knows how far it is and leaves room for the rest.

use serde_json::{json, Value};

/// Largest request put together, and all unfinished ones of a connection.
const MOST: usize = 20 * 1024 * 1024;
/// Unfinished requests of one connection.
const AT_ONCE: usize = 8;

struct Part {
    key: String,
    next: u64,
    of: u64,
    text: String,
}

#[derive(Default)]
pub struct Parts(Vec<Part>);

pub enum Got {
    /// Kept: the answer for the app.
    Kept(Value),
    /// The last part: the whole request, and the answer for the app.
    Whole(String, Value),
}

impl Parts {
    /// Takes `{"op":"part","k":<name>,"i":<0…>,"n":<parts>,"d":<text>}`.
    /// Parts of one request come in order; one out of place drops it.
    pub fn take(&mut self, req: &Value) -> Got {
        let key = req["k"].as_str().unwrap_or("");
        let no = json!({ "ev": "part", "k": key, "ok": false });
        let (Some(i), Some(of), Some(d)) = (req["i"].as_u64(), req["n"].as_u64(), req["d"].as_str()) else {
            return Got::Kept(no);
        };
        let at = self.0.iter().position(|p| p.key == key);
        if key.is_empty() || key.len() > 64 || i >= of {
            return Got::Kept(no);
        }
        // From the start again: what was there of it is old.
        let at = match (i, at) {
            (0, Some(at)) => {
                self.0.remove(at);
                None
            }
            (_, at) => at,
        };
        let held: usize = self.0.iter().map(|p| p.text.len()).sum();
        let at = match at {
            Some(at) => at,
            None if i == 0 && self.0.len() < AT_ONCE => {
                self.0.push(Part { key: key.to_string(), next: 0, of, text: String::new() });
                self.0.len() - 1
            }
            None => return Got::Kept(no),
        };
        let p = &mut self.0[at];
        if p.next != i || p.of != of || held + d.len() > MOST {
            self.0.remove(at);
            return Got::Kept(no);
        }
        p.text.push_str(d);
        p.next += 1;
        let yes = json!({ "ev": "part", "k": key, "i": i });
        if p.next < of {
            return Got::Kept(yes);
        }
        Got::Whole(self.0.remove(at).text, yes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(k: &str, i: u64, n: u64, d: &str) -> Value {
        json!({ "op": "part", "k": k, "i": i, "n": n, "d": d })
    }

    fn kept(got: Got) -> Value {
        match got {
            Got::Kept(v) => v,
            Got::Whole(text, _) => panic!("whole: {text}"),
        }
    }

    #[test]
    fn parts_become_the_request_and_two_can_go_side_by_side() {
        let mut p = Parts::default();
        assert_eq!(kept(p.take(&part("a", 0, 2, "{\"op\":"))), json!({ "ev": "part", "k": "a", "i": 0 }));
        kept(p.take(&part("b", 0, 2, "x")));
        match p.take(&part("a", 1, 2, "1}")) {
            Got::Whole(text, yes) => {
                assert_eq!(text, "{\"op\":1}");
                assert_eq!(yes["i"], 1);
            }
            Got::Kept(v) => panic!("{v}"),
        }
        assert!(matches!(p.take(&part("b", 1, 2, "y")), Got::Whole(t, _) if t == "xy"));
        assert!(matches!(p.take(&part("c", 0, 1, "z")), Got::Whole(t, _) if t == "z"));
    }

    #[test]
    fn a_part_out_of_place_drops_the_request_and_it_may_start_again() {
        let mut p = Parts::default();
        kept(p.take(&part("a", 0, 3, "1")));
        assert_eq!(kept(p.take(&part("a", 2, 3, "3")))["ok"], false);
        assert_eq!(kept(p.take(&part("a", 1, 3, "2")))["ok"], false, "gone");
        kept(p.take(&part("a", 0, 2, "1")));
        kept(p.take(&part("a", 0, 2, "1")));
        assert!(matches!(p.take(&part("a", 1, 2, "2")), Got::Whole(t, _) if t == "12"));
        assert_eq!(kept(p.take(&part("", 0, 1, "1")))["ok"], false);
        assert_eq!(kept(p.take(&json!({ "op": "part" })))["ok"], false);
    }

    #[test]
    fn what_is_kept_is_bounded() {
        let mut p = Parts::default();
        for k in 0..AT_ONCE {
            assert!(kept(p.take(&part(&format!("k{k}"), 0, 2, "x"))).get("ok").is_none());
        }
        assert_eq!(kept(p.take(&part("more", 0, 2, "x")))["ok"], false);
        let mut p = Parts::default();
        let big = "x".repeat(MOST);
        kept(p.take(&part("a", 0, 3, &big)));
        assert_eq!(kept(p.take(&part("a", 1, 3, "y")))["ok"], false);
        assert!(p.0.is_empty());
    }
}
