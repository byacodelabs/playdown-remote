//! What an app gets of a chat it has open (proto 10).
//!
//! Playdown sends its newest 50 turns, and a turn that is being written whole
//! about four times a second. An app that says `first` in its `ui_attach` gets
//! less, made here from the same lines, so any Playdown will do:
//!
//! - at first only its newest `first` turns; older ones it asks for (`ui_page`);
//! - of a very long turn only the last rows, with `cut`: how many were left
//!   out. `ui_page` with `whole` brings that turn with all of them;
//! - of a change only what changed (`p`, see [`diff`]), on top of the version
//!   the app has (`b`, its hash).
//!
//! One [`Shape`] belongs to one connection and one chat. It holds Playdown's
//! window as last heard, and which version of each turn the app has.

use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

/// A turn longer than this (bytes of JSON) is sent in part...
const CUT_OVER: usize = 64 * 1024;
/// ...its last rows, about this much of them (always at least one).
const CUT_KEEP: usize = 32 * 1024;
/// A first answer or a page stops after about this much (at least one turn).
const ANSWER_MOST: usize = 300 * 1024;
/// Turns a first answer may hold.
const FIRST_MOST: u64 = 50;
/// Playdown is asked for a missed window again at most this often.
const ASK_EVERY: Duration = Duration::from_secs(2);
/// Page requests remembered; an answer that never came must not pile up.
const PAGES_WAITING: usize = 8;

/// The version of a turn the app has: its hash, and how many rows it lacks.
type Has = (String, usize);

struct PageAsk {
    before: u64,
    whole: bool,
}

pub struct Shape {
    id: String,
    first: u64,
    /// Playdown's window by turn index. Only right while `ready`.
    turns: BTreeMap<u64, Value>,
    ready: bool,
    asked: Instant,
    known: HashMap<u64, Has>,
    /// The app is told of turns from here on. `None` until its first answer.
    floor: Option<u64>,
    n: u64,
    meta: Value,
    pending: Value,
    cmds: Value,
    pages: Vec<PageAsk>,
}

/// What to do with a line from Playdown.
#[derive(Debug, PartialEq)]
pub enum Out {
    /// Nothing in it for this app.
    Nothing,
    Send(String),
    /// Something was missed: Playdown has to send the window again.
    Ask,
    /// From an older Playdown (turns without numbers): goes on as it came.
    AsItIs,
}

/// Turns an app wants first, if it takes shaped chats at all.
pub fn first_of(req: &Value) -> Option<u64> {
    (req["v"].as_u64() == Some(2)).then_some(())?;
    req["first"].as_u64().map(|n| n.clamp(1, FIRST_MOST))
}

fn has_list(have: &Value) -> impl Iterator<Item = (u64, Has)> + '_ {
    have.as_array().into_iter().flatten().take(100).filter_map(|p| {
        let h = p.get(1)?.as_str().filter(|h| h.len() <= 16)?;
        Some((p.get(0)?.as_u64()?, (h.to_string(), p.get(2).and_then(Value::as_u64).unwrap_or(0) as usize)))
    })
}

fn hash_of(turn: &Value) -> &str {
    turn["h"].as_str().unwrap_or("")
}

fn size(v: &Value) -> usize {
    serde_json::to_string(v).map_or(0, |s| s.len())
}

/// How many rows of `turn` to leave out.
fn cut_for(turn: &Value) -> usize {
    let Some(rows) = turn["rows"].as_array() else { return 0 };
    let sizes: Vec<usize> = rows.iter().map(size).collect();
    if sizes.iter().sum::<usize>() <= CUT_OVER {
        return 0;
    }
    let mut kept = 0;
    let mut from = rows.len();
    while from > 0 && (from == rows.len() || kept + sizes[from - 1] <= CUT_KEEP) {
        from -= 1;
        kept += sizes[from];
    }
    from
}

/// `turn` without its first `cut` rows.
fn part(turn: &Value, cut: usize) -> Value {
    if cut == 0 {
        return turn.clone();
    }
    let Some(all) = turn.as_object() else { return turn.clone() };
    let mut out = Map::new();
    for (k, v) in all {
        let v = match (k.as_str(), v) {
            ("rows", Value::Array(rows)) => Value::Array(rows[cut.min(rows.len())..].to_vec()),
            _ => v.clone(),
        };
        out.insert(k.clone(), v);
    }
    out.insert("cut".into(), json!(cut));
    Value::Object(out)
}

const SET: u8 = 0;
const APPEND: u8 = 1;
const SHORTEN: u8 = 2;
const REMOVE: u8 = 3;
const DROP_FIRST: u8 = 4;

/// The steps that turn `old` into `new`, each `[path, step, value]`, to be done
/// in order: 0 put `value` at `path` (one past the end of a list adds it),
/// 1 add `value` to the end of the text there, 2 shorten the list to `value`
/// entries, 3 remove the key, 4 drop the first `value` entries of the list.
pub fn diff(old: &Value, new: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    walk(old, new, &mut Vec::new(), &mut out);
    out
}

fn walk(old: &Value, new: &Value, path: &mut Vec<Value>, out: &mut Vec<Value>) {
    if old == new {
        return;
    }
    match (old, new) {
        (Value::Object(a), Value::Object(b)) => {
            for k in a.keys().filter(|k| !b.contains_key(*k)) {
                path.push(json!(k));
                out.push(json!([path, REMOVE, null]));
                path.pop();
            }
            for (k, v) in b {
                path.push(json!(k));
                match a.get(k) {
                    Some(was) => walk(was, v, path, out),
                    None => out.push(json!([path, SET, v])),
                }
                path.pop();
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            // Lists that keep only their newest entries (an agent's rows) move up.
            let gone = match (a.first(), b.first()) {
                (Some(x), Some(y)) if x != y => a.iter().take(9).position(|v| v == y).unwrap_or(0),
                _ => 0,
            };
            if gone > 0 {
                out.push(json!([path, DROP_FIRST, gone]));
            }
            let a = &a[gone..];
            if a.len() > b.len() {
                out.push(json!([path, SHORTEN, b.len()]));
            }
            for (i, v) in b.iter().enumerate() {
                path.push(json!(i));
                match a.get(i) {
                    Some(was) => walk(was, v, path, out),
                    None => out.push(json!([path, SET, v])),
                }
                path.pop();
            }
        }
        (Value::String(a), Value::String(b)) if !a.is_empty() && b.starts_with(a.as_str()) => {
            out.push(json!([path, APPEND, &b[a.len()..]]));
        }
        _ => out.push(json!([path, SET, new])),
    }
}

impl Shape {
    pub fn new(id: &str) -> Self {
        Shape {
            id: id.to_string(),
            first: 1,
            turns: BTreeMap::new(),
            ready: false,
            asked: Instant::now(),
            known: HashMap::new(),
            floor: None,
            n: 0,
            meta: Value::Null,
            pending: Value::Null,
            cmds: Value::Null,
            pages: Vec::new(),
        }
    }

    /// The app opened the chat, or asks again: `req` says what it has. Its next
    /// answer has everything it needs.
    pub fn attach(&mut self, req: &Value, first: u64) {
        self.first = first;
        self.known = has_list(&req["have"]).collect();
        self.floor = None;
        self.meta = Value::Null;
        self.pending = Value::Null;
        self.cmds = Value::Null;
    }

    /// The `ui_attach` for Playdown: what is held here, not what the app has.
    pub fn ask(&mut self) -> String {
        self.asked = Instant::now();
        let have: Vec<Value> = match self.ready {
            true => self.turns.iter().map(|(ix, t)| json!([ix, hash_of(t)])).collect(),
            false => Vec::new(),
        };
        json!({ "op": "ui_attach", "id": self.id, "v": 2, "have": have }).to_string()
    }

    /// Some lines went by unseen.
    pub fn missed(&mut self) {
        self.ready = false;
    }

    /// The app asks for older turns (`ui_page`).
    pub fn page_asked(&mut self, req: &Value) {
        let Some(before) = req["before"].as_u64() else { return };
        let whole = req["whole"] == true;
        if !whole {
            self.known.extend(has_list(&req["have"]));
        }
        if self.pages.len() >= PAGES_WAITING {
            self.pages.remove(0);
        }
        self.pages.push(PageAsk { before, whole });
    }

    pub fn line(&mut self, line: &str) -> Out {
        let Ok(ev) = serde_json::from_str::<Value>(line) else { return Out::Nothing };
        match ev["ev"].as_str() {
            Some("ui") => self.on_ui(ev),
            Some("ui_page") => self.on_page(ev),
            _ => Out::AsItIs,
        }
    }

    fn on_ui(&mut self, mut ev: Value) -> Out {
        let (Some(n), Some(win)) = (ev["n"].as_u64(), ev["win"].as_array().cloned()) else {
            self.ready = false;
            self.turns.clear();
            return Out::AsItIs;
        };
        let Value::Array(tail) = ev["turns"].take() else { return Out::Nothing };
        let offset = ev["offset"].as_u64().unwrap_or(0);
        let base = offset + ev["from"].as_u64().unwrap_or(0);

        // `tail` replaces the window's turns from `base` on.
        let mut was = self.turns.split_off(&base);
        self.turns.retain(|ix, _| *ix >= offset);
        for t in tail {
            let Some(ix) = t["ix"].as_u64() else { return Out::AsItIs };
            self.turns.insert(ix, t);
        }
        let right = win.len() == self.turns.len()
            && win.iter().all(|p| p[0].as_u64().and_then(|ix| self.turns.get(&ix)).is_some_and(|t| p[1].as_str() == Some(hash_of(t))));
        if !right {
            self.ready = false;
            if self.asked.elapsed() < ASK_EVERY {
                return Out::Nothing;
            }
            return Out::Ask;
        }
        self.ready = true;

        let opening = self.floor.is_none();
        let n_was = std::mem::replace(&mut self.n, n);
        let start = n.saturating_sub(self.first);
        let floor = self.floor.map_or(start, |f| f.min(start.max(offset)).min(n));
        self.known.retain(|ix, _| *ix < n);

        let mut out = Vec::new();
        let mut bytes = 0;
        let mut low = floor;
        for (ix, t) in self.turns.range(floor..).rev() {
            let h = hash_of(t);
            let has = self.known.get(ix);
            if has.is_some_and(|(k, _)| k == h) {
                continue;
            }
            if opening && !out.is_empty() && bytes >= ANSWER_MOST {
                low = ix + 1;
                break;
            }
            let rows = t["rows"].as_array().map_or(0, Vec::len);
            let old = was.remove(ix).filter(|o| has.is_some_and(|(k, _)| k == hash_of(o)));
            // What is on the app's screen keeps its first row, also when the
            // app has a version that never came by here (a page is made at
            // another moment than the live updates). Not in a first answer: a
            // turn that was short then may be very long by now.
            let cut = match has {
                Some((_, c)) if (old.is_some() || !opening) && *c < rows.max(1) => *c,
                _ => cut_for(t),
            };
            let whole = part(t, cut);
            let mut sent = whole;
            let mut len = size(&sent);
            if let Some(old) = old {
                let (mut a, mut b) = (part(&old, has.map_or(0, |(_, c)| *c)), sent.clone());
                for v in [&mut a, &mut b] {
                    if let Some(o) = v.as_object_mut() {
                        o.remove("h");
                    }
                }
                let mut change = json!({ "ix": ix, "h": h, "b": hash_of(&old), "p": diff(&a, &b) });
                if cut > 0 {
                    // Only right for an app that lacks just as many rows.
                    change["c"] = json!(cut);
                }
                let small = size(&change);
                if small < len {
                    (sent, len) = (change, small);
                }
            }
            bytes += len;
            self.known.insert(*ix, (h.to_string(), cut));
            out.push(sent);
        }
        self.floor = Some(low);
        out.reverse();

        let mut say = json!({ "ev": "ui", "id": self.id, "n": n, "part": true });
        let mut news = opening || !out.is_empty() || n != n_was;
        let meta = ev["meta"].take();
        if meta != self.meta {
            if self.meta.is_object() && meta.is_object() {
                say["mp"] = Value::Array(diff(&self.meta, &meta));
            } else {
                say["meta"] = meta.clone();
            }
            self.meta = meta;
            news = true;
        }
        let pending = ev["pending"].take();
        if pending != self.pending {
            say["pending"] = pending.clone();
            self.pending = pending;
            news = true;
        }
        let cmds = ev["cmds"].take();
        if !cmds.is_null() && cmds != self.cmds {
            say["cmds"] = cmds.clone();
            self.cmds = cmds;
            news = true;
        }
        if !news {
            return Out::Nothing;
        }
        say["win"] = win.into_iter().filter(|p| p[0].as_u64().is_some_and(|ix| ix >= low)).collect();
        say["turns"] = Value::Array(out);
        Out::Send(say.to_string())
    }

    /// Older turns. Playdown answers everyone who has the chat open: only what
    /// this app asked for goes on to it.
    fn on_page(&mut self, mut ev: Value) -> Out {
        let Some(before) = ev["before"].as_u64() else { return Out::Nothing };
        let Some(at) = self.pages.iter().position(|p| p.before == before) else { return Out::Nothing };
        let whole = self.pages.remove(at).whole;
        let Value::Array(turns) = ev["turns"].take() else { return Out::Nothing };
        let mut from = ev["from"].as_u64().unwrap_or(before);
        let mut out = Vec::new();
        let mut bytes = 0;
        for t in turns.into_iter().rev() {
            // Not numbered (it cannot be): nothing to do for it here.
            let Some(ix) = t["ix"].as_u64() else { return Out::Nothing };
            if !out.is_empty() && bytes >= ANSWER_MOST {
                from = ix + 1;
                break;
            }
            let cut = if whole { 0 } else { cut_for(&t) };
            self.known.insert(ix, (hash_of(&t).to_string(), cut));
            let sent = part(&t, cut);
            bytes += size(&sent);
            out.push(sent);
        }
        out.reverse();
        if !whole {
            // The app has these now: it is told when they change, too.
            if let Some(f) = self.floor.filter(|f| before >= *f) {
                self.floor = Some(f.min(from));
            }
        }
        ev["from"] = json!(from);
        ev["turns"] = Value::Array(out);
        if whole {
            ev["whole"] = json!(true);
        }
        Out::Send(ev.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What an app does with the steps (the app's own code is the same in Dart).
    fn apply(mut v: Value, steps: &Value) -> Value {
        for s in steps.as_array().unwrap() {
            let path = s[0].as_array().unwrap();
            let kind = s[1].as_u64().unwrap() as u8;
            let to = if matches!(kind, SET | REMOVE) { path.len() - 1 } else { path.len() };
            let mut at = &mut v;
            for p in &path[..to] {
                at = match p.as_u64() {
                    Some(i) => &mut at[i as usize],
                    None => &mut at[p.as_str().unwrap()],
                };
            }
            let val = s[2].clone();
            match (kind, at) {
                (SET, Value::Array(l)) => {
                    let i = path[to].as_u64().unwrap() as usize;
                    if i == l.len() { l.push(val) } else { l[i] = val }
                }
                (SET, Value::Object(o)) => drop(o.insert(path[to].as_str().unwrap().into(), val)),
                (REMOVE, Value::Object(o)) => drop(o.remove(path[to].as_str().unwrap())),
                (APPEND, Value::String(t)) => t.push_str(val.as_str().unwrap()),
                (SHORTEN, Value::Array(l)) => l.truncate(val.as_u64().unwrap() as usize),
                (DROP_FIRST, Value::Array(l)) => drop(l.drain(..val.as_u64().unwrap() as usize)),
                (k, at) => panic!("step {k} at {at}"),
            }
        }
        v
    }

    fn turn(ix: u64, h: &str, rows: Vec<Value>) -> Value {
        json!({ "ix": ix, "h": h, "k": format!("k{ix}"), "d": true, "rows": rows })
    }

    fn text(s: &str) -> Value {
        json!({ "t": "text", "x": s })
    }

    /// An `ui` line of Playdown: the window `turns`, sent from index `from` on.
    fn ui(turns: &[Value], from: usize, n: u64) -> Value {
        let win: Vec<Value> = turns.iter().map(|t| json!([t["ix"], t["h"]])).collect();
        json!({
            "ev": "ui", "id": "c", "meta": { "busy": false, "tok": 1 }, "pending": [],
            "offset": turns.first().map_or(json!(0), |t| t["ix"].clone()), "from": from,
            "turns": turns[from..], "n": n, "win": win,
        })
    }

    fn sent(o: Out) -> Value {
        match o {
            Out::Send(s) => serde_json::from_str(&s).unwrap(),
            o => panic!("{o:?}"),
        }
    }

    fn opened(have: Value, first: u64) -> Shape {
        let mut s = Shape::new("c");
        s.attach(&json!({ "have": have }), first);
        s
    }

    fn indexes(ev: &Value) -> Vec<u64> {
        ev["turns"].as_array().unwrap().iter().map(|t| t["ix"].as_u64().unwrap()).collect()
    }

    #[test]
    fn steps_make_the_new_version_of_the_old() {
        let kids = |r: std::ops::Range<u64>| r.map(|i| json!({ "t": "tool", "i": i })).collect::<Vec<_>>();
        let cases = [
            (json!({ "a": 1 }), json!({ "b": [1, { "c": null }] })),
            (json!({ "x": "héllo" }), json!({ "x": "héllo wörld 🙂" })),
            (json!({ "x": "abc" }), json!({ "x": "ab" })),
            (json!({ "x": "" }), json!({ "x": "a" })),
            (json!({ "r": [1, 2, 3] }), json!({ "r": [1] })),
            (json!({ "r": [] }), json!({ "r": [[1], "a"] })),
            (json!({ "r": [1, 1, 2] }), json!({ "r": [2, 1, 1, 1] })),
            (json!({ "kids": kids(0..30) }), json!({ "kids": kids(2..32) })),
            (json!({ "r": [{ "a": "x", "s": "run" }] }), json!({ "r": [{ "a": "xy", "s": "ok", "ms": 1.5 }, 4] })),
            (json!({ "r": [1] }), json!({ "r": { "0": 1 } })),
        ];
        for (a, b) in cases {
            assert_eq!(apply(a.clone(), &json!(diff(&a, &b))), b, "{a} -> {b}");
        }
        assert!(diff(&json!({ "a": [1] }), &json!({ "a": [1] })).is_empty());
        let moved = diff(&json!(kids(0..30)), &json!(kids(2..32)));
        assert_eq!(moved.len(), 3, "dropped at the front and added at the end: {moved:?}");
    }

    #[test]
    fn an_app_gets_its_newest_turns_first_and_older_ones_when_it_asks() {
        let all: Vec<Value> = (50..100).map(|i| turn(i, "h", vec![text("x")])).collect();
        let mut s = opened(json!([[99, "h"], [98, "old"]]), 10);
        let ev = sent(s.line(&ui(&all, 0, 100).to_string()));
        assert_eq!(indexes(&ev), (90..99).collect::<Vec<_>>(), "not the one it has, but the one it has differently");
        assert_eq!(ev["win"].as_array().unwrap().len(), 10);
        assert_eq!((&ev["win"][0], &ev["n"]), (&json!([90, "h"]), &json!(100)));
        assert_eq!((&ev["meta"]["tok"], &ev["pending"], &ev["part"]), (&json!(1), &json!([]), &json!(true)));
        // The same again: nothing to say.
        assert_eq!(s.line(&ui(&all, 50, 100).to_string()), Out::Nothing);

        // An older one changes: it has not got it, and is not told.
        let mut now = all.clone();
        now[35] = turn(85, "h2", vec![text("y")]);
        assert_eq!(s.line(&ui(&now, 35, 100).to_string()), Out::Nothing);
        // Someone else's page is not for it; its own is.
        let page = json!({ "ev": "ui_page", "id": "c", "before": 90, "from": 70, "n": 100, "turns": now[20..40] });
        assert_eq!(s.line(&page.to_string()), Out::Nothing);
        s.page_asked(&json!({ "before": 90, "n": 20, "have": [] }));
        assert_eq!(indexes(&sent(s.line(&page.to_string()))).len(), 20);
        now[35] = turn(85, "h3", vec![text("yz")]);
        let ev = sent(s.line(&ui(&now, 35, 100).to_string()));
        assert_eq!(indexes(&ev), [85], "now it is told");
        assert_eq!(ev["win"][0], json!([70, "h"]));
        assert!(ev.get("meta").is_none() && ev.get("pending").is_none() && ev.get("cmds").is_none(), "{ev}");
    }

    #[test]
    fn a_change_goes_as_what_changed() {
        let long = "word ".repeat(300);
        let old = turn(0, "a", vec![text(&long), text("Hel")]);
        let new = turn(0, "b", vec![text(&long), text("Hello"), text("more")]);
        let mut s = opened(json!([]), 10);
        sent(s.line(&ui(std::slice::from_ref(&old), 0, 1).to_string()));
        let mut line = ui(std::slice::from_ref(&new), 0, 1);
        line["meta"]["busy"] = json!(true);
        let ev = sent(s.line(&line.to_string()));
        let t = &ev["turns"][0];
        assert_eq!((&t["b"], &t["h"]), (&json!("a"), &json!("b")));
        assert_eq!(t["p"], json!([[["rows", 1, "x"], 1, "lo"], [["rows", 2], 0, { "t": "text", "x": "more" }]]));
        assert_eq!(ev["mp"], json!([[["busy"], 0, true]]));
        let mut made = apply(old, &t["p"]);
        made["h"] = json!("b");
        assert_eq!(made, new);
    }

    #[test]
    fn a_very_long_turn_goes_in_part_and_whole_when_asked() {
        let rows: Vec<Value> = (0..40).map(|i| text(&format!("{i:02}{}", "x".repeat(4000)))).collect();
        let big = turn(0, "a", rows.clone());
        let mut s = opened(json!([]), 10);
        let ev = sent(s.line(&ui(std::slice::from_ref(&big), 0, 1).to_string()));
        let t = &ev["turns"][0];
        let cut = t["cut"].as_u64().unwrap() as usize;
        assert_eq!(t["rows"].as_array().unwrap(), &rows[cut..]);
        assert!(size(t) <= CUT_KEEP + 200 && cut > 30, "{cut}");

        // A row more: on top of what it has.
        let mut more = rows.clone();
        more.push(text("end"));
        let next = turn(0, "b", more.clone());
        let ev = sent(s.line(&ui(std::slice::from_ref(&next), 0, 1).to_string()));
        assert_eq!(ev["turns"][0]["p"], json!([[["rows", 40 - cut], 0, { "t": "text", "x": "end" }]]));
        assert_eq!(ev["turns"][0]["c"], cut);

        // Opened: all of it, and from then on all of it changes.
        s.page_asked(&json!({ "before": 1, "n": 1, "whole": true }));
        let page = json!({ "ev": "ui_page", "id": "c", "before": 1, "from": 0, "n": 1, "turns": [next] });
        let ev = sent(s.line(&page.to_string()));
        assert_eq!((&ev["whole"], &ev["turns"][0]), (&json!(true), &next));
        more.push(text("!"));
        let ev = sent(s.line(&ui(&[turn(0, "c", more)], 0, 1).to_string()));
        assert_eq!(ev["turns"][0]["p"][0][0], json!(["rows", 41]));

        // Opened while Claude writes: the page is of a version between two
        // live ones. The turn stays whole all the same.
        let mut s = opened(json!([]), 10);
        sent(s.line(&ui(std::slice::from_ref(&big), 0, 1).to_string()));
        s.page_asked(&json!({ "before": 1, "n": 1, "whole": true }));
        let page = json!({ "ev": "ui_page", "id": "c", "before": 1, "from": 0, "n": 1, "turns": [turn(0, "between", rows.clone())] });
        sent(s.line(&page.to_string()));
        let ev = sent(s.line(&ui(std::slice::from_ref(&next), 0, 1).to_string()));
        assert_eq!(ev["turns"][0], next, "all of it, not cut again");
        let mut then = next["rows"].as_array().unwrap().clone();
        then.push(text("?"));
        let ev = sent(s.line(&ui(&[turn(0, "d", then)], 0, 1).to_string()));
        assert_eq!(ev["turns"][0]["p"][0][0], json!(["rows", 41]), "and from then on only what changed");

        // One row that is too long by itself still goes.
        let one = turn(0, "z", vec![text("a"), text(&"y".repeat(CUT_OVER))]);
        assert_eq!(cut_for(&one), 1);
        // It says which part it has: a change is made for that part.
        let mut s = opened(json!([[0, "a", 38]]), 10);
        assert_eq!(indexes(&sent(s.line(&ui(std::slice::from_ref(&big), 0, 1).to_string()))).len(), 0);
        let ev = sent(s.line(&ui(std::slice::from_ref(&next), 0, 1).to_string()));
        assert_eq!(ev["turns"][0]["p"][0][0], json!(["rows", 2]));
    }

    #[test]
    fn an_answer_stops_when_it_gets_long() {
        let rows = || (0..12).map(|_| text(&"x".repeat(5000))).collect::<Vec<_>>();
        let all: Vec<Value> = (0..20).map(|i| turn(i, "h", rows())).collect();
        let mut s = opened(json!([]), 20);
        let ev = sent(s.line(&ui(&all, 0, 20).to_string()));
        let got = indexes(&ev);
        assert!(got.len() < 8 && *got.last().unwrap() == 19, "{got:?}");
        assert_eq!(ev["win"][0][0], got[0], "and says from where");
        s.page_asked(&json!({ "before": got[0], "n": 20 }));
        let page = json!({ "ev": "ui_page", "id": "c", "before": got[0], "from": 0, "n": 20, "turns": all[..got[0] as usize] });
        let ev = sent(s.line(&page.to_string()));
        assert_eq!(ev["from"], indexes(&ev)[0]);
        assert!(ev["from"].as_u64().unwrap() > 0);
    }

    #[test]
    fn a_missed_line_is_noticed_and_asked_for() {
        let all: Vec<Value> = (0..3).map(|i| turn(i, "h", vec![])).collect();
        let mut s = opened(json!([]), 10);
        // Another app's look at it, before our own answer came.
        assert_eq!(s.line(&ui(&all, 2, 3).to_string()), Out::Nothing, "just asked");
        s.asked = Instant::now() - ASK_EVERY;
        assert_eq!(s.line(&ui(&all, 2, 3).to_string()), Out::Ask);
        assert_eq!(serde_json::from_str::<Value>(&s.ask()).unwrap()["have"], json!([]));
        sent(s.line(&ui(&all, 0, 3).to_string()));
        assert_eq!(serde_json::from_str::<Value>(&s.ask()).unwrap()["have"], json!([[0, "h"], [1, "h"], [2, "h"]]));
        // Rewound: the app is told how many are left.
        let ev = sent(s.line(&ui(&all[..1], 1, 1).to_string()));
        assert_eq!((&ev["n"], &ev["win"], indexes(&ev).len()), (&json!(1), &json!([[0, "h"]]), 0));
    }

    #[test]
    fn the_window_moves_on_with_the_chat() {
        let all: Vec<Value> = (0..61).map(|i| turn(i, "h", vec![text("x")])).collect();
        let mut s = opened(json!([]), 10);
        sent(s.line(&ui(&all[..50], 0, 50).to_string()));
        for n in 51..=61usize {
            let ev = sent(s.line(&ui(&all[n - 50..n], 49, n as u64).to_string()));
            assert_eq!(indexes(&ev), [n as u64 - 1]);
            assert_eq!(ev["win"][0][0], 40);
        }
    }

    #[test]
    fn an_older_playdown_goes_through_as_it_is() {
        let mut s = opened(json!([]), 10);
        let line = json!({ "ev": "ui", "id": "c", "from": 0, "offset": 0, "turns": [{ "k": "a" }], "meta": {}, "pending": [] });
        assert_eq!(s.line(&line.to_string()), Out::AsItIs);
        assert_eq!(s.line(&json!({ "ev": "ui_pic", "id": "c" }).to_string()), Out::AsItIs);
    }

    #[test]
    fn only_an_app_that_says_so_is_shaped() {
        assert_eq!(first_of(&json!({ "v": 2, "have": [] })), None);
        assert_eq!(first_of(&json!({ "first": 10 })), None);
        assert_eq!(first_of(&json!({ "v": 2, "first": 0 })), Some(1));
        assert_eq!(first_of(&json!({ "v": 2, "first": 900 })), Some(50));
    }
}
