//! This computer's own addresses.
//!
//! They are read every few seconds for as long as the companion runs, so
//! reading them must not keep memory. On macOS that rules out
//! `local-ip-address`: it never frees the list the system hands it (8 KB or
//! more each time). On Linux it asks the kernel in another way, without that.

use std::net::IpAddr;

/// The address on the local network: the first IPv4 one that is not loopback.
#[cfg(target_os = "macos")]
pub fn local_ip() -> Option<IpAddr> {
    if_addrs::get_if_addrs().ok()?.into_iter().filter(|i| !i.is_loopback()).map(|i| i.ip()).find(IpAddr::is_ipv4)
}

#[cfg(target_os = "macos")]
fn all() -> Vec<IpAddr> {
    if_addrs::get_if_addrs().unwrap_or_default().into_iter().map(|i| i.ip()).collect()
}

#[cfg(not(target_os = "macos"))]
pub fn local_ip() -> Option<IpAddr> {
    local_ip_address::local_ip().ok()
}

#[cfg(not(target_os = "macos"))]
fn all() -> Vec<IpAddr> {
    local_ip_address::list_afinet_netifas().unwrap_or_default().into_iter().map(|(_, ip)| ip).collect()
}

/// This machine's Tailscale IPv4 addresses (100.x.y.z), if any.
pub fn tailscale_ips() -> Vec<IpAddr> {
    all().into_iter().filter(|ip| ip.is_ipv4() && ip.to_string().starts_with("100.")).collect()
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    fn peak_mb() -> i64 {
        // SAFETY: getrusage fills the struct it is given.
        unsafe {
            let mut u: libc::rusage = std::mem::zeroed();
            assert_eq!(libc::getrusage(libc::RUSAGE_SELF, &mut u), 0);
            u.ru_maxrss / (1024 * 1024) // bytes on macOS
        }
    }

    /// Runs in a process of its own: the memory of the other tests would count
    /// too. The looks are about four hours of running; when the lists were
    /// kept, that was more than 80 MB.
    #[test]
    fn looking_at_the_addresses_keeps_no_memory() {
        const ALONE: &str = "PLAYDOWN_REMOTE_TEST_ALONE";
        if std::env::var_os(ALONE).is_none() {
            let me = std::env::current_exe().unwrap();
            let out = std::process::Command::new(me)
                .args(["--exact", "net::tests::looking_at_the_addresses_keeps_no_memory"])
                .env(ALONE, "1")
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
            return;
        }
        let look = || {
            std::hint::black_box((local_ip(), tailscale_ips()));
        };
        look();
        let before = peak_mb();
        (0..5_000).for_each(|_| look());
        let grown = peak_mb() - before;
        println!("grew by {grown} MB");
        assert!(grown < 20, "grew by {grown} MB");
    }
}
