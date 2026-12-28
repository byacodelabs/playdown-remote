//! The bookmarks of the Web tab (`webtab.rs`): one short list for every
//! device, in a file next to the browser's profile. Clearing the logins and
//! the history of the tab leaves it alone.
//!
//! The file is read each time it is needed: it is small, and a change made to
//! it by hand is not written over.

use crate::devices::write_private;
use crate::webtab::address;
use serde_json::{json, Value};
use std::path::PathBuf;

/// As many cards as a person still finds something in.
const MOST: usize = 100;
const LONGEST_TITLE: usize = 80;

#[derive(Clone, Debug, PartialEq)]
pub struct Mark {
    pub url: String,
    pub title: String,
}

pub struct Marks {
    path: PathBuf,
}

/// A name for the card: what was given, or the host when that is nothing.
fn named(title: &str, url: &str) -> String {
    let plain: String = title.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let short: String = plain.trim().chars().take(LONGEST_TITLE).collect();
    if !short.is_empty() {
        return short;
    }
    let host = url.split("://").nth(1).unwrap_or(url);
    host.split(['/', '?', '#']).next().unwrap_or(host).chars().take(LONGEST_TITLE).collect()
}

impl Marks {
    pub fn new(path: PathBuf) -> Self {
        Marks { path }
    }

    /// No file is an empty list. One that cannot be read is said, and never
    /// taken for empty: the next change would write over it.
    pub fn list(&self) -> Result<Vec<Mark>, String> {
        let unreadable = |why: String| format!("The bookmarks could not be read: {why}. They are in {}.", self.path.display());
        let text = match std::fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(unreadable(e.to_string())),
        };
        let all: Vec<Value> = serde_json::from_str(&text).map_err(|e| unreadable(e.to_string()))?;
        let mark = |m: &Value| {
            let url = address(m["url"].as_str()?)?;
            Some(Mark { title: named(m["title"].as_str().unwrap_or(""), &url), url })
        };
        Ok(all.iter().filter_map(mark).collect())
    }

    fn save(&self, list: Vec<Mark>) -> Result<Vec<Mark>, String> {
        let all: Vec<Value> = list.iter().map(|m| json!({ "url": m.url, "title": m.title })).collect();
        let text = serde_json::to_string_pretty(&all).unwrap_or_default() + "\n";
        write_private(&self.path, &text).map_err(|e| format!("The bookmark was not saved: {e}."))?;
        Ok(list)
    }

    /// Add one, or change the one that had the address `was`. An address is in
    /// the list once.
    pub fn put(&self, was: Option<&str>, typed: &str, title: &str) -> Result<Vec<Mark>, String> {
        let url = address(typed).ok_or("That is not a web address. Try something like gitlab.example.com or localhost:3000.")?;
        let mark = Mark { title: named(title, &url), url };
        let mut list = self.list()?;
        let old = was.unwrap_or(&mark.url);
        match list.iter().position(|m| m.url == old) {
            Some(i) => {
                list[i] = mark.clone();
                let mut at = 0..;
                list.retain(|m| at.next() == Some(i) || m.url != mark.url);
            }
            None if list.iter().any(|m| m.url == mark.url) => return Ok(list),
            None if list.len() >= MOST => return Err(format!("{MOST} bookmarks are the most. Remove one first.")),
            None => list.push(mark),
        }
        self.save(list)
    }

    pub fn remove(&self, url: &str) -> Result<Vec<Mark>, String> {
        let mut list = self.list()?;
        list.retain(|m| m.url != url);
        self.save(list)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marks(name: &str) -> (PathBuf, Marks) {
        let dir = std::env::temp_dir().join(format!("playdown-remote-test-marks-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let marks = Marks::new(dir.join("web-bookmarks.json"));
        (dir, marks)
    }

    fn shown(list: &[Mark]) -> Vec<(&str, &str)> {
        list.iter().map(|m| (m.url.as_str(), m.title.as_str())).collect()
    }

    #[test]
    fn bookmarks_are_added_changed_and_removed() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, marks) = marks("change");
        assert_eq!(marks.list(), Ok(vec![]));
        marks.put(None, "gitlab.example.com/mr", "  Merge\nrequests ").unwrap();
        marks.put(None, "localhost:3000", "").unwrap();
        // The same address again is no second card.
        marks.put(None, "http://localhost:3000", "Shop").unwrap();
        let list = marks.list().unwrap();
        assert_eq!(shown(&list), [("https://gitlab.example.com/mr", "Merge requests"), ("http://localhost:3000", "Shop")]);
        assert_eq!(std::fs::metadata(&marks.path).unwrap().permissions().mode() & 0o777, 0o600);

        // Changed in its place, also to an address another one has.
        let list = marks.put(Some("https://gitlab.example.com/mr"), "https://gitlab.example.com/", "GitLab").unwrap();
        assert_eq!(shown(&list), [("https://gitlab.example.com/", "GitLab"), ("http://localhost:3000", "Shop")]);
        let list = marks.put(Some("http://localhost:3000"), "https://gitlab.example.com/", "Work").unwrap();
        assert_eq!(shown(&list), [("https://gitlab.example.com/", "Work")]);
        assert_eq!(marks.remove("https://gitlab.example.com/"), Ok(vec![]));
        assert_eq!(marks.list(), Ok(vec![]));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_web_addresses_are_kept_and_only_so_many() {
        let (dir, marks) = marks("limits");
        for typed in ["", "javascript:alert(1)", "file:///etc/hosts", "how do I exit vim"] {
            assert!(marks.put(None, typed, "x").is_err(), "{typed}");
        }
        for i in 0..MOST {
            marks.put(None, &format!("https://example.com/{i}"), &"n".repeat(300)).unwrap();
        }
        assert_eq!(marks.list().unwrap()[0].title.len(), LONGEST_TITLE);
        assert!(marks.put(None, "https://example.com/more", "").unwrap_err().contains("the most"));
        // One that is there can still be changed.
        assert!(marks.put(Some("https://example.com/3"), "https://example.com/three", "").is_ok());
        // Written by hand: what is no web address is left out.
        std::fs::write(&marks.path, r#"[{"url":"javascript:alert(1)","title":"x"},{"url":"example.com"},7]"#).unwrap();
        assert_eq!(shown(&marks.list().unwrap()), [("https://example.com", "example.com")]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_damaged_file_is_said_and_not_written_over() {
        let (dir, marks) = marks("damaged");
        std::fs::write(&marks.path, "[{").unwrap();
        assert!(marks.list().unwrap_err().contains("could not be read"));
        assert!(marks.put(None, "https://example.com", "x").is_err());
        assert!(marks.remove("https://example.com").is_err());
        assert_eq!(std::fs::read_to_string(&marks.path).unwrap(), "[{");
        let _ = std::fs::remove_dir_all(dir);
    }
}
