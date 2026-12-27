//! Every file of a project folder, for an app that keeps a copy of it:
//! `GET /files?dt=<token>&root=<full path>`.
//!
//! What git ignores is left out, and so are `.git` and the folders Playdown's
//! own file tree leaves out. A folder that is in no repository is walked, and
//! repositories inside it are asked one by one.
//!
//! Each file comes with its size and when it was written, in nanoseconds:
//! together the version of a file, the same as in the ETag of `GET /file` and
//! in Playdown's own stamps. An app gets only what differs from what it has.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Lists made at once, for all apps together.
pub const MOST: usize = 2;
/// More than this is no project (a home folder, a disk).
const MOST_FILES: usize = 100_000;
/// Playdown's `SKIP_DIRS` (src-tauri/src/lib.rs): never shown in an app.
const SKIP: &[&str] = &["node_modules", ".git", "target", "dist", "build", ".svelte-kit", ".next", ".cache"];

#[derive(Debug, PartialEq)]
pub struct TooMany;

struct Found {
    /// Relative to the root, with `/`; size; written at.
    files: Vec<(String, u64, u64)>,
    /// Names that are not UTF-8: nothing can ask for them.
    skipped: usize,
    root: PathBuf,
}

/// The answer for `root` (a real path, a folder). Blocks.
pub fn list(root: &Path, most: Option<usize>) -> Result<Value, TooMany> {
    let most = most.unwrap_or(MOST_FILES);
    let mut found = Found { files: Vec::new(), skipped: 0, root: root.to_path_buf() };
    // Folders still to look into, relative to the root.
    let mut left = vec![PathBuf::new()];
    let mut looked = 0;
    while let Some(dir) = left.pop() {
        let top = dir.as_os_str().is_empty();
        let from_git = if in_repository(&root.join(&dir), top) { git_files(&root.join(&dir)) } else { None };
        // Nothing at all: the folder itself is ignored by a repository around it.
        let entries = match from_git.filter(|l| !l.is_empty()) {
            Some(l) => l,
            None => match std::fs::read_dir(root.join(&dir)) {
                Ok(d) => d.filter_map(|e| Some(PathBuf::from(e.ok()?.file_name()))).collect(),
                Err(_) => continue,
            },
        };
        for e in entries {
            looked += 1;
            // Mostly folders, or files that are all left out.
            if looked > most * 4 {
                return Err(TooMany);
            }
            if let Some(folder) = found.add(dir.join(e)) {
                left.push(folder);
            }
        }
        if found.files.len() > most {
            return Err(TooMany);
        }
    }
    // A file in the middle of a merge is in git's list three times.
    found.files.sort();
    found.files.dedup_by(|a, b| a.0 == b.0);
    let bytes: u64 = found.files.iter().map(|f| f.1).sum();
    Ok(json!({ "files": found.files, "bytes": bytes, "skipped": found.skipped }))
}

impl Found {
    /// Notes a file; gives a folder back, to look into.
    fn add(&mut self, rel: PathBuf) -> Option<PathBuf> {
        let full = self.root.join(&rel);
        // Deleted, but still in git's list.
        let mut meta = std::fs::symlink_metadata(&full).ok()?;
        if meta.is_symlink() {
            // Only to a file of this project; folders would come twice.
            let real = std::fs::canonicalize(&full).ok().filter(|r| r.starts_with(&self.root))?;
            meta = std::fs::metadata(real).ok().filter(|m| m.is_file())?;
        }
        let folders = if meta.is_dir() { Some(rel.as_path()) } else { rel.parent() };
        if folders.is_some_and(|p| p.components().any(|c| SKIP.iter().any(|s| c.as_os_str() == *s))) {
            return None;
        }
        if meta.is_dir() {
            return Some(rel);
        }
        if !meta.is_file() {
            return None;
        }
        let Some(name) = rel.to_str() else {
            self.skipped += 1;
            return None;
        };
        let at = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos() as u64);
        self.files.push((name.to_string(), meta.len(), at));
        None
    }
}

/// The home folder, or one around it: no project, and on a Mac a walk through
/// it goes into Desktop, Documents and Downloads, where the system stops to ask
/// the person at the computer. Both are real paths.
pub fn too_wide(root: &Path, home: Option<&Path>) -> bool {
    home.is_some_and(|h| h.starts_with(root))
}

/// Whether to ask git. Without one there it is not started at all: on a Mac
/// without the developer tools that would open a window asking to install them.
fn in_repository(dir: &Path, top: bool) -> bool {
    dir.ancestors().take(if top { usize::MAX } else { 1 }).any(|d| d.join(".git").exists())
}

/// Tracked and new files under `dir`, not the ignored ones. A repository
/// inside it is one entry, a folder. `None`: git could not say.
fn git_files(dir: &Path) -> Option<Vec<PathBuf>> {
    use std::os::unix::ffi::OsStrExt;
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        // A repository can name a program to run here.
        .args(["-c", "core.fsmonitor=false", "ls-files", "-z", "--cached", "--others", "--exclude-standard"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let names = out.stdout.split(|b| *b == 0).filter(|n| !n.is_empty());
    Some(names.map(|n| PathBuf::from(std::ffi::OsStr::from_bytes(n))).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git").arg("-C").arg(dir).args(args).output().unwrap().status.success();
        assert!(ok, "git {args:?}");
    }

    fn write(path: PathBuf, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn names(root: &Path) -> Vec<String> {
        let all = list(root, None).unwrap();
        all["files"].as_array().unwrap().iter().map(|f| f[0].as_str().unwrap().to_string()).collect()
    }

    #[test]
    fn a_project_is_listed_without_what_git_ignores() {
        let base = std::env::temp_dir().join(format!("playdown-remote-test-list-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let repo = base.join("repo");
        write(repo.join(".gitignore"), "secret.env\nout/\n");
        write(repo.join("a b+é.txt"), "hello");
        write(repo.join("gone.txt"), "x");
        write(repo.join("sub/kept.txt"), "one");
        write(repo.join("secret.env"), "s");
        write(repo.join("out/big.bin"), "s");
        write(repo.join("node_modules/x/index.js"), "s");
        write(repo.join("inner/file.txt"), "own repository");
        write(repo.join("inner/skip.log"), "s");
        write(repo.join("inner/.gitignore"), "*.log");
        write(base.join("outside.txt"), "o");
        git(&repo, &["init", "-q"]);
        git(&repo.join("inner"), &["init", "-q"]);
        git(&repo, &["add", "gone.txt", "sub"]);
        std::fs::remove_file(repo.join("gone.txt")).unwrap();
        std::os::unix::fs::symlink(repo.join("sub/kept.txt"), repo.join("link.txt")).unwrap();
        std::os::unix::fs::symlink(base.join("outside.txt"), repo.join("out.txt")).unwrap();
        std::os::unix::fs::symlink(repo.join("sub"), repo.join("sub2")).unwrap();
        let repo = repo.canonicalize().unwrap();
        let base = base.canonicalize().unwrap();

        let all = [".gitignore", "a b+é.txt", "inner/.gitignore", "inner/file.txt", "link.txt", "sub/kept.txt"];
        assert_eq!(names(&repo), all);
        assert_eq!(names(&repo.join("sub")), ["kept.txt"]);
        // An ignored folder asked for by name is meant.
        assert_eq!(names(&repo.join("out")), ["big.bin"]);
        // In no repository: walked, the ones inside still asked.
        let mut from_above: Vec<_> = all.iter().map(|n| format!("repo/{n}")).collect();
        from_above.insert(0, "outside.txt".into());
        // From here that link stays inside.
        from_above.push("repo/out.txt".into());
        from_above.sort();
        assert_eq!(names(&base), from_above);

        let v = list(&repo, None).unwrap();
        let first = &v["files"][1];
        let meta = std::fs::metadata(repo.join("a b+é.txt")).unwrap();
        let at = meta.modified().unwrap().duration_since(UNIX_EPOCH).unwrap().as_nanos() as u64;
        assert_eq!((&first[1], &first[2]), (&json!(5), &json!(at)));
        assert_eq!(v["bytes"].as_u64().unwrap(), v["files"].as_array().unwrap().iter().map(|f| f[1].as_u64().unwrap()).sum::<u64>());
        assert_eq!(list(&repo, Some(3)), Err(TooMany));
        let _ = std::fs::remove_dir_all(&base);
    }
}
