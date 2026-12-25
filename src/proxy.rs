//! How this computer goes out to a site: directly, or through the proxy its
//! network settings name. The app's browser (`tunnel.rs`) goes the same way a
//! browser here would.
//!
//! macOS: the system's settings, asked for every connection, so a VPN that
//! brings a proxy of its own counts as soon as it is up. CFNetwork applies
//! them: proxies by kind, the list of exceptions, a configuration file (PAC).
//! Elsewhere: `http_proxy`, `https_proxy`, `all_proxy` and `no_proxy`.

/// One way to a site. More than one: the next when the one before is dead.
#[derive(Clone, Debug, PartialEq)]
pub enum Way {
    Direct,
    Http(Server),
    Socks(Server),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Server {
    pub host: String,
    pub port: u16,
    /// `user:password`, when the setting carries it.
    pub login: Option<String>,
}

/// The ways to `host`, best first, never empty. `plain`: an `http://` page.
pub async fn ways(host: &str, port: u16, plain: bool) -> Vec<Way> {
    // As browsers do: this computer itself is never asked of a proxy.
    if is_here(host) {
        return vec![Way::Direct];
    }
    #[cfg(test)]
    if let Some((_, way)) = tests::SET.lock().unwrap().iter().find(|(h, _)| h == host) {
        return vec![way.clone()];
    }
    let host = host.to_string();
    let found = tokio::task::spawn_blocking(move || system::ways(&host, port, plain)).await.unwrap_or_default();
    if found.is_empty() { vec![Way::Direct] } else { found }
}

fn is_here(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    host == "localhost" || host.ends_with(".localhost") || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

#[cfg(target_os = "macos")]
mod system {
    use super::{Server, Way};
    use std::collections::HashMap;
    use std::ffi::{c_char, c_void, CString};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    type Ref = *const c_void;
    type Done = extern "C" fn(*mut c_void, Ref, Ref);

    #[repr(C)]
    struct Context {
        version: isize,
        info: *mut c_void,
        retain: Ref,
        release: Ref,
        describe: Ref,
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFRunLoopDefaultMode: Ref;
        fn CFRelease(r: Ref);
        fn CFEqual(a: Ref, b: Ref) -> u8;
        fn CFArrayGetCount(a: Ref) -> isize;
        fn CFArrayGetValueAtIndex(a: Ref, i: isize) -> Ref;
        fn CFDictionaryGetValue(d: Ref, key: Ref) -> Ref;
        fn CFStringCreateWithCString(alloc: Ref, s: *const c_char, encoding: u32) -> Ref;
        fn CFStringGetCString(s: Ref, buf: *mut c_char, len: isize, encoding: u32) -> u8;
        fn CFNumberGetValue(n: Ref, kind: isize, out: *mut c_void) -> u8;
        fn CFURLCreateWithString(alloc: Ref, s: Ref, base: Ref) -> Ref;
        fn CFURLGetString(url: Ref) -> Ref;
        fn CFRunLoopGetCurrent() -> Ref;
        fn CFRunLoopAddSource(l: Ref, source: Ref, mode: Ref);
        fn CFRunLoopRunInMode(mode: Ref, secs: f64, one: u8) -> i32;
        fn CFRunLoopStop(l: Ref);
        fn CFRunLoopSourceInvalidate(source: Ref);
    }

    #[link(name = "CFNetwork", kind = "framework")]
    extern "C" {
        static kCFProxyTypeKey: Ref;
        static kCFProxyHostNameKey: Ref;
        static kCFProxyPortNumberKey: Ref;
        static kCFProxyAutoConfigurationURLKey: Ref;
        static kCFProxyTypeNone: Ref;
        static kCFProxyTypeHTTP: Ref;
        static kCFProxyTypeHTTPS: Ref;
        static kCFProxyTypeSOCKS: Ref;
        static kCFProxyTypeAutoConfigurationURL: Ref;
        fn CFNetworkCopySystemProxySettings() -> Ref;
        fn CFNetworkCopyProxiesForURL(url: Ref, settings: Ref) -> Ref;
        fn CFNetworkExecuteProxyAutoConfigurationURL(pac: Ref, target: Ref, done: Done, context: *mut Context) -> Ref;
    }

    const UTF8: u32 = 0x0800_0100;
    const INT: isize = 9; // kCFNumberIntType
    /// Loading and running a configuration file.
    const FILE_WITHIN: f64 = 8.0;
    /// What it said is kept this long: a page opens many connections at once.
    const FILE_KEPT: Duration = Duration::from_secs(30);

    /// Something we own a count of.
    struct Owned(Ref);
    impl Owned {
        fn new(r: Ref) -> Option<Owned> {
            (!r.is_null()).then_some(Owned(r))
        }
    }
    impl Drop for Owned {
        fn drop(&mut self) {
            unsafe { CFRelease(self.0) }
        }
    }

    fn string(s: &str) -> Option<Owned> {
        let c = CString::new(s).ok()?;
        Owned::new(unsafe { CFStringCreateWithCString(std::ptr::null(), c.as_ptr(), UTF8) })
    }

    fn url(s: &str) -> Option<Owned> {
        let s = string(s)?;
        Owned::new(unsafe { CFURLCreateWithString(std::ptr::null(), s.0, std::ptr::null()) })
    }

    fn text(s: Ref) -> Option<String> {
        if s.is_null() {
            return None;
        }
        let mut buf = [0u8; 2048];
        if unsafe { CFStringGetCString(s, buf.as_mut_ptr().cast(), buf.len() as isize, UTF8) } == 0 {
            return None;
        }
        let end = buf.iter().position(|b| *b == 0)?;
        String::from_utf8(buf[..end].to_vec()).ok()
    }

    pub fn ways(host: &str, port: u16, plain: bool) -> Vec<Way> {
        match Owned::new(unsafe { CFNetworkCopySystemProxySettings() }) {
            Some(settings) => ways_with(settings.0, host, port, plain),
            None => vec![],
        }
    }

    pub(super) fn ways_with(settings: Ref, host: &str, port: u16, plain: bool) -> Vec<Way> {
        let scheme = if plain { "http" } else { "https" };
        let host = if host.contains(':') { format!("[{host}]") } else { host.to_string() };
        let to = format!("{scheme}://{host}:{port}/");
        let Some(target) = url(&to) else { return vec![] };
        let Some(list) = Owned::new(unsafe { CFNetworkCopyProxiesForURL(target.0, settings) }) else { return vec![] };
        read(list.0, Some((&to, target.0)))
    }

    /// `target`: also run configuration files, for this address. What such a
    /// file answers names no further one.
    fn read(list: Ref, target: Option<(&str, Ref)>) -> Vec<Way> {
        let mut out = vec![];
        for i in 0..unsafe { CFArrayGetCount(list) } {
            unsafe {
                let one = CFArrayGetValueAtIndex(list, i);
                let kind = CFDictionaryGetValue(one, kCFProxyTypeKey);
                if kind.is_null() {
                    continue;
                }
                let is = |k: Ref| CFEqual(kind, k) != 0;
                if is(kCFProxyTypeNone) {
                    out.push(Way::Direct);
                } else if is(kCFProxyTypeHTTP) || is(kCFProxyTypeHTTPS) {
                    out.extend(server(one).map(Way::Http));
                } else if is(kCFProxyTypeSOCKS) {
                    out.extend(server(one).map(Way::Socks));
                } else if is(kCFProxyTypeAutoConfigurationURL) {
                    let file = CFDictionaryGetValue(one, kCFProxyAutoConfigurationURLKey);
                    if let (Some((to, target)), false) = (target, file.is_null()) {
                        let said = by_file(file, to, target);
                        if !said.is_empty() {
                            // Only what the file allows: the system lists
                            // "directly" behind it, for a file that is gone.
                            out.extend(said);
                            break;
                        }
                    }
                }
            }
        }
        out
    }

    unsafe fn server(one: Ref) -> Option<Server> {
        let host = text(CFDictionaryGetValue(one, kCFProxyHostNameKey)).filter(|h| !h.is_empty())?;
        let mut port: i32 = 0;
        let n = CFDictionaryGetValue(one, kCFProxyPortNumberKey);
        if n.is_null() || CFNumberGetValue(n, INT, (&mut port as *mut i32).cast()) == 0 {
            return None;
        }
        let port = u16::try_from(port).ok().filter(|p| *p != 0)?;
        Some(Server { host, port, login: None })
    }

    struct Answer {
        ways: Option<Vec<Way>>,
        run_loop: Ref,
    }

    extern "C" fn answered(info: *mut c_void, list: Ref, _error: Ref) {
        // SAFETY: `info` is the `Answer` of `by_file`, which waits for this on
        // the same thread and takes the source away before it returns.
        let answer = unsafe { &mut *info.cast::<Answer>() };
        answer.ways = Some(if list.is_null() { vec![] } else { read(list, None) });
        unsafe { CFRunLoopStop(answer.run_loop) };
    }

    fn by_file(file: Ref, to: &str, target: Ref) -> Vec<Way> {
        type Kept = HashMap<(String, String), (Instant, Vec<Way>)>;
        static KEPT: Mutex<Option<Kept>> = Mutex::new(None);
        let key = (text(unsafe { CFURLGetString(file) }).unwrap_or_default(), to.to_string());
        {
            let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
            let kept = kept.get_or_insert_with(HashMap::new);
            kept.retain(|_, (at, _)| at.elapsed() < FILE_KEPT);
            if let Some((_, ways)) = kept.get(&key) {
                return ways.clone();
            }
        }
        let mut answer = Answer { ways: None, run_loop: unsafe { CFRunLoopGetCurrent() } };
        let info: *mut Answer = &mut answer;
        let none = std::ptr::null();
        let mut context = Context { version: 0, info: info.cast(), retain: none, release: none, describe: none };
        unsafe {
            let Some(source) = Owned::new(CFNetworkExecuteProxyAutoConfigurationURL(file, target, answered, &mut context)) else {
                return vec![];
            };
            CFRunLoopAddSource((*info).run_loop, source.0, kCFRunLoopDefaultMode);
            CFRunLoopRunInMode(kCFRunLoopDefaultMode, FILE_WITHIN, 0);
            CFRunLoopSourceInvalidate(source.0);
        }
        // A file that can't be loaded: go directly, as browsers do.
        let Some(ways) = answer.ways else { return vec![] };
        if !ways.is_empty() {
            let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
            kept.get_or_insert_with(HashMap::new).insert(key, (Instant::now(), ways.clone()));
        }
        ways
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        extern "C" {
            fn CFDataCreate(alloc: Ref, bytes: *const u8, len: isize) -> Ref;
            fn CFPropertyListCreateWithData(alloc: Ref, data: Ref, options: usize, format: Ref, error: Ref) -> Ref;
        }

        /// Settings as the system hands them out; its own are not touched.
        fn with(settings: &str, host: &str, port: u16, plain: bool) -> Vec<Way> {
            let xml = format!("<?xml version=\"1.0\"?><plist version=\"1.0\"><dict>{settings}</dict></plist>");
            let none = std::ptr::null();
            let data = Owned::new(unsafe { CFDataCreate(none, xml.as_ptr(), xml.len() as isize) }).unwrap();
            let dict = Owned::new(unsafe { CFPropertyListCreateWithData(none, data.0, 0, none, none) }).unwrap();
            ways_with(dict.0, host, port, plain)
        }

        fn at(host: &str, port: u16) -> Server {
            Server { host: host.into(), port, login: None }
        }

        #[test]
        fn the_settings_of_the_system() {
            assert_eq!(with("", "a.corp", 443, false), [Way::Direct]);
            let both = "<key>HTTPEnable</key><integer>1</integer><key>HTTPProxy</key><string>web.corp</string><key>HTTPPort</key><integer>3128</integer>\
                <key>HTTPSEnable</key><integer>1</integer><key>HTTPSProxy</key><string>tls.corp</string><key>HTTPSPort</key><integer>3129</integer>\
                <key>ExceptionsList</key><array><string>*.inside.corp</string></array>";
            assert_eq!(with(both, "a.corp", 80, true)[0], Way::Http(at("web.corp", 3128)));
            assert_eq!(with(both, "a.corp", 8443, false)[0], Way::Http(at("tls.corp", 3129)));
            assert_eq!(with(both, "x.inside.corp", 443, false), [Way::Direct]);
            let socks = "<key>SOCKSEnable</key><integer>1</integer><key>SOCKSProxy</key><string>127.0.0.1</string><key>SOCKSPort</key><integer>1080</integer>";
            assert_eq!(with(socks, "a.corp", 443, false)[0], Way::Socks(at("127.0.0.1", 1080)));
        }

        #[test]
        fn a_configuration_file_decides_by_site() {
            use std::io::{Read, Write};
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = l.local_addr().unwrap().port();
            std::thread::spawn(move || {
                for s in l.incoming() {
                    let mut s = s.unwrap();
                    let _ = s.read(&mut [0u8; 4096]);
                    let js = "function FindProxyForURL(url, host) { return dnsDomainIs(host, '.corp') ? 'PROXY p.corp:8080; DIRECT' : 'DIRECT'; }";
                    let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: application/x-ns-proxy-autoconfig\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{js}", js.len());
                }
            });
            let set = format!("<key>ProxyAutoConfigEnable</key><integer>1</integer><key>ProxyAutoConfigURLString</key><string>http://127.0.0.1:{port}/p.pac</string>");
            assert_eq!(with(&set, "a.corp", 443, false), [Way::Http(at("p.corp", 8080)), Way::Direct]);
            assert_eq!(with(&set, "example.org", 443, false), [Way::Direct]);
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod system {
    use super::Way;

    pub fn ways(host: &str, port: u16, plain: bool) -> Vec<Way> {
        super::from_env(|k| std::env::var(k).or_else(|_| std::env::var(k.to_ascii_uppercase())).ok(), host, port, plain)
    }
}

#[cfg(any(test, not(target_os = "macos")))]
fn from_env(var: impl Fn(&str) -> Option<String>, host: &str, port: u16, plain: bool) -> Vec<Way> {
    let host = host.to_ascii_lowercase();
    let skipped = var("no_proxy").is_some_and(|list| {
        list.split(',').map(|e| e.trim().to_ascii_lowercase()).filter(|e| !e.is_empty()).any(|e| {
            let (name, only) = match e.rsplit_once(':') {
                Some((n, p)) if !n.contains(':') && p.parse::<u16>().is_ok() => (n.to_string(), p.parse().ok()),
                _ => (e, None),
            };
            let name = name.trim_start_matches('*').trim_start_matches('.');
            only.is_none_or(|p: u16| p == port) && (name.is_empty() || host == name || host.ends_with(&format!(".{name}")))
        })
    });
    if skipped {
        return vec![Way::Direct];
    }
    let set = var(if plain { "http_proxy" } else { "https_proxy" }).or_else(|| var("all_proxy"));
    set.and_then(|s| parse(&s)).into_iter().collect()
}

/// `http://user:password@host:port`, `socks5://host:port` or `host:port`.
#[cfg(any(test, not(target_os = "macos")))]
fn parse(s: &str) -> Option<Way> {
    let (scheme, rest) = s.trim().split_once("://").unwrap_or(("http", s.trim()));
    let rest = rest.split('/').next()?;
    let (login, at) = match rest.rsplit_once('@') {
        Some((l, at)) => (Some(l.to_string()), at),
        None => (None, rest),
    };
    let socks = scheme.starts_with("socks");
    let default = if socks { 1080 } else { 80 };
    let (host, port) = crate::tunnel::target(at).or_else(|| crate::tunnel::target(&format!("{at}:{default}")))?;
    let server = Server { host, port, login };
    match scheme {
        "http" => Some(Way::Http(server)),
        _ if socks => Some(Way::Socks(server)),
        _ => None,
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// The way to a host, for tests of what is built on this.
    pub static SET: std::sync::Mutex<Vec<(String, Way)>> = std::sync::Mutex::new(vec![]);

    #[tokio::test]
    async fn this_computer_is_reached_directly() {
        for here in ["localhost", "LOCALHOST.", "app.localhost", "127.0.0.1", "::1"] {
            assert_eq!(ways(here, 80, true).await, [Way::Direct], "{here}");
        }
    }

    #[test]
    fn the_settings_of_the_environment() {
        let env = |k: &str| match k {
            "https_proxy" => Some("http://me:pw@p.corp:3128/".to_string()),
            "all_proxy" => Some("socks5://s.corp".to_string()),
            "no_proxy" => Some("inside.corp, .dev.corp,one.corp:8443".to_string()),
            _ => None,
        };
        let http = Way::Http(Server { host: "p.corp".into(), port: 3128, login: Some("me:pw".into()) });
        let socks = Way::Socks(Server { host: "s.corp".into(), port: 1080, login: None });
        assert_eq!(from_env(env, "a.org", 443, false), std::slice::from_ref(&http));
        assert_eq!(from_env(env, "a.org", 80, true), [socks]);
        assert_eq!(from_env(env, "x.inside.corp", 443, false), [Way::Direct]);
        assert_eq!(from_env(env, "notinside.corp", 443, false), std::slice::from_ref(&http));
        assert_eq!(from_env(env, "one.corp", 8443, false), [Way::Direct]);
        assert_eq!(from_env(env, "one.corp", 443, false), [http]);
        assert_eq!(from_env(|_| None, "a.org", 443, false), []);
    }
}
