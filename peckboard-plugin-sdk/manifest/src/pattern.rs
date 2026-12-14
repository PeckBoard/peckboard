//! Host patterns (network and SSH grants) and origins (`ui.connect`,
//! network grants naming a setting).

use std::fmt;
use std::net::{IpAddr, Ipv6Addr};

/// A host pattern: `*` (any host), `*.example.com` (any subdomain, not the
/// apex), `example.com`, an IP literal (`10.0.0.5`, `[fd00::1]`), each with
/// an optional `:port`. Hosts compare case-insensitively.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HostPattern {
    host: HostPart,
    port: Option<u16>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum HostPart {
    Any,
    Suffix(String),
    Exact(String),
}

/// A pattern that does not parse.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("invalid host pattern '{0}'")]
pub struct BadPattern(pub String);

fn valid_dns_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 253
        && s.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        })
}

/// Normalize a host the way patterns compare it: lowercase, no trailing dot,
/// no IPv6 brackets.
pub fn normalize_host(host: &str) -> String {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    match h.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
        Some(inner) => inner.to_string(),
        None => h,
    }
}

fn split_port(s: &str) -> Result<(&str, Option<u16>), ()> {
    if let Some(rest) = s.strip_prefix('[') {
        let (inner, after) = rest.split_once(']').ok_or(())?;
        let port = match after {
            "" => None,
            p => Some(p.strip_prefix(':').ok_or(())?.parse().map_err(|_| ())?),
        };
        return Ok((inner, port));
    }
    match s.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') => Ok((h, Some(p.parse().map_err(|_| ())?))),
        Some(_) => Err(()),
        None => Ok((s, None)),
    }
}

impl HostPattern {
    /// Parse a pattern.
    pub fn parse(s: &str) -> Result<Self, BadPattern> {
        let bad = || BadPattern(s.to_string());
        if s == "*" {
            return Ok(HostPattern {
                host: HostPart::Any,
                port: None,
            });
        }
        let (host, port) = split_port(s).map_err(|_| bad())?;
        if port == Some(0) {
            return Err(bad());
        }
        let host_part = if let Some(suffix) = host.strip_prefix("*.") {
            if !valid_dns_name(suffix) {
                return Err(bad());
            }
            HostPart::Suffix(suffix.to_string())
        } else if let Ok(ip) = host.parse::<IpAddr>() {
            if s.starts_with('[') != ip.is_ipv6() {
                return Err(bad());
            }
            HostPart::Exact(ip.to_string())
        } else if valid_dns_name(host) && host.parse::<Ipv6Addr>().is_err() {
            HostPart::Exact(host.to_string())
        } else {
            return Err(bad());
        };
        Ok(HostPattern {
            host: host_part,
            port,
        })
    }

    /// `*`: matches every host.
    pub fn is_any(&self) -> bool {
        matches!(self.host, HostPart::Any)
    }

    /// Whether `host` (any case, IPv6 with or without brackets) on `port`
    /// matches.
    pub fn matches(&self, host: &str, port: u16) -> bool {
        if self.port.is_some_and(|p| p != port) {
            return false;
        }
        let host = normalize_host(host);
        let host = match host.parse::<IpAddr>() {
            Ok(ip) => ip.to_string(),
            Err(_) => host,
        };
        match &self.host {
            HostPart::Any => true,
            HostPart::Exact(h) => *h == host,
            HostPart::Suffix(s) => host.len() > s.len() + 1 && host.ends_with(&format!(".{s}")),
        }
    }

    /// Whether every host this pattern matches is also matched by `wider`.
    pub fn is_within(&self, wider: &HostPattern) -> bool {
        if let Some(wp) = wider.port
            && self.port != Some(wp)
        {
            return false;
        }
        match (&wider.host, &self.host) {
            (HostPart::Any, _) => true,
            (_, HostPart::Any) => false,
            (HostPart::Exact(w), HostPart::Exact(s)) => w == s,
            (HostPart::Exact(_), HostPart::Suffix(_)) => false,
            (HostPart::Suffix(w), HostPart::Exact(s)) => {
                s.len() > w.len() + 1 && s.ends_with(&format!(".{w}"))
            }
            (HostPart::Suffix(w), HostPart::Suffix(s)) => s == w || s.ends_with(&format!(".{w}")),
        }
    }
}

impl fmt::Display for HostPattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.host {
            HostPart::Any => return f.write_str("*"),
            HostPart::Suffix(s) => write!(f, "*.{s}")?,
            HostPart::Exact(h) if h.contains(':') => write!(f, "[{h}]")?,
            HostPart::Exact(h) => f.write_str(h)?,
        }
        if let Some(p) = self.port {
            write!(f, ":{p}")?;
        }
        Ok(())
    }
}

/// A web origin: scheme, host and port (default port filled in).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Origin {
    /// `http` or `https`.
    pub scheme: String,
    /// Normalized host (see [`normalize_host`]).
    pub host: String,
    /// Port, with the scheme default filled in.
    pub port: u16,
}

/// A string that is not an `http(s)://host[:port]` origin.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("invalid origin '{0}'")]
pub struct BadOrigin(pub String);

impl Origin {
    /// Parse `scheme://host[:port]`, also accepting a trailing `/` and, when
    /// `allow_path` is set, any path (as a setting holding a base URL does).
    pub fn parse(s: &str, allow_path: bool) -> Result<Self, BadOrigin> {
        let bad = || BadOrigin(s.to_string());
        let (scheme, rest) = s.split_once("://").ok_or_else(bad)?;
        let scheme = scheme.to_ascii_lowercase();
        let default_port = match scheme.as_str() {
            "http" => 80,
            "https" => 443,
            _ => return Err(bad()),
        };
        let (authority, path) = match rest.find(['/', '?', '#']) {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, ""),
        };
        if !allow_path && !path.is_empty() && path != "/" {
            return Err(bad());
        }
        if authority.is_empty() || authority.contains('@') {
            return Err(bad());
        }
        let (host, port) = split_port(authority).map_err(|_| bad())?;
        let host = normalize_host(host);
        // An IP host in its canonical text form (`[0:0::1]` → `::1`), the
        // form a request URL's host is compared in.
        let host = match host.parse::<IpAddr>() {
            Ok(ip) => ip.to_string(),
            Err(_) if valid_dns_name(&host) => host,
            Err(_) => return Err(bad()),
        };
        Ok(Origin {
            scheme,
            host,
            port: port.unwrap_or(default_port),
        })
    }
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        write!(f, "{}://{}:{}", self.scheme, host, self.port)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> HostPattern {
        HostPattern::parse(s).unwrap()
    }

    #[test]
    fn parse_and_match() {
        assert!(p("*").matches("anything.example", 1));
        assert!(p("api.github.com").matches("API.GitHub.com.", 443));
        assert!(!p("api.github.com").matches("evil-api.github.com", 443));
        assert!(p("*.example.com").matches("a.b.example.com", 80));
        assert!(!p("*.example.com").matches("example.com", 80));
        assert!(!p("*.example.com").matches("badexample.com", 80));
        assert!(p("example.com:8443").matches("example.com", 8443));
        assert!(!p("example.com:8443").matches("example.com", 443));
        assert!(p("10.0.0.5").matches("10.0.0.5", 22));
        assert!(p("[fd00::1]:22").matches("[FD00:0::1]", 22));
        for bad in [
            "",
            "*.",
            "exa mple.com",
            "http://x",
            "a..b",
            "[fd00::1",
            "fd00::1",
            "*:80",
            "x:0",
        ] {
            assert!(HostPattern::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn within() {
        assert!(p("a.example.com").is_within(&p("*.example.com")));
        assert!(p("*.a.example.com").is_within(&p("*.example.com")));
        assert!(!p("example.com").is_within(&p("*.example.com")));
        assert!(!p("*").is_within(&p("*.example.com")));
        assert!(p("x:1").is_within(&p("x")));
        assert!(!p("x").is_within(&p("x:1")));
    }

    #[test]
    fn origins() {
        let o = Origin::parse("https://Example.com/", false).unwrap();
        assert_eq!(o.to_string(), "https://example.com:443");
        assert!(Origin::parse("https://example.com/api", false).is_err());
        assert_eq!(
            Origin::parse("http://[::1]:8080/api/v1", true)
                .unwrap()
                .to_string(),
            "http://[::1]:8080"
        );
        assert!(Origin::parse("ftp://x", false).is_err());
        assert!(Origin::parse("https://user@x", false).is_err());
    }

    /// A13 follow-up, Nit 1: an IPv6 origin compares canonically.
    #[test]
    fn ipv6_origin_hosts_are_canonical() {
        for s in [
            "http://[0:0::1]:8080",
            "http://[0000:0000:0000:0000:0000:0000:0000:0001]:8080/x",
            "http://[::1]:8080",
        ] {
            let o = Origin::parse(s, true).unwrap();
            assert_eq!(o.host, "::1", "{s}");
            assert_eq!(o.to_string(), "http://[::1]:8080");
        }
        assert_eq!(
            Origin::parse("http://[FD00:0::1]", false).unwrap().host,
            "fd00::1"
        );
        assert!(Origin::parse("http://[::1", false).is_err());
    }
}
