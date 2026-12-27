//! A file of this computer, for an app to keep on the phone:
//! `GET /file?dt=<token>&path=<full path>`.
//!
//! Read from the disk here and sent as it is read, so any size works and
//! Playdown is not asked: its `rpc` answers carry a whole file in one line of
//! text. A download that broke off goes on where it stopped (`Range`, with
//! `If-Range` so two versions of a file are never glued together).
//!
//! What a device may read is the same as through `rpc`: everything for an app
//! that may do everything, and for one that may look only the folders that
//! are open in Playdown, by where a path really leads.

use axum::body::{Body, Bytes};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::{broadcast, OwnedSemaphorePermit};

/// Files sent at once, for all apps together.
pub const MOST: usize = 16;
const CHUNK: usize = 128 * 1024;
/// The words `rpc` has for it; the same whether the path exists or not.
const OUTSIDE: &str = "outside the folders open in Playdown";

/// The folders open in Playdown, from its last `workspaces` line.
pub fn open_folders(line: Option<&str>) -> Vec<String> {
    let all: serde_json::Value = line.and_then(|l| serde_json::from_str(l).ok()).unwrap_or_default();
    let rows = all["workspaces"].as_array().cloned().unwrap_or_default();
    rows.iter().filter_map(|w| w["root"].as_str()).filter(|r| !r.is_empty()).map(str::to_string).collect()
}

/// The file (or folder) to read. `only`: the folders it has to be in.
pub async fn allowed(path: &str, only: Option<&[String]>) -> Result<PathBuf, (StatusCode, &'static str)> {
    if !Path::new(path).is_absolute() {
        return Err((StatusCode::BAD_REQUEST, "not a full path"));
    }
    let real = tokio::fs::canonicalize(path).await;
    if let Some(folders) = only {
        let Ok(real) = &real else { return Err((StatusCode::FORBIDDEN, OUTSIDE)) };
        let mut inside = false;
        for f in folders {
            inside |= tokio::fs::canonicalize(f).await.is_ok_and(|f| real.starts_with(f));
        }
        if !inside {
            return Err((StatusCode::FORBIDDEN, OUTSIDE));
        }
    }
    real.map_err(|e| why(&e))
}

fn why(e: &std::io::Error) -> (StatusCode, &'static str) {
    match e.kind() {
        std::io::ErrorKind::PermissionDenied => (StatusCode::FORBIDDEN, "this computer does not let Playdown read it"),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => (StatusCode::NOT_FOUND, "no such file"),
        _ => (StatusCode::INTERNAL_SERVER_ERROR, "could not read it"),
    }
}

/// `bytes=<from>-`: where to go on. Any other range gets the whole file.
fn from_byte(headers: &HeaderMap, tag: &str) -> Option<u64> {
    let same = headers.get(header::IF_RANGE).is_none_or(|v| v.as_bytes() == tag.as_bytes());
    let from = headers.get(header::RANGE)?.to_str().ok()?.strip_prefix("bytes=")?.strip_suffix('-')?;
    from.parse().ok().filter(|_| same)
}

/// The answer. Cut when `device` is removed or its access changes.
pub async fn send(
    path: &str,
    only: Option<&[String]>,
    headers: &HeaderMap,
    room: OwnedSemaphorePermit,
    device: String,
    removals: broadcast::Receiver<String>,
) -> Response {
    let opened = async {
        let real = allowed(path, only).await?;
        // Not waiting: a pipe nobody writes to would hold this for ever.
        let file = tokio::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(&real).await;
        let file = file.map_err(|e| why(&e))?;
        let meta = file.metadata().await.map_err(|e| why(&e))?;
        if !meta.is_file() {
            return Err((StatusCode::BAD_REQUEST, "not a file"));
        }
        Ok((file, meta))
    };
    let (mut file, meta) = match opened.await {
        Ok(f) => f,
        Err(no) => return no.into_response(),
    };
    let size = meta.len();
    let changed = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
    let tag = format!("\"{size:x}-{changed:x}\"");
    let from = from_byte(headers, &tag);
    if from.is_some_and(|f| f > size) {
        return (StatusCode::RANGE_NOT_SATISFIABLE, [(header::CONTENT_RANGE, format!("bytes */{size}"))]).into_response();
    }
    let start = from.unwrap_or(0);
    if start > 0 && file.seek(SeekFrom::Start(start)).await.is_err() {
        return (StatusCode::INTERNAL_SERVER_ERROR, "could not read it").into_response();
    }
    let body = Body::from_stream(futures_util::stream::unfold(
        Some(Sending { file, left: size - start, device, removals, _room: room }),
        |s| async { s?.next().await },
    ));
    let mut res = Response::builder()
        .status(if from.is_some() { StatusCode::PARTIAL_CONTENT } else { StatusCode::OK })
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_LENGTH, size - start)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::ETAG, &tag);
    if from.is_some() {
        // Nothing left has no last byte to name.
        let last = size.saturating_sub(1).max(start);
        res = res.header(header::CONTENT_RANGE, format!("bytes {start}-{last}/{size}"));
    }
    res.body(body).unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

struct Sending {
    file: tokio::fs::File,
    left: u64,
    device: String,
    removals: broadcast::Receiver<String>,
    _room: OwnedSemaphorePermit,
}

impl Sending {
    /// The next piece. An error breaks the connection off, so the phone does
    /// not take what it has for the whole file.
    async fn next(mut self) -> Option<(std::io::Result<Bytes>, Option<Self>)> {
        if self.left == 0 {
            return None;
        }
        loop {
            match self.removals.try_recv() {
                Ok(gone) if gone != self.device => {}
                Err(broadcast::error::TryRecvError::Empty) => break,
                // This device; or so many at once that some were missed.
                _ => return Some((Err(std::io::Error::other("no longer allowed")), None)),
            }
        }
        let mut buf = vec![0u8; self.left.min(CHUNK as u64) as usize];
        match self.file.read(&mut buf).await {
            // Shorter than it was a moment ago.
            Ok(0) => Some((Err(std::io::ErrorKind::UnexpectedEof.into()), None)),
            Ok(n) => {
                buf.truncate(n);
                self.left -= n as u64;
                Some((Ok(buf.into()), Some(self)))
            }
            Err(e) => Some((Err(e), None)),
        }
    }
}
