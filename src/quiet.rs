//! What an app off screen hears of the session lists (proto 12).
//!
//! Every list wakes the phone's radio, and a list comes each time any session
//! changes. Off screen an app uses it for one thing only: alerts. So while it
//! says it is off screen (`"quiet":true` in `ping`), a list goes out at once
//! when a session starts to wait for an answer, waits for another one, stops
//! waiting, or finishes.
//! The rest is held, the newest only, and follows when the app is back.

use serde_json::{json, Value};
use std::collections::HashMap;

pub enum Out {
    /// Not about the lists, or nothing to hold: send the line as it came.
    AsItIs,
    /// Kept for later.
    Held,
    /// Send these instead, in this order.
    Send(Vec<String>),
}

#[derive(Default)]
pub struct Quiet {
    on: bool,
    /// The app asked for the list: the next one goes out whatever is in it.
    asked: bool,
    /// The newest list of sessions that came by, sent or held.
    last: Option<String>,
    /// The windows the app knows of.
    windows: Option<String>,
    held_sessions: Option<String>,
    held_windows: Option<String>,
}

fn is(line: &str, ev: &str) -> bool {
    line.contains(&format!("\"ev\":\"{ev}\""))
}

/// Session → status.
fn statuses(list: &Value) -> Option<HashMap<&str, &str>> {
    let rows = list["sessions"].as_array()?;
    Some(rows.iter().filter_map(|r| Some((r["id"].as_str()?, r["status"].as_str().unwrap_or("")))).collect())
}

/// Waiting session → the request it waits for (`pv.r`; empty when not said).
/// Of several requests the list names the first: with that one answered, the
/// session still waits, for the next.
fn waiting(list: &Value) -> HashMap<&str, &str> {
    let rows = list["sessions"].as_array().into_iter().flatten();
    rows.filter(|r| r["status"] == "blocked").filter_map(|r| Some((r["id"].as_str()?, r["pv"]["r"].as_str().unwrap_or("")))).collect()
}

impl Quiet {
    pub fn asked(&mut self) {
        self.asked = true;
    }

    /// Off screen or not. Back on screen: what was held, to send now.
    pub fn set(&mut self, on: bool) -> Vec<String> {
        self.on = on;
        if on {
            return Vec::new();
        }
        let mut out = self.take_windows();
        out.extend(self.held_sessions.take());
        out
    }

    pub fn on(&self) -> bool {
        self.on
    }

    fn take_windows(&mut self) -> Vec<String> {
        let held = self.held_windows.take();
        if held.is_some() {
            self.windows = held.clone();
        }
        held.into_iter().collect()
    }

    pub fn line(&mut self, line: &str) -> Out {
        if is(line, "sessions") {
            self.sessions(line)
        } else if is(line, "workspaces") {
            if !self.on || self.windows.is_none() {
                self.windows = Some(line.to_string());
                self.held_windows = None;
                return Out::AsItIs;
            }
            self.held_windows = (self.windows.as_deref() != Some(line)).then(|| line.to_string());
            Out::Held
        } else {
            if is(line, "playdown") {
                // Playdown went or came: its lists start over.
                *self = Quiet { on: self.on, ..Quiet::default() };
            }
            Out::AsItIs
        }
    }

    fn sessions(&mut self, line: &str) -> Out {
        let before = self.last.replace(line.to_string());
        let asked = std::mem::take(&mut self.asked);
        let before = match before {
            Some(b) if self.on => b,
            _ => {
                self.held_sessions = None;
                return Out::AsItIs;
            }
        };
        let (Ok(old), Ok(mut new)) = (serde_json::from_str::<Value>(&before), serde_json::from_str::<Value>(line)) else {
            return Out::AsItIs;
        };
        let (Some(was), Some(now)) = (statuses(&old), statuses(&new)) else {
            return Out::AsItIs;
        };
        let alerts = waiting(&old) != waiting(&new);
        // The app may not have seen these at work: that list was held. "Done"
        // alone would not tell it that something finished just now.
        let finished: serde_json::Map<String, Value> = now
            .iter()
            .filter(|(id, s)| **s == "done" && was.get(*id) == Some(&"working"))
            .map(|(id, _)| (id.to_string(), json!("working")))
            .collect();
        if !(asked || alerts || !finished.is_empty()) {
            self.held_sessions = Some(line.to_string());
            return Out::Held;
        }
        self.held_sessions = None;
        // The windows first: they say which project a session is of.
        let mut out = self.take_windows();
        if finished.is_empty() {
            out.push(line.to_string());
        } else {
            new["was"] = Value::Object(finished);
            out.push(new.to_string());
        }
        Out::Send(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(rows: &[(&str, &str)]) -> String {
        let rows: Vec<Value> = rows.iter().map(|(id, s)| json!({ "id": id, "status": s })).collect();
        json!({ "ev": "sessions", "sessions": rows }).to_string()
    }

    fn windows(name: &str) -> String {
        json!({ "ev": "workspaces", "workspaces": [{ "ws": "main", "name": name }] }).to_string()
    }

    fn sent(o: Out) -> Vec<Value> {
        match o {
            Out::Send(l) => l.iter().map(|l| serde_json::from_str(l).unwrap()).collect(),
            Out::AsItIs => panic!("as it is"),
            Out::Held => panic!("held"),
        }
    }

    fn off_screen(rows: &[(&str, &str)]) -> Quiet {
        let mut q = Quiet::default();
        assert!(matches!(q.line(&windows("a")), Out::AsItIs));
        assert!(matches!(q.line(&list(rows)), Out::AsItIs));
        assert!(q.set(true).is_empty());
        q
    }

    #[test]
    fn on_screen_everything_goes_as_it_came() {
        let mut q = Quiet::default();
        for l in [list(&[("a", "idle")]), list(&[("a", "idle")]), windows("a"), windows("a"), list(&[("a", "done")])] {
            assert!(matches!(q.line(&l), Out::AsItIs));
        }
        assert!(q.set(false).is_empty());
    }

    #[test]
    fn off_screen_only_what_makes_or_ends_an_alert() {
        let mut q = off_screen(&[("a", "idle"), ("b", "idle")]);
        assert!(matches!(q.line(&list(&[("a", "working"), ("b", "idle")])), Out::Held));
        assert!(matches!(q.line(&windows("a")), Out::Held));
        // Waits for an answer, and still does: said once.
        let blocked = list(&[("a", "blocked"), ("b", "idle")]);
        assert_eq!(sent(q.line(&blocked)).len(), 1);
        assert!(matches!(q.line(&blocked), Out::Held));
        // Answered elsewhere.
        assert_eq!(sent(q.line(&list(&[("a", "working"), ("b", "idle")]))).len(), 1);
        // Finished, though the app never heard of the work.
        assert!(matches!(q.line(&list(&[("a", "working"), ("b", "working")])), Out::Held));
        let done = sent(q.line(&list(&[("a", "working"), ("b", "done")])));
        assert_eq!(done[0]["was"], json!({ "b": "working" }));
        assert_eq!(done[0]["sessions"][1]["status"], "done");
        // A new session that waits, and one that waited and is gone.
        assert_eq!(sent(q.line(&list(&[("c", "blocked")]))).len(), 1);
        assert_eq!(sent(q.line(&list(&[]))).len(), 1);
    }

    #[test]
    fn the_next_request_of_a_waiting_session_goes_out() {
        let asks = |r: Value, title: &str| json!({ "ev": "sessions", "sessions": [{ "id": "a", "title": title, "status": "blocked", "pv": r }] }).to_string();
        let mut q = off_screen(&[("a", "working")]);
        assert_eq!(sent(q.line(&asks(json!({ "r": "p1" }), "x"))).len(), 1);
        assert!(matches!(q.line(&asks(json!({ "r": "p1" }), "y")), Out::Held), "still the same one");
        // The first is answered, and a second one waited behind it.
        let next = sent(q.line(&asks(json!({ "r": "p2" }), "y")));
        assert_eq!(next[0]["sessions"][0]["pv"]["r"], "p2");
        assert!(matches!(q.line(&asks(json!({ "r": "p2" }), "y")), Out::Held));
    }

    #[test]
    fn what_was_held_follows_when_the_app_is_back() {
        let mut q = off_screen(&[("a", "idle")]);
        q.line(&windows("b"));
        q.line(&windows("c"));
        q.line(&list(&[("a", "working")]));
        assert_eq!(q.set(false), [windows("c"), list(&[("a", "working")])]);
        assert!(q.set(false).is_empty());
    }

    #[test]
    fn a_changed_window_goes_before_the_alert() {
        let mut q = off_screen(&[("a", "idle")]);
        q.line(&windows("b"));
        let out = sent(q.line(&list(&[("a", "blocked")])));
        assert_eq!((&out[0]["ev"], &out[1]["ev"]), (&json!("workspaces"), &json!("sessions")));
        assert!(q.set(false).is_empty(), "nothing twice");
        // Changed and back again: nothing to say.
        q.set(true);
        q.line(&windows("x"));
        q.line(&windows("b"));
        assert!(q.set(false).is_empty());
    }

    #[test]
    fn the_first_list_and_one_that_was_asked_for_go_out() {
        let mut q = Quiet::default();
        q.set(true);
        assert!(matches!(q.line(&list(&[("a", "idle")])), Out::AsItIs));
        q.asked();
        assert_eq!(sent(q.line(&list(&[("a", "idle")]))).len(), 1);
        assert!(matches!(q.line(&list(&[("a", "idle")])), Out::Held));
        // Playdown started again.
        assert!(matches!(q.line(r#"{"ev":"playdown","up":true}"#), Out::AsItIs));
        assert!(q.on());
        assert!(matches!(q.line(&list(&[("a", "idle")])), Out::AsItIs));
    }
}
