//! Network policy for brokered HTTP, with no I/O except through an
//! injectable [`Resolver`].
//!
//! A request is allowed when its host matches a granted host pattern or a
//! granted origin, and **every** address the name resolves to is in an
//! allowed class: public addresses always; loopback only with the loopback
//! grant; private, link-local and shared (CGNAT) only with the LAN grant;
//! everything else (unspecified, multicast, broadcast, documentation,
//! benchmarking, reserved, cloud metadata) never. IPv4-mapped, IPv4-compatible,
//! NAT64 and 6to4 IPv6 addresses are judged by the IPv4 address they embed.
//!
//! The host operation must connect only to [`Target::addrs`] (the connection
//! is pinned to the checked addresses), must not use a system proxy, and must
//! run [`NetPolicy::check_redirect`] and then [`NetPolicy::check_url`] again
//! on every redirect, dropping [`CREDENTIAL_HEADERS`] when the redirect
//! leaves the origin.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;

use peckboard_plugin_manifest::manifest::NetworkRequest;
use peckboard_plugin_manifest::{HostPattern, Origin};
use url::Url;

/// Headers removed when a redirect leaves the original origin.
pub const CREDENTIAL_HEADERS: &[&str] = &["authorization", "cookie", "proxy-authorization"];

/// The class an address falls in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddrClass {
    /// Globally routable.
    Public,
    /// Loopback (`127.0.0.0/8`, `::1`).
    Loopback,
    /// Private, link-local, unique-local or shared address space.
    Lan,
    /// Never reachable by a plugin; the reason names the class.
    Forbidden(&'static str),
}

fn v4_in(ip: Ipv4Addr, net: [u8; 4], bits: u32) -> bool {
    let mask = if bits == 0 {
        0
    } else {
        u32::MAX << (32 - bits)
    };
    (u32::from(ip) & mask) == (u32::from(Ipv4Addr::from(net)) & mask)
}

fn v6_in(ip: Ipv6Addr, net: Ipv6Addr, bits: u32) -> bool {
    let mask = if bits == 0 {
        0
    } else {
        u128::MAX << (128 - bits)
    };
    (u128::from(ip) & mask) == (u128::from(net) & mask)
}

/// Classify an IPv4 address.
pub fn classify_v4(ip: Ipv4Addr) -> AddrClass {
    use AddrClass::*;
    if ip == Ipv4Addr::new(169, 254, 169, 254) || ip == Ipv4Addr::new(100, 100, 100, 200) {
        return Forbidden("cloud metadata");
    }
    let table: &[([u8; 4], u32, AddrClass)] = &[
        ([0, 0, 0, 0], 8, Forbidden("unspecified")),
        ([127, 0, 0, 0], 8, Loopback),
        ([10, 0, 0, 0], 8, Lan),
        ([172, 16, 0, 0], 12, Lan),
        ([192, 168, 0, 0], 16, Lan),
        ([169, 254, 0, 0], 16, Lan),
        ([100, 64, 0, 0], 10, Lan),
        ([192, 0, 0, 0], 24, Forbidden("protocol assignments")),
        ([192, 0, 2, 0], 24, Forbidden("documentation")),
        ([198, 51, 100, 0], 24, Forbidden("documentation")),
        ([203, 0, 113, 0], 24, Forbidden("documentation")),
        ([192, 88, 99, 0], 24, Forbidden("6to4 relay")),
        ([198, 18, 0, 0], 15, Forbidden("benchmarking")),
        ([224, 0, 0, 0], 4, Forbidden("multicast")),
        ([240, 0, 0, 0], 4, Forbidden("reserved or broadcast")),
    ];
    for (net, bits, class) in table {
        if v4_in(ip, *net, *bits) {
            return *class;
        }
    }
    Public
}

/// Classify an IPv6 address.
pub fn classify_v6(ip: Ipv6Addr) -> AddrClass {
    use AddrClass::*;
    let seg = ip.segments();
    if ip.is_unspecified() {
        return Forbidden("unspecified");
    }
    if ip.is_loopback() {
        return Loopback;
    }
    // IPv4-mapped ::ffff:a.b.c.d and the deprecated IPv4-compatible ::a.b.c.d.
    if seg[..5] == [0, 0, 0, 0, 0] && (seg[5] == 0xffff || seg[5] == 0) {
        let v4 = Ipv4Addr::new(
            (seg[6] >> 8) as u8,
            seg[6] as u8,
            (seg[7] >> 8) as u8,
            seg[7] as u8,
        );
        return classify_v4(v4);
    }
    // NAT64 well-known prefix 64:ff9b::/96.
    if v6_in(ip, Ipv6Addr::new(0x64, 0xff9b, 0, 0, 0, 0, 0, 0), 96) {
        let o = ip.octets();
        return classify_v4(Ipv4Addr::new(o[12], o[13], o[14], o[15]));
    }
    if v6_in(ip, Ipv6Addr::new(0x64, 0xff9b, 1, 0, 0, 0, 0, 0), 48) {
        return Forbidden("local-use NAT64");
    }
    // 6to4 2002:a.b.c.d::/48.
    if seg[0] == 0x2002 {
        let o = ip.octets();
        return classify_v4(Ipv4Addr::new(o[2], o[3], o[4], o[5]));
    }
    if ip == Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x254) {
        return Forbidden("cloud metadata");
    }
    let table: &[(Ipv6Addr, u32, AddrClass)] = &[
        (
            Ipv6Addr::new(0x2001, 0, 0, 0, 0, 0, 0, 0),
            32,
            Forbidden("Teredo"),
        ),
        (
            Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 0),
            32,
            Forbidden("documentation"),
        ),
        (
            Ipv6Addr::new(0x3fff, 0, 0, 0, 0, 0, 0, 0),
            20,
            Forbidden("documentation"),
        ),
        (
            Ipv6Addr::new(0x100, 0, 0, 0, 0, 0, 0, 0),
            64,
            Forbidden("discard"),
        ),
        (Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 0), 7, Lan),
        (Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0), 10, Lan),
        (Ipv6Addr::new(0xfec0, 0, 0, 0, 0, 0, 0, 0), 10, Lan),
        (
            Ipv6Addr::new(0xff00, 0, 0, 0, 0, 0, 0, 0),
            8,
            Forbidden("multicast"),
        ),
    ];
    for (net, bits, class) in table {
        if v6_in(ip, *net, *bits) {
            return *class;
        }
    }
    if v6_in(ip, Ipv6Addr::new(0x2000, 0, 0, 0, 0, 0, 0, 0), 3) {
        Public
    } else {
        Forbidden("reserved")
    }
}

/// Classify any address.
pub fn classify(ip: IpAddr) -> AddrClass {
    match ip {
        IpAddr::V4(v4) => classify_v4(v4),
        IpAddr::V6(v6) => classify_v6(v6),
    }
}

/// A refused request.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct Denial(pub String);

/// Resolves host names. Injected so tests and the server control DNS.
pub trait Resolver: Send + Sync + 'static {
    /// All addresses of `host`.
    fn resolve<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = io::Result<Vec<IpAddr>>> + Send + 'a>>;
}

/// The operating system's resolver (through Tokio).
#[derive(Debug, Default)]
pub struct SystemResolver;

impl Resolver for SystemResolver {
    fn resolve<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = io::Result<Vec<IpAddr>>> + Send + 'a>> {
        Box::pin(async move {
            Ok(tokio::net::lookup_host((host, port))
                .await?
                .map(|a| a.ip())
                .collect())
        })
    }
}

/// A fixed table of names (tests).
#[derive(Debug, Default, Clone)]
pub struct StaticResolver(pub HashMap<String, Vec<IpAddr>>);

impl StaticResolver {
    /// A resolver answering `name` with `addrs`.
    pub fn with(mut self, name: &str, addrs: &[IpAddr]) -> Self {
        self.0.insert(name.to_ascii_lowercase(), addrs.to_vec());
        self
    }
}

impl Resolver for StaticResolver {
    fn resolve<'a>(
        &'a self,
        host: &'a str,
        _port: u16,
    ) -> Pin<Box<dyn Future<Output = io::Result<Vec<IpAddr>>> + Send + 'a>> {
        let r = self
            .0
            .get(&host.to_ascii_lowercase())
            .cloned()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such host"));
        Box::pin(async move { r })
    }
}

/// A checked request target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// The parsed URL.
    pub url: Url,
    /// Host as written in the URL (normalized).
    pub host: String,
    /// Port (scheme default filled in).
    pub port: u16,
    /// The only addresses the connection may use.
    pub addrs: Vec<SocketAddr>,
}

/// What a redirect does to the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RedirectRule {
    /// The redirect leaves the origin: drop [`CREDENTIAL_HEADERS`].
    pub drop_credentials: bool,
}

/// The network part of a grant, ready to check requests.
#[derive(Clone, Debug, Default)]
pub struct NetPolicy {
    hosts: Vec<HostPattern>,
    origins: Vec<Origin>,
    loopback: bool,
    lan: bool,
}

impl NetPolicy {
    /// Build from a grant. `origin_values` are the current values of the
    /// granted origin settings (URLs); values that do not parse are ignored.
    pub fn new(grant: &NetworkRequest, origin_values: &[String]) -> Self {
        NetPolicy {
            hosts: grant
                .hosts
                .iter()
                .filter_map(|h| HostPattern::parse(h).ok())
                .collect(),
            origins: origin_values
                .iter()
                .filter_map(|v| Origin::parse(v.trim(), true).ok())
                .collect(),
            loopback: grant.loopback,
            lan: grant.lan,
        }
    }

    /// Whether an address may be connected to.
    pub fn addr_allowed(&self, ip: IpAddr) -> Result<(), Denial> {
        match classify(ip) {
            AddrClass::Public => Ok(()),
            AddrClass::Loopback if self.loopback => Ok(()),
            AddrClass::Loopback => Err(Denial(format!(
                "address {ip} is loopback and loopback is not granted"
            ))),
            AddrClass::Lan if self.lan => Ok(()),
            AddrClass::Lan => Err(Denial(format!(
                "address {ip} is on the local network and LAN access is not granted"
            ))),
            AddrClass::Forbidden(why) => Err(Denial(format!("address {ip} is {why}"))),
        }
    }

    fn origin_of(url: &Url) -> Result<(String, String, u16), Denial> {
        let scheme = url.scheme().to_string();
        if scheme != "http" && scheme != "https" {
            return Err(Denial(format!("scheme '{scheme}' is not allowed")));
        }
        let host = url
            .host_str()
            .map(peckboard_plugin_manifest::pattern::normalize_host)
            .ok_or_else(|| Denial("URL has no host".into()))?;
        let port = url
            .port_or_known_default()
            .ok_or_else(|| Denial("URL has no port".into()))?;
        Ok((scheme, host, port))
    }

    /// Whether the URL's host is granted (pattern or origin).
    pub fn host_allowed(&self, url: &Url) -> Result<(), Denial> {
        let (scheme, host, port) = Self::origin_of(url)?;
        if self.hosts.iter().any(|p| p.matches(&host, port))
            || self
                .origins
                .iter()
                .any(|o| o.scheme == scheme && o.host == host && o.port == port)
        {
            Ok(())
        } else {
            Err(Denial(format!(
                "host '{host}:{port}' is not in the network grant"
            )))
        }
    }

    /// Check a request URL: scheme, no credentials in the URL, granted host,
    /// and every resolved address in an allowed class.
    pub async fn check_url(&self, raw: &str, resolver: &dyn Resolver) -> Result<Target, Denial> {
        let url = Url::parse(raw).map_err(|e| Denial(format!("invalid URL: {e}")))?;
        if !url.username().is_empty() || url.password().is_some() {
            return Err(Denial("credentials in the URL are not allowed".into()));
        }
        self.host_allowed(&url)?;
        let (_, host, port) = Self::origin_of(&url)?;
        let ips: Vec<IpAddr> = match host.parse::<IpAddr>() {
            Ok(ip) => vec![ip],
            Err(_) => resolver
                .resolve(&host, port)
                .await
                .map_err(|e| Denial(format!("cannot resolve '{host}': {e}")))?,
        };
        if ips.is_empty() {
            return Err(Denial(format!("'{host}' resolved to no address")));
        }
        for ip in &ips {
            self.addr_allowed(*ip)
                .map_err(|d| Denial(format!("'{host}' resolves to a refused address: {}", d.0)))?;
        }
        Ok(Target {
            url,
            host,
            port,
            addrs: ips
                .into_iter()
                .map(|ip| SocketAddr::new(ip, port))
                .collect(),
        })
    }

    /// Check a redirect from `from` to `to`. The caller then runs
    /// [`NetPolicy::check_url`] on `to` before connecting.
    pub fn check_redirect(&self, from: &Url, to: &Url) -> Result<RedirectRule, Denial> {
        let a = Self::origin_of(from)?;
        let b = Self::origin_of(to)?;
        if a.0 == "https" && b.0 == "http" {
            return Err(Denial("redirect from https to http is not allowed".into()));
        }
        if !to.username().is_empty() || to.password().is_some() {
            return Err(Denial(
                "credentials in the redirect URL are not allowed".into(),
            ));
        }
        self.host_allowed(to)?;
        Ok(RedirectRule {
            drop_credentials: a != b,
        })
    }
}

/// Remove [`CREDENTIAL_HEADERS`] (any case) from a header map.
pub fn strip_credentials(headers: &mut BTreeMap<String, String>) {
    headers.retain(|k, _| !CREDENTIAL_HEADERS.contains(&k.to_ascii_lowercase().as_str()));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn policy(hosts: &[&str], loopback: bool, lan: bool) -> NetPolicy {
        NetPolicy::new(
            &NetworkRequest {
                hosts: hosts.iter().map(|s| s.to_string()).collect(),
                origin_settings: vec![],
                origin_list_settings: vec![],
                loopback,
                lan,
            },
            &[],
        )
    }

    #[test]
    fn one_address_per_restricted_class_is_denied() {
        let p = policy(&["*"], false, false);
        for (addr, class) in [
            ("127.0.0.1", "loopback"),
            ("::1", "loopback"),
            ("10.1.2.3", "local network"),
            ("172.16.0.1", "local network"),
            ("192.168.1.1", "local network"),
            ("169.254.1.1", "local network"),
            ("100.64.0.1", "local network"),
            ("fd12::1", "local network"),
            ("fe80::1", "local network"),
            ("0.0.0.0", "unspecified"),
            ("::", "unspecified"),
            ("224.0.0.1", "multicast"),
            ("ff02::1", "multicast"),
            ("255.255.255.255", "reserved or broadcast"),
            ("240.0.0.1", "reserved or broadcast"),
            ("192.0.2.1", "documentation"),
            ("2001:db8::1", "documentation"),
            ("198.18.0.1", "benchmarking"),
            ("169.254.169.254", "cloud metadata"),
            ("fd00:ec2::254", "cloud metadata"),
            ("2001::1", "Teredo"),
            ("4000::1", "reserved"),
            // Embedded IPv4 forms are judged by the IPv4 address.
            ("::ffff:127.0.0.1", "loopback"),
            ("::ffff:10.0.0.1", "local network"),
            ("::127.0.0.1", "loopback"),
            ("64:ff9b::7f00:1", "loopback"),
            ("64:ff9b::a9fe:a9fe", "cloud metadata"),
            ("2002:c0a8:0101::1", "local network"),
        ] {
            let err = p.addr_allowed(ip(addr)).unwrap_err().0;
            assert!(err.contains(class), "{addr}: {err}");
        }
        for public in [
            "1.1.1.1",
            "8.8.8.8",
            "2606:4700:4700::1111",
            "::ffff:1.1.1.1",
        ] {
            p.addr_allowed(ip(public)).unwrap();
        }
    }

    #[test]
    fn flags_open_their_class_only() {
        let p = policy(&["*"], true, false);
        p.addr_allowed(ip("127.0.0.1")).unwrap();
        p.addr_allowed(ip("::ffff:127.0.0.1")).unwrap();
        assert!(p.addr_allowed(ip("10.0.0.1")).is_err());
        let p = policy(&["*"], false, true);
        p.addr_allowed(ip("10.0.0.1")).unwrap();
        p.addr_allowed(ip("fd12::1")).unwrap();
        assert!(p.addr_allowed(ip("127.0.0.1")).is_err());
        assert!(p.addr_allowed(ip("169.254.169.254")).is_err());
    }

    #[tokio::test]
    async fn name_resolving_to_loopback_is_denied_without_grant() {
        let r = StaticResolver::default()
            .with("rebind.example.com", &[ip("1.2.3.4"), ip("127.0.0.1")])
            .with("api.example.com", &[ip("93.184.216.34")]);
        let p = policy(&["*.example.com"], false, false);
        let err = p
            .check_url("https://rebind.example.com/x", &r)
            .await
            .unwrap_err();
        assert!(err.0.contains("loopback"), "{err}");
        let t = p.check_url("https://api.example.com/x", &r).await.unwrap();
        assert_eq!(t.addrs, vec!["93.184.216.34:443".parse().unwrap()]);
        let p = policy(&["*.example.com"], true, false);
        p.check_url("https://rebind.example.com/x", &r)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn url_rules() {
        let r = StaticResolver::default().with("api.example.com", &[ip("93.184.216.34")]);
        let p = policy(&["api.example.com"], false, false);
        assert!(p.check_url("https://other.example.com/", &r).await.is_err());
        assert!(p.check_url("ftp://api.example.com/", &r).await.is_err());
        assert!(
            p.check_url("https://u:p@api.example.com/", &r)
                .await
                .unwrap_err()
                .0
                .contains("credentials")
        );
        assert!(p.check_url("https://127.0.0.1/", &r).await.is_err());
        let p = NetPolicy::new(
            &NetworkRequest::default(),
            &["http://127.0.0.1:9200/base".to_string()],
        );
        assert!(p.check_url("http://127.0.0.1:9200/x", &r).await.is_err());
        let p = NetPolicy::new(
            &NetworkRequest {
                loopback: true,
                ..Default::default()
            },
            &["http://127.0.0.1:9200/base".to_string()],
        );
        p.check_url("http://127.0.0.1:9200/_search", &r)
            .await
            .unwrap();
        assert!(p.check_url("http://127.0.0.1:9201/", &r).await.is_err());
        assert!(p.check_url("https://127.0.0.1:9200/", &r).await.is_err());
    }

    #[test]
    fn redirects_and_credentials() {
        let p = policy(&["*.example.com"], false, false);
        let u = |s: &str| Url::parse(s).unwrap();
        let same = p
            .check_redirect(&u("https://a.example.com/x"), &u("https://a.example.com/y"))
            .unwrap();
        assert!(!same.drop_credentials);
        let cross = p
            .check_redirect(&u("https://a.example.com/x"), &u("https://b.example.com/y"))
            .unwrap();
        assert!(cross.drop_credentials);
        assert!(
            p.check_redirect(&u("https://a.example.com/"), &u("https://evil.org/"))
                .is_err()
        );
        assert!(
            p.check_redirect(&u("https://a.example.com/"), &u("http://a.example.com/"))
                .is_err()
        );
        let mut h = BTreeMap::from([
            ("Authorization".to_string(), "x".to_string()),
            ("cookie".to_string(), "y".to_string()),
            ("Accept".to_string(), "z".to_string()),
        ]);
        strip_credentials(&mut h);
        assert_eq!(h.keys().collect::<Vec<_>>(), vec!["Accept"]);
    }
}
