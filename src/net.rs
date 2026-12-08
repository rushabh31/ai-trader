//! The one URL validator for user-supplied model hosts, and clients pinned to the addresses it
//! approved (docs/design/v5.md, section 2.7). Replaces `verify::check_base_url` and
//! `clients::clean_user_base_url`, which become calls to `resolve_public`.
//!
//! Owner: workstream A (after the v5 Phase 0 contract commit). Signatures are frozen.
//!
//! Rules:
//! - Text: `https` only, no userinfo, no query or fragment, a host name (not an IP literal),
//!   not `localhost`, a single label or `.local/.internal/.lan/.home/.arpa/.localhost`;
//!   port 443 or 1024..65535.
//! - Addresses: every resolved address must pass `is_public_ip` (one bad address rejects
//!   the host).
//! - Resolve then pin on every call (closes DNS rebinding); no redirects; no proxy; bodies
//!   capped at `MAX_BODY_BYTES`.
//! - `allow_private` (an admin with `ADT_ALLOW_PRIVATE_MODEL_HOSTS=true`) skips the address
//!   rules and allows `http://`; pinning and no-redirect still apply.
#![allow(dead_code)]

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use crate::vault::VaultError;

/// Largest response body read from a user-chosen host.
pub const MAX_BODY_BYTES: usize = 256 * 1024;

/// A URL that passed the text rules, with the addresses its host resolved to and passed the
/// address rules. Connect only to `addrs` (see `pinned_client`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SafeUrl {
    /// Normalised, without a trailing slash.
    pub url: String,
    pub host: String,
    pub addrs: Vec<SocketAddr>,
}

/// Text rules, then DNS, then address rules. Errors are `VaultError::Invalid` (bad text) or
/// `VaultError::Check` (does not resolve, or resolves to a refused address); the message
/// names the rule and never the resolved address.
///
/// Phase 0 contract stub: fails closed (every URL is refused) until workstream A lands it.
/// Nothing calls it yet; `verify::check_base_url` still guards today's Typesafe base URL.
pub async fn resolve_public(raw: &str, allow_private: bool) -> Result<SafeUrl, VaultError> {
    let _ = (raw, allow_private);
    Err(VaultError::Check("Custom model hosts cannot be checked in this build yet.".into()))
}

/// A client that connects only to `u.addrs` (reqwest `resolve_to_addrs`), follows no
/// redirects (a 3xx is a failure for the caller) and uses no proxy.
///
/// Contract decision (Phase 0 notes): returns `Result` because building a TLS client can
/// fail, and falling back to an unpinned client would defeat the point.
pub fn pinned_client(u: &SafeUrl, timeout: Duration) -> anyhow::Result<reqwest::Client> {
    if u.addrs.is_empty() {
        anyhow::bail!("no approved address for {}", u.host);
    }
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .timeout(timeout)
        .resolve_to_addrs(&u.host, &u.addrs)
        .user_agent(concat!("adt/", env!("CARGO_PKG_VERSION")))
        .build()?;
    Ok(client)
}

/// True for an address a user-chosen host may resolve to: not loopback, private, link-local
/// (cloud metadata), CGNAT, `0.0.0.0/8`, multicast, broadcast, documentation or
/// benchmarking; for IPv6 not `::1`, `::`, `fc00::/7`, `fe80::/10`, multicast or
/// `64:ff9b::/96`. IPv4-mapped and IPv4-compatible IPv6 addresses are judged as IPv4.
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = embedded_v4(v6) {
                return is_public_v4(v4);
            }
            let s = v6.segments();
            let refused = v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (s[0] & 0xfe00) == 0xfc00 // fc00::/7 unique local
                || (s[0] & 0xffc0) == 0xfe80 // fe80::/10 link-local
                || (s[0] == 0x0064 && s[1] == 0xff9b && s[2..6] == [0, 0, 0, 0]) // 64:ff9b::/96 NAT64
                || (s[0] == 0x2001 && s[1] == 0x0db8); // 2001:db8::/32 documentation
            !refused
        }
    }
}

/// The IPv4 address inside `::ffff:a.b.c.d` (mapped) or `::a.b.c.d` (compatible, deprecated).
fn embedded_v4(v6: Ipv6Addr) -> Option<Ipv4Addr> {
    if let Some(v4) = v6.to_ipv4_mapped() {
        return Some(v4);
    }
    let s = v6.segments();
    if s[..6] == [0, 0, 0, 0, 0, 0] && !(s[6] == 0 && s[7] <= 1) {
        let [a, b] = s[6].to_be_bytes();
        let [c, d] = s[7].to_be_bytes();
        return Some(Ipv4Addr::new(a, b, c, d));
    }
    None
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    let refused = ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_broadcast()
        || ip.is_documentation()
        || a == 0 // 0.0.0.0/8
        || (a == 100 && (64..128).contains(&b)) // 100.64.0.0/10 CGNAT
        || (a == 198 && (b == 18 || b == 19)) // 198.18.0.0/15 benchmarking
        || (a == 192 && b == 0 && c == 0) // 192.0.0.0/24 protocol assignments
        || a >= 240; // 240.0.0.0/4 reserved
    !refused
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_and_refused_addresses() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        for good in ["8.8.8.8", "1.1.1.1", "2606:4700:4700::1111", "::ffff:8.8.8.8"] {
            assert!(is_public_ip(ip(good)), "{good} should be public");
        }
        for bad in [
            "127.0.0.1", "10.1.2.3", "172.16.0.1", "192.168.1.1", "169.254.169.254", "100.64.0.1", "0.0.0.0", "224.0.0.1",
            "255.255.255.255", "192.0.2.1", "198.18.0.1", "::1", "::", "fc00::1", "fd12::1", "fe80::1", "ff02::1",
            "64:ff9b::a00:1", "::ffff:127.0.0.1", "::ffff:169.254.169.254", "::10.0.0.1", "2001:db8::1",
        ] {
            assert!(!is_public_ip(ip(bad)), "{bad} must be refused");
        }
    }

    #[tokio::test]
    async fn resolve_fails_closed_until_implemented() {
        assert!(resolve_public("https://api.example.com/v1", false).await.is_err());
    }

    #[test]
    fn pinned_client_needs_an_address() {
        let u = SafeUrl { url: "https://api.example.com".into(), host: "api.example.com".into(), addrs: vec![] };
        assert!(pinned_client(&u, Duration::from_secs(1)).is_err());
        let u = SafeUrl { addrs: vec!["8.8.8.8:443".parse().unwrap()], ..u };
        assert!(pinned_client(&u, Duration::from_secs(1)).is_ok());
    }
}
