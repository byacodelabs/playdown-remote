//! The browser of the phone app: web pages over this computer's network.
//!
//! The app shows pages itself, but every connection a page needs is made from
//! here, so it reaches what this computer reaches: a VPN, a site that only
//! answers inside the office, a server on `localhost`. Names are looked up
//! here as well, with this computer's DNS. When its network settings name a
//! proxy, that is used, as a browser here would (`proxy.rs`).
//!
//! One WebSocket is one TCP connection: `GET /tunnel?dt=<token>&to=<host:port>`,
//! with `&plain=1` when it carries one `http://` request.
//! The connection is made first, so the answer to the upgrade already says
//! whether it worked. After it, binary messages are the bytes, both ways, and
//! either side closing ends it. What goes through is not looked at: with an
//! `https://` page it is TLS between the phone and the site.
//!
//! Only for a paired app that may do everything. Such an app can type in a
//! terminal, so this opens nothing it could not reach already. A device that
//! may look only is refused, and so is a browser: it has no `dt`.

use crate::proxy::{self, Server, Way};
use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket};
use axum::http::StatusCode;
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::broadcast;
use tokio::task::JoinSet;

/// Connections open at once, for all apps together. A browser keeps to about
/// 32 through one proxy, plus the WebSockets of its pages. Each takes two
/// files here, and a program started from the macOS desktop gets 256.
pub const MOST: usize = 96;
/// Looking up the name and connecting, together.
const CONNECT_WITHIN: Duration = Duration::from_secs(15);
/// A proxy that is gone must leave time for the next way.
const PROXY_WITHIN: Duration = Duration::from_secs(5);
/// The next address of a name is tried when the one before has not answered
/// within this, without giving up on it: a VPN often leaves IPv6 dead.
const NEXT_ADDRESS_AFTER: Duration = Duration::from_millis(300);
/// Something is sent this often, so the system notices a phone that is gone.
const PING_EVERY: Duration = Duration::from_secs(60);
const CHUNK: usize = 32 * 1024;

/// `host:port` or `[v6]:port`, taken apart. `None` when it is not one.
pub fn target(to: &str) -> Option<(String, u16)> {
    let (host, port) = to.rsplit_once(':')?;
    let port: u16 = port.parse().ok().filter(|p| *p != 0)?;
    let host = match host.strip_prefix('[') {
        Some(v6) => {
            let v6 = v6.strip_suffix(']')?;
            v6.parse::<std::net::Ipv6Addr>().ok()?;
            v6
        }
        None => host,
    };
    let named = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_');
    let ok = !host.is_empty()
        && host.len() <= 253
        && (host.chars().all(named) || host.parse::<std::net::Ipv6Addr>().is_ok());
    ok.then(|| (host.to_string(), port))
}

/// A connection that is up.
#[derive(Debug)]
pub struct Site {
    stream: TcpStream,
    /// An HTTP proxy takes an `http://` request as it is, but with the whole
    /// address in its first line: what to put in.
    whole: Option<Whole>,
}

#[derive(Debug)]
struct Whole {
    /// `http://host:port`
    origin: String,
    /// `Proxy-Authorization: …\r\n`, or nothing.
    login: String,
}

/// Connect from this computer, the way its network settings say. The status
/// says why it did not work: 404 no such name here, 504 nothing answered in
/// time, 407 the proxy wants a password, 502 refused or no way there.
pub async fn connect(host: &str, port: u16, plain: bool) -> Result<Site, StatusCode> {
    let made = async { connect_by(proxy::ways(host, port, plain).await, host, port, plain).await };
    tokio::time::timeout(CONNECT_WITHIN, made).await.unwrap_or(Err(StatusCode::GATEWAY_TIMEOUT))
}

async fn connect_by(ways: Vec<Way>, host: &str, port: u16, plain: bool) -> Result<Site, StatusCode> {
    let mut why = StatusCode::BAD_GATEWAY;
    for way in ways {
        let got = match &way {
            Way::Direct => dial(host, port).await.map(|stream| Site { stream, whole: None }),
            Way::Http(server) => by_http(server, host, port, plain).await,
            Way::Socks(server) => by_socks(server, host, port).await.map(|stream| Site { stream, whole: None }),
        };
        match got {
            Ok(site) => return Ok(site),
            Err(e) => why = e,
        }
    }
    Err(why)
}

async fn dial(host: &str, port: u16) -> Result<TcpStream, StatusCode> {
    let found = tokio::net::lookup_host((host, port)).await.map_err(|_| StatusCode::NOT_FOUND)?;
    let stream = first_to_answer(found.collect()).await?;
    let _ = stream.set_nodelay(true);
    Ok(stream)
}

/// The proxy itself. Its name not being known says nothing about the site's.
async fn dial_proxy(server: &Server) -> Result<TcpStream, StatusCode> {
    let dialed = tokio::time::timeout(PROXY_WITHIN, dial(&server.host, server.port)).await;
    dialed.unwrap_or(Err(StatusCode::GATEWAY_TIMEOUT)).map_err(|e| if e == StatusCode::NOT_FOUND { StatusCode::BAD_GATEWAY } else { e })
}

fn authority(host: &str, port: u16) -> String {
    if host.contains(':') { format!("[{host}]:{port}") } else { format!("{host}:{port}") }
}

async fn by_http(server: &Server, host: &str, port: u16, plain: bool) -> Result<Site, StatusCode> {
    let mut stream = dial_proxy(server).await?;
    let login = match &server.login {
        Some(l) => format!("Proxy-Authorization: Basic {}\r\n", base64::engine::general_purpose::STANDARD.encode(l)),
        None => String::new(),
    };
    let to = authority(host, port);
    if plain {
        // Many proxies open a way through to port 443 only.
        return Ok(Site { stream, whole: Some(Whole { origin: format!("http://{}", to.strip_suffix(":80").unwrap_or(&to)), login }) });
    }
    let ask = format!("CONNECT {to} HTTP/1.1\r\nHost: {to}\r\n{login}\r\n");
    stream.write_all(ask.as_bytes()).await.map_err(|_| StatusCode::BAD_GATEWAY)?;
    // Byte by byte: what follows the answer is the site's.
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() > 16 * 1024 {
            return Err(StatusCode::BAD_GATEWAY);
        }
        head.push(stream.read_u8().await.map_err(|_| StatusCode::BAD_GATEWAY)?);
    }
    let status = std::str::from_utf8(&head).ok().and_then(|h| h.split(' ').nth(1)).and_then(|s| s.parse::<u16>().ok());
    match status {
        Some(200..=299) => Ok(Site { stream, whole: None }),
        Some(407) => Err(StatusCode::PROXY_AUTHENTICATION_REQUIRED),
        Some(504) => Err(StatusCode::GATEWAY_TIMEOUT),
        _ => Err(StatusCode::BAD_GATEWAY),
    }
}

/// SOCKS 5 (RFC 1928); the proxy looks the name up.
async fn by_socks(server: &Server, host: &str, port: u16) -> Result<TcpStream, StatusCode> {
    let mut s = dial_proxy(server).await?;
    let talk = async {
        let login = server.login.as_deref().map(|l| l.split_once(':').unwrap_or((l, "")));
        let login = login.filter(|(u, p)| u.len() < 256 && p.len() < 256);
        let hello: &[u8] = if login.is_some() { &[5, 2, 0, 2] } else { &[5, 1, 0] };
        s.write_all(hello).await?;
        let mut two = [0u8; 2];
        s.read_exact(&mut two).await?;
        match (two, login) {
            ([5, 0], _) => {}
            ([5, 2], Some((user, password))) => {
                let mut ask = vec![1, user.len() as u8];
                ask.extend(user.as_bytes());
                ask.push(password.len() as u8);
                ask.extend(password.as_bytes());
                s.write_all(&ask).await?;
                s.read_exact(&mut two).await?;
                if two[1] != 0 {
                    return Ok(Err(StatusCode::PROXY_AUTHENTICATION_REQUIRED));
                }
            }
            ([5, 0xff], _) => return Ok(Err(StatusCode::PROXY_AUTHENTICATION_REQUIRED)),
            _ => return Ok(Err(StatusCode::BAD_GATEWAY)),
        }
        let mut ask = vec![5, 1, 0];
        match host.parse::<std::net::IpAddr>() {
            Ok(std::net::IpAddr::V4(ip)) => {
                ask.push(1);
                ask.extend(ip.octets());
            }
            Ok(std::net::IpAddr::V6(ip)) => {
                ask.push(4);
                ask.extend(ip.octets());
            }
            Err(_) => {
                ask.extend([3, host.len() as u8]); // at most 253, see `target`
                ask.extend(host.as_bytes());
            }
        }
        ask.extend(port.to_be_bytes());
        s.write_all(&ask).await?;
        let mut head = [0u8; 4];
        s.read_exact(&mut head).await?;
        if head[1] != 0 {
            return Ok(Err(StatusCode::BAD_GATEWAY));
        }
        // The address it uses there, which nobody needs.
        let rest = match head[3] {
            1 => 4,
            4 => 16,
            _ => s.read_u8().await? as usize,
        } + 2;
        s.read_exact(&mut vec![0u8; rest]).await?;
        Ok::<_, std::io::Error>(Ok(()))
    };
    talk.await.unwrap_or(Err(StatusCode::BAD_GATEWAY))?;
    Ok(s)
}

impl Whole {
    /// The start of a request, once its first line is there: `None` before.
    fn fill(&self, start: &[u8]) -> Option<Vec<u8>> {
        let end = start.windows(2).position(|w| w == b"\r\n")? + 2;
        let path = start[..end].iter().position(|b| *b == b' ')? + 1;
        // Already whole, or `OPTIONS *`.
        let origin: &[u8] = if start[path] == b'/' { self.origin.as_bytes() } else { b"" };
        Some([&start[..path], origin, &start[path..end], self.login.as_bytes(), &start[end..]].concat())
    }
}

async fn first_to_answer(addrs: Vec<SocketAddr>) -> Result<TcpStream, StatusCode> {
    if addrs.is_empty() {
        return Err(StatusCode::NOT_FOUND);
    }
    let mut waiting = addrs.into_iter();
    let mut trying = JoinSet::new();
    let mut timed_out = false;
    loop {
        let more = match waiting.next() {
            Some(addr) => {
                trying.spawn(TcpStream::connect(addr));
                true
            }
            None => false,
        };
        if !more && trying.is_empty() {
            return Err(if timed_out { StatusCode::GATEWAY_TIMEOUT } else { StatusCode::BAD_GATEWAY });
        }
        tokio::select! {
            Some(done) = trying.join_next() => match done {
                Ok(Ok(stream)) => return Ok(stream), // the others are dropped with the set
                Ok(Err(e)) => timed_out |= e.kind() == std::io::ErrorKind::TimedOut,
                Err(_) => {}
            },
            _ = tokio::time::sleep(NEXT_ADDRESS_AFTER), if waiting.len() > 0 => {}
        }
    }
}

/// Pass the bytes until either side ends it, or until the device `id` is
/// removed or may only look from now on.
///
/// The two directions wait for each other's reader, never for one another: a
/// phone that does not take more for now (a paused video) holds the site back
/// and nothing else.
pub async fn relay(socket: WebSocket, site: Site, id: String, mut removals: broadcast::Receiver<String>) {
    let (mut to_phone, mut from_phone) = socket.split();
    let Site { stream, mut whole } = site;
    let (mut from_site, mut to_site) = stream.into_split();

    let down = async {
        let mut buf = vec![0u8; CHUNK];
        let mut ping = tokio::time::interval(PING_EVERY);
        ping.tick().await; // the first one is due at once
        loop {
            let message = tokio::select! {
                read = from_site.read(&mut buf) => match read {
                    Ok(0) | Err(_) => break,
                    Ok(n) => Message::Binary(Bytes::copy_from_slice(&buf[..n])),
                },
                _ = ping.tick() => Message::Ping(Bytes::new()),
            };
            if to_phone.send(message).await.is_err() {
                return;
            }
        }
        // Everything the site sent is out before the goodbye.
        let _ = to_phone.close().await;
    };
    let up = async {
        let mut start = Vec::new();
        while let Some(Ok(message)) = from_phone.next().await {
            match message {
                Message::Binary(mut bytes) => {
                    if let Some(w) = &whole {
                        start.extend_from_slice(&bytes);
                        bytes = match w.fill(&start) {
                            Some(filled) => filled.into(),
                            None if start.len() > 64 * 1024 => break, // no request
                            None => continue,
                        };
                        whole = None;
                    }
                    if to_site.write_all(&bytes).await.is_err() {
                        // The site takes no more, but its answer may still be
                        // on the way ("too large"): `down` ends this.
                        std::future::pending::<()>().await;
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
    };
    let cut = async {
        loop {
            match removals.recv().await {
                Ok(gone) if gone != id => {}
                // This device; or so many at once that some were missed.
                _ => break,
            }
        }
    };
    let site_ended = tokio::select! {
        _ = down => true,
        _ = up => false,
        _ = cut => false,
    };
    if site_ended {
        // Bytes left unread when a socket closes reset the connection, and
        // the end of the page could be lost with it: take what still comes
        // until the phone closes too.
        let rest = async { while let Some(Ok(_)) = from_phone.next().await {} };
        let _ = tokio::time::timeout(Duration::from_secs(5), rest).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_target_is_a_host_and_a_port() {
        let ok = |to: &str, host: &str, port| assert_eq!(target(to), Some((host.to_string(), port)), "{to:?}");
        ok("intranet.corp:443", "intranet.corp", 443);
        ok("localhost:3000", "localhost", 3000);
        ok("10.1.2.3:80", "10.1.2.3", 80);
        ok("[::1]:8080", "::1", 8080);
        ok("my_host:1", "my_host", 1);
        for bad in ["", "host", "host:", ":80", "host:0", "host:65536", "host:-1", "a b:80", "a/b:80", "[::1:80", "[x]:80", "a\r\nb:80", "u@h:80"] {
            assert_eq!(target(bad), None, "{bad:?}");
        }
        assert_eq!(target(&format!("{}:80", "a".repeat(254))), None);
    }

    /// A proxy that notes what it is asked, answers `says`, then echoes.
    async fn fake(reads: Vec<usize>, says: &'static [&'static [u8]]) -> (Server, tokio::task::JoinHandle<Vec<u8>>) {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let asked = tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            let mut all = vec![];
            for (n, say) in reads.into_iter().zip(says) {
                let mut buf = vec![0; n];
                s.read_exact(&mut buf).await.unwrap();
                all.extend(buf);
                s.write_all(say).await.unwrap();
            }
            all
        });
        (Server { host: "127.0.0.1".into(), port, login: None }, asked)
    }

    #[tokio::test]
    async fn through_an_http_proxy() {
        const ASK: &str = "CONNECT a.corp:443 HTTP/1.1\r\nHost: a.corp:443\r\n\r\n";
        let (server, asked) = fake(vec![ASK.len()], &[b"HTTP/1.1 200 OK\r\nX: y\r\n\r\nhi"]).await;
        let mut site = connect_by(vec![Way::Http(server)], "a.corp", 443, false).await.unwrap();
        assert_eq!(asked.await.unwrap(), ASK.as_bytes());
        let mut rest = String::new();
        site.stream.read_to_string(&mut rest).await.unwrap();
        assert_eq!(rest, "hi", "what follows is the site's");

        let (server, _asked) = fake(vec![ASK.len()], &[b"HTTP/1.1 407 No\r\n\r\n"]).await;
        assert_eq!(connect_by(vec![Way::Http(server)], "a.corp", 443, false).await.unwrap_err(), StatusCode::PROXY_AUTHENTICATION_REQUIRED);
    }

    #[test]
    fn an_http_page_is_asked_of_the_proxy_with_its_whole_address() {
        let w = Whole { origin: "http://a.corp:8080".into(), login: "Proxy-Authorization: Basic eA==\r\n".into() };
        assert_eq!(w.fill(b"GET /x HTT"), None);
        let filled = w.fill(b"GET /x?u=/y HTTP/1.1\r\nHost: a\r\n\r\nbody").unwrap();
        assert_eq!(filled, b"GET http://a.corp:8080/x?u=/y HTTP/1.1\r\nProxy-Authorization: Basic eA==\r\nHost: a\r\n\r\nbody");
    }

    #[tokio::test]
    async fn through_a_socks_proxy() {
        let (server, asked) = fake(vec![3, 13], &[&[5, 0], &[5, 0, 0, 1, 0, 0, 0, 0, 0, 0, b'h', b'i']]).await;
        let mut site = connect_by(vec![Way::Socks(server)], "a.corp", 443, false).await.unwrap();
        assert_eq!(asked.await.unwrap(), [&[5u8, 1, 0, 5, 1, 0, 3, 6][..], b"a.corp", &[1, 187]].concat());
        let mut rest = String::new();
        site.stream.read_to_string(&mut rest).await.unwrap();
        assert_eq!(rest, "hi");
    }

    #[tokio::test]
    async fn the_next_way_when_a_proxy_is_gone() {
        let up = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gone = Server { host: "127.0.0.1".into(), port: 1, login: None };
        let port = up.local_addr().unwrap().port();
        assert!(connect_by(vec![Way::Http(gone.clone()), Way::Direct], "127.0.0.1", port, true).await.is_ok());
        assert_eq!(connect_by(vec![Way::Http(gone)], "127.0.0.1", port, true).await.unwrap_err(), StatusCode::BAD_GATEWAY);
    }

    #[tokio::test]
    async fn an_address_that_refuses_does_not_stop_the_next_one() {
        let up = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed = {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            l.local_addr().unwrap()
        };
        let got = first_to_answer(vec![closed, up.local_addr().unwrap()]).await.unwrap();
        assert_eq!(got.peer_addr().unwrap(), up.local_addr().unwrap());
        assert_eq!(first_to_answer(vec![closed]).await.unwrap_err(), StatusCode::BAD_GATEWAY);
        assert_eq!(first_to_answer(vec![]).await.unwrap_err(), StatusCode::NOT_FOUND);
    }
}
