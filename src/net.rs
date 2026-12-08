//! The one URL validator for user-supplied model hosts, and clients pinned to the addresses it
//! approved (docs/design/v5.md, section 2.7). `verify::check_base_url` and
//! `clients::clean_user_base_url` are calls to `check_text` (the text half); every outgoing
//! call to a user-chosen host goes through `resolve_public` (text, DNS, addresses) and a
//! `pinned_client`.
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
//!   and host-name rules and allows `http://`; userinfo, query and fragment are still refused,
//!   and pinning and no-redirect still apply.
#![allow(dead_code)]

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use parking_lot::Mutex;

use crate::vault::VaultError;

/// Largest response body read from a user-chosen host.
pub const MAX_BODY_BYTES: usize = 256 * 1024;
/// How long a DNS lookup of a model host may take.
pub const RESOLVE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a pinned client is reused for the same `(host, addrs)` (section 2.7).
pub const PINNED_CLIENT_TTL: Duration = Duration::from_secs(60);

/// A URL that passed the text rules, with the addresses its host resolved to and passed the
/// address rules. Connect only to `addrs` (see `pinned_client`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SafeUrl {
    /// Normalised, without a trailing slash.
    pub url: String,
    pub host: String,
    pub addrs: Vec<SocketAddr>,
}

/// A URL that passed the text rules only (no DNS yet).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckedUrl {
    /// Normalised, without a trailing slash.
    pub url: String,
    pub host: String,
    pub port: u16,
    /// The host is an IP literal (only possible with `allow_private`).
    pub ip: Option<IpAddr>,
}

/// The text rules (no network). Errors are `VaultError::Invalid` and never echo the URL.
pub fn check_text(raw: &str, allow_private: bool) -> Result<CheckedUrl, VaultError> {
    let bad = |why: &str| VaultError::Invalid(format!("Base URL {why}"));
    let url = url::Url::parse(raw.trim()).map_err(|_| bad("is not a valid URL"))?;
    match url.scheme() {
        "https" => {}
        "http" if allow_private => {}
        _ => return Err(bad("must start with https://")),
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(bad("must not contain a user name or password"));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(bad("must not have a query or fragment"));
    }
    let (host, ip) = match url.host() {
        Some(url::Host::Domain(d)) => {
            let d = d.trim_end_matches('.').to_ascii_lowercase();
            let internal = d == "localhost"
                || !d.contains('.')
                || [".localhost", ".local", ".internal", ".lan", ".home", ".arpa"].iter().any(|s| d.ends_with(s));
            if internal && !allow_private {
                return Err(bad("must be a public host name"));
            }
            (d, None)
        }
        Some(url::Host::Ipv4(v4)) if allow_private => (v4.to_string(), Some(IpAddr::V4(v4))),
        Some(url::Host::Ipv6(v6)) if allow_private => (v6.to_string(), Some(IpAddr::V6(v6))),
        Some(_) => return Err(bad("must be a host name, not an IP address")),
        None => return Err(bad("has no host")),
    };
    let port = url.port_or_known_default().ok_or_else(|| bad("has no port"))?;
    if !allow_private && port != 443 && port < 1024 {
        return Err(bad("must use port 443 or a port from 1024 to 65535"));
    }
    Ok(CheckedUrl { url: url.as_str().trim_end_matches('/').to_string(), host, port, ip })
}

/// DNS for `resolve_public`. Production: `SystemResolver`; tests: a fake that answers
/// whatever the test needs (a rebinding host, a mixed public and private answer).
#[async_trait]
pub trait Resolver: Send + Sync {
    async fn lookup(&self, host: &str, port: u16) -> std::io::Result<Vec<SocketAddr>>;
}

/// The operating system's resolver (`tokio::net::lookup_host`).
pub struct SystemResolver;

#[async_trait]
impl Resolver for SystemResolver {
    async fn lookup(&self, host: &str, port: u16) -> std::io::Result<Vec<SocketAddr>> {
        Ok(tokio::net::lookup_host((host, port)).await?.collect())
    }
}

/// Text rules, then DNS, then address rules. Errors are `VaultError::Invalid` (bad text) or
/// `VaultError::Check` (does not resolve, or resolves to a refused address); the message
/// names the rule and never the resolved address.
pub async fn resolve_public(raw: &str, allow_private: bool) -> Result<SafeUrl, VaultError> {
    resolve_public_with(&SystemResolver, raw, allow_private).await
}

/// `resolve_public` over an injected resolver.
pub async fn resolve_public_with(resolver: &dyn Resolver, raw: &str, allow_private: bool) -> Result<SafeUrl, VaultError> {
    let checked = check_text(raw, allow_private)?;
    let addrs: Vec<SocketAddr> = match checked.ip {
        Some(ip) => vec![SocketAddr::new(ip, checked.port)],
        None => {
            let looked = tokio::time::timeout(RESOLVE_TIMEOUT, resolver.lookup(&checked.host, checked.port)).await;
            match looked {
                Ok(Ok(a)) => a,
                Ok(Err(_)) => return Err(VaultError::Check("The base URL's host name does not resolve.".into())),
                Err(_) => return Err(VaultError::Check("Looking up the base URL's host name timed out.".into())),
            }
        }
    };
    let mut addrs: Vec<SocketAddr> = addrs.into_iter().map(|a| SocketAddr::new(canonical(a.ip()), checked.port)).collect();
    addrs.sort();
    addrs.dedup();
    if addrs.is_empty() {
        return Err(VaultError::Check("The base URL's host name does not resolve.".into()));
    }
    if !allow_private && addrs.iter().any(|a| !is_public_ip(a.ip())) {
        return Err(VaultError::Check(
            "The base URL's host resolves to a private, local or reserved address, which is not allowed.".into(),
        ));
    }
    Ok(SafeUrl { url: checked.url, host: checked.host, addrs })
}

/// An IPv4-mapped IPv6 address as its IPv4 address, so the pinned connection and the
/// check see the same thing.
fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(v6)),
        v4 => v4,
    }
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
        .connect_timeout(Duration::from_secs(5))
        .resolve_to_addrs(&u.host, &u.addrs)
        .user_agent(concat!("adt/", env!("CARGO_PKG_VERSION")))
        .build()?;
    Ok(client)
}

/// `pinned_client` reused for 60 s per `(host, addrs)`. The client's own timeout is a
/// generous ceiling; callers set the per-request timeout.
pub fn pinned_client_cached(u: &SafeUrl) -> anyhow::Result<reqwest::Client> {
    type Key = (String, Vec<SocketAddr>);
    static CACHE: OnceLock<Mutex<HashMap<Key, (Instant, reqwest::Client)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = (u.host.clone(), u.addrs.clone());
    let now = Instant::now();
    {
        let mut c = cache.lock();
        c.retain(|_, (at, _)| now.duration_since(*at) < PINNED_CLIENT_TTL);
        if let Some((_, client)) = c.get(&key) {
            return Ok(client.clone());
        }
    }
    let client = pinned_client(u, Duration::from_secs(60))?;
    cache.lock().insert(key, (now, client.clone()));
    Ok(client)
}

/// Read a response body, refusing more than `MAX_BODY_BYTES`.
pub async fn read_capped(mut resp: reqwest::Response) -> anyhow::Result<String> {
    if resp.content_length().is_some_and(|n| n as usize > MAX_BODY_BYTES) {
        anyhow::bail!("response body is larger than {} KB", MAX_BODY_BYTES / 1024);
    }
    let mut buf: Vec<u8> = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        if buf.len() + chunk.len() > MAX_BODY_BYTES {
            anyhow::bail!("response body is larger than {} KB", MAX_BODY_BYTES / 1024);
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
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
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Answers each lookup with the next list in `answers` (the last one repeats), counting
    /// calls. A rebinding host is `[public], [private]`.
    pub struct FakeResolver {
        pub answers: Vec<Vec<IpAddr>>,
        pub calls: AtomicUsize,
    }

    impl FakeResolver {
        pub fn new(answers: &[&[&str]]) -> Self {
            FakeResolver {
                answers: answers.iter().map(|a| a.iter().map(|s| s.parse().unwrap()).collect()).collect(),
                calls: AtomicUsize::new(0),
            }
        }
    }

    #[async_trait]
    impl Resolver for FakeResolver {
        async fn lookup(&self, _host: &str, port: u16) -> std::io::Result<Vec<SocketAddr>> {
            let i = self.calls.fetch_add(1, Ordering::SeqCst).min(self.answers.len().saturating_sub(1));
            match self.answers.get(i) {
                Some(a) if !a.is_empty() => Ok(a.iter().map(|ip| SocketAddr::new(*ip, port)).collect()),
                _ => Err(std::io::Error::new(std::io::ErrorKind::NotFound, "no such host")),
            }
        }
    }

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
            // AWS metadata over IPv6, mapped forms of the private ranges, CGNAT edge, reserved.
            "fd00:ec2::254", "::ffff:10.0.0.1", "::ffff:192.168.0.1", "100.127.255.255", "240.0.0.1",
        ] {
            assert!(!is_public_ip(ip(bad)), "{bad} must be refused");
        }
    }

    #[test]
    fn text_rules() {
        assert_eq!(check_text("https://api.example.com/", false).unwrap().url, "https://api.example.com");
        let c = check_text("https://api.example.com:8443/v1/", false).unwrap();
        assert_eq!((c.url.as_str(), c.host.as_str(), c.port), ("https://api.example.com:8443/v1", "api.example.com", 8443));
        for bad in [
            "http://api.example.com",
            "https://localhost",
            "https://foo.localhost",
            "https://10.0.0.1",
            "https://[::1]",
            "https://[::ffff:127.0.0.1]",
            "https://user:pw@api.example.com",
            "https://api.example.com/?x=1",
            "https://api.example.com/#f",
            "https://intranet",
            "https://box.lan",
            "https://metadata.google.internal",
            "https://api.example.com:80",
            "https://api.example.com:1023",
            "ftp://api.example.com",
            "not a url",
        ] {
            assert!(check_text(bad, false).is_err(), "{bad}");
        }
        // The admin opt-in: http, IP literals and LAN names, still no userinfo or query.
        assert_eq!(check_text("http://192.168.1.20:11434/v1", true).unwrap().ip, Some("192.168.1.20".parse().unwrap()));
        assert!(check_text("http://ollama.lan:11434", true).is_ok());
        assert!(check_text("http://user@ollama.lan", true).is_err());
        assert!(check_text("http://ollama.lan/?a=1", true).is_err());
        assert!(check_text("ftp://ollama.lan", true).is_err());
    }

    #[tokio::test]
    async fn every_resolved_address_must_be_public() {
        let ok = FakeResolver::new(&[&["8.8.8.8", "2606:4700:4700::1111"]]);
        let u = resolve_public_with(&ok, "https://api.example.com/v1/", false).await.unwrap();
        assert_eq!(u.url, "https://api.example.com/v1");
        assert_eq!(u.host, "api.example.com");
        assert_eq!(u.addrs.len(), 2);
        assert!(u.addrs.iter().all(|a| a.port() == 443));
        for answer in [&["8.8.8.8", "10.0.0.5"][..], &["169.254.169.254"], &["::1"], &["::ffff:127.0.0.1"], &["fd00::1"], &["100.64.0.1"]] {
            let r = FakeResolver::new(&[answer]);
            let e = resolve_public_with(&r, "https://api.example.com", false).await.unwrap_err();
            assert!(matches!(e, VaultError::Check(_)), "{answer:?}");
            assert!(!e.to_string().contains(answer[answer.len() - 1]), "never echo the address: {e}");
        }
        let none = FakeResolver::new(&[&[]]);
        assert!(matches!(resolve_public_with(&none, "https://nx.example.com", false).await, Err(VaultError::Check(_))));
        // Text failures never reach DNS.
        let r = FakeResolver::new(&[&["8.8.8.8"]]);
        assert!(matches!(resolve_public_with(&r, "http://api.example.com", false).await, Err(VaultError::Invalid(_))));
        assert_eq!(r.calls.load(Ordering::SeqCst), 0);
        // The admin opt-in skips the address rules but still pins to what it resolved.
        let lan = FakeResolver::new(&[&["192.168.1.20"]]);
        let u = resolve_public_with(&lan, "http://ollama.lan:11434", true).await.unwrap();
        assert_eq!(u.addrs, vec!["192.168.1.20:11434".parse().unwrap()]);
        // An IP literal needs no DNS.
        let u = resolve_public_with(&r, "http://10.1.1.1:8080", true).await.unwrap();
        assert_eq!(u.addrs, vec!["10.1.1.1:8080".parse().unwrap()]);
        assert_eq!(r.calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn rebinding_is_caught_because_every_call_resolves_again() {
        // First answer public, second private: the second call is refused, so a client pinned
        // from the first answer is never reused against the new address.
        let r = FakeResolver::new(&[&["8.8.8.8"], &["127.0.0.1"]]);
        let first = resolve_public_with(&r, "https://rebind.example.com", false).await.unwrap();
        assert_eq!(first.addrs, vec!["8.8.8.8:443".parse().unwrap()]);
        assert!(resolve_public_with(&r, "https://rebind.example.com", false).await.is_err());
        // Mapped IPv6 answers are pinned as their IPv4 address.
        let m = FakeResolver::new(&[&["::ffff:8.8.4.4"]]);
        assert_eq!(resolve_public_with(&m, "https://m.example.com", false).await.unwrap().addrs, vec!["8.8.4.4:443".parse().unwrap()]);
    }

    #[test]
    fn pinned_client_needs_an_address() {
        let u = SafeUrl { url: "https://api.example.com".into(), host: "api.example.com".into(), addrs: vec![] };
        assert!(pinned_client(&u, Duration::from_secs(1)).is_err());
        let u = SafeUrl { addrs: vec!["8.8.8.8:443".parse().unwrap()], ..u };
        assert!(pinned_client(&u, Duration::from_secs(1)).is_ok());
        assert!(pinned_client_cached(&u).is_ok());
    }

    /// A local server on 127.0.0.1: `/ok` answers 200, `/redirect` a 307 to `/ok`, `/big`
    /// more than `MAX_BODY_BYTES`.
    async fn local_server() -> u16 {
        use axum::response::{IntoResponse, Redirect};
        use axum::routing::get;
        let app = axum::Router::new()
            .route("/ok", get(|| async { "pinned ok" }))
            .route("/redirect", get(|| async { Redirect::temporary("/ok").into_response() }))
            .route("/big", get(|| async { "x".repeat(MAX_BODY_BYTES + 10) }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        port
    }

    #[tokio::test]
    async fn pinned_client_connects_only_to_the_approved_address_and_never_follows_redirects() {
        let port = local_server().await;
        // `pinned.invalid` cannot resolve: the request only works because it is pinned.
        let u = SafeUrl {
            url: format!("http://pinned.invalid:{port}"),
            host: "pinned.invalid".into(),
            addrs: vec![SocketAddr::new("127.0.0.1".parse().unwrap(), port)],
        };
        let c = pinned_client(&u, Duration::from_secs(5)).unwrap();
        let resp = c.get(format!("{}/ok", u.url)).send().await.unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        assert_eq!(read_capped(resp).await.unwrap(), "pinned ok");
        // A redirect is returned as a 3xx, not followed.
        let resp = c.get(format!("{}/redirect", u.url)).send().await.unwrap();
        assert!(resp.status().is_redirection(), "{}", resp.status());
        // Bodies over the cap are refused.
        let resp = c.get(format!("{}/big", u.url)).send().await.unwrap();
        assert!(read_capped(resp).await.is_err());
        // Pinned to an address with nothing listening: the request fails; it never falls
        // back to real DNS.
        let dead = SafeUrl { addrs: vec![SocketAddr::new("127.0.0.1".parse().unwrap(), 9)], ..u.clone() };
        let c = pinned_client(&dead, Duration::from_secs(2)).unwrap();
        assert!(c.get("http://pinned.invalid:9/ok").send().await.is_err());
    }
}
