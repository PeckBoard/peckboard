//! Outbound HTTP (`http_fetch`, `http_request`) and the shared SSRF check
//! [`is_blocked_fetch_ip`].

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;

use super::error_json;

// ── Outbound HTTP fetch (gated, SSRF-contained) ───────────────────────
//
// `peckboard_http_fetch` lets a plugin tool pull a public web page. The host
// owns the security boundary the WASM sandbox cannot: only `http`/`https`,
// only `GET`/`HEAD`, the resolved IP is checked against private/loopback/
// link-local ranges and **pinned** so a later re-resolution (DNS rebinding)
// can't swing to an internal address, redirects are NOT followed (a 3xx is
// returned verbatim so the caller re-fetches the validated `Location`), and
// the body is size- and time-capped. The actual request runs on a fresh
// `std::thread` with its own current-thread runtime so it never nests inside
// the host's tokio worker.

/// A DNS resolver that answers only the name pinned for one request, with
/// the addresses checked for it, and fails every other name. Given to the
/// HTTP client instead of the system resolver, it makes the client unable
/// to look anything up itself: neither a name spelled differently from
/// the checked one (a trailing dot) nor a redirect target is ever
/// resolved.
pub(crate) struct PinnedResolver {
    name: String,
    addrs: Vec<SocketAddr>,
}

impl PinnedResolver {
    pub(crate) fn new(name: &str, addrs: Vec<SocketAddr>) -> Self {
        PinnedResolver {
            name: name.to_string(),
            addrs,
        }
    }
}

impl reqwest::dns::Resolve for PinnedResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let r: Result<reqwest::dns::Addrs, Box<dyn std::error::Error + Send + Sync>> =
            if name.as_str().eq_ignore_ascii_case(&self.name) {
                Ok(Box::new(self.addrs.clone().into_iter()))
            } else {
                Err(format!(
                    "'{}' is not the name checked for this request; it is not looked up",
                    name.as_str()
                )
                .into())
            };
        Box::pin(std::future::ready(r))
    }
}

/// The client of a plugin's `http-request`: no proxy, `redirect`, and a
/// [`PinnedResolver`] for the target's checked host and addresses.
fn pinned_client(
    target: &peckboard_plugin_runtime::network::Target,
    redirect: reqwest::redirect::Policy,
    timeout: Duration,
) -> Result<reqwest::Client, String> {
    crate::http_client::builder()
        .no_proxy()
        .redirect(redirect)
        .timeout(timeout)
        .user_agent("Peckboard-plugin/0.1")
        .dns_resolver(Arc::new(PinnedResolver::new(
            &target.host,
            target.addrs.clone(),
        )))
        .build()
        .map_err(|e| format!("client: {e}"))
}

const HTTP_FETCH_MAX_BYTES: usize = 5 * 1024 * 1024; // 5 MiB body cap
const HTTP_FETCH_TIMEOUT_SECS: u64 = 20;

#[derive(Deserialize)]
struct HttpFetchRequest {
    url: String,
    #[serde(default)]
    method: Option<String>,
    #[serde(default)]
    headers: Option<BTreeMap<String, String>>,
}

/// Whether `ip` is in a range a public-web fetch must never reach — loopback,
/// private (RFC 1918 / ULA), link-local, CGNAT, multicast, unspecified, or
/// otherwise non-globally-routable. IPv6 forms that embed an IPv4 address
/// (mapped, compatible, NAT64, 6to4) are judged by the v4 address they carry,
/// so `::ffff:10.x` / `64:ff9b::a9fe:a9fe` can't sneak past the v4 list.
pub(crate) fn is_blocked_fetch_ip(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_unspecified()
                || v4.is_multicast() // 224.0.0.0/4
                || o[0] == 0 // "this network" 0.0.0.0/8
                || (o[0] == 100 && (o[1] & 0xc0) == 64) // CGNAT 100.64.0.0/10
                || (o[0] == 192 && o[1] == 0 && o[2] == 0) // IETF 192.0.0.0/24
                || (o[0] == 198 && (o[1] & 0xfe) == 18) // benchmarking 198.18.0.0/15
                || o[0] >= 240 // reserved 240.0.0.0/4 + broadcast
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            let embedded = |hi: u16, lo: u16| {
                std::net::Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8)
            };
            // ::ffff:a.b.c.d (mapped) and ::a.b.c.d (compatible; also covers
            // :: and ::1, which land in 0.0.0.0/8).
            if let Some(v4) = v6.to_ipv4() {
                return is_blocked_fetch_ip(&IpAddr::V4(v4));
            }
            // NAT64 well-known prefix 64:ff9b::/96.
            if s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
                return is_blocked_fetch_ip(&IpAddr::V4(embedded(s[6], s[7])));
            }
            // 6to4 2002::/16 carries the v4 address in bits 16..48.
            if s[0] == 0x2002 {
                return is_blocked_fetch_ip(&IpAddr::V4(embedded(s[1], s[2])));
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || (s[0] & 0xfe00) == 0xfc00 // unique-local fc00::/7
                || (s[0] & 0xffc0) == 0xfe80 // link-local fe80::/10
                || v6.is_multicast()
                || (s[0] == 0x64 && s[1] == 0xff9b) // local-use NAT64 64:ff9b:1::/48
                || (s[0] == 0x2001 && s[1] == 0) // Teredo 2001::/32 (obfuscated v4)
                || (s[0] == 0x2001 && s[1] == 0xdb8) // documentation 2001:db8::/32
                || s[..4] == [0x100, 0, 0, 0] // discard-only 100::/64
        }
    }
}

/// What [`perform_outbound_http`] sends: a validated URL with its resolved,
/// pinned address, plus everything request-shaped the two callers
/// (`http_fetch_impl`, `http_request_impl`) are allowed to vary.
struct OutboundHttp {
    url: reqwest::Url,
    host: String,
    pinned: SocketAddr,
    method: reqwest::Method,
    headers: BTreeMap<String, String>,
    body: Option<String>,
    timeout_secs: u64,
    user_agent: &'static str,
}

/// Run one pinned, redirect-less HTTP exchange and shape the response as the
/// host-fn JSON (`{"status","headers","body","truncated","final_url"}`).
/// Policy (methods, IP ranges, timeouts) is the caller's job — this owns only
/// the mechanics: a dedicated `std::thread` with its own current-thread
/// runtime (never nested in the host's tokio worker) and the 5 MiB body cap.
fn perform_outbound_http(req: OutboundHttp) -> Result<serde_json::Value, String> {
    let handle = std::thread::spawn(move || -> Result<serde_json::Value, String> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("runtime: {e}"))?;
        rt.block_on(async move {
            // No system proxy: the connection is pinned to the checked
            // address, which a proxy would bypass. The resolver answers
            // only the pinned name: no other name is ever looked up.
            let client = crate::http_client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(req.timeout_secs))
                .user_agent(req.user_agent)
                .dns_resolver(Arc::new(PinnedResolver::new(&req.host, vec![req.pinned])))
                .build()
                .map_err(|e| format!("client: {e}"))?;
            let mut rb = client.request(req.method, req.url);
            for (k, v) in &req.headers {
                rb = rb.header(k.as_str(), v.as_str());
            }
            if let Some(b) = req.body {
                rb = rb.body(b);
            }
            let mut resp = rb
                .send()
                .await
                .map_err(|e| format!("request failed: {e}"))?;
            let status = resp.status().as_u16();
            let final_url = resp.url().to_string();
            let mut headers = serde_json::Map::new();
            for (k, v) in resp.headers().iter() {
                if let Ok(s) = v.to_str() {
                    headers.insert(
                        k.as_str().to_string(),
                        serde_json::Value::String(s.to_string()),
                    );
                }
            }
            // Stream the body with a hard cap via `chunk()` (no extra deps).
            let mut body: Vec<u8> = Vec::new();
            let mut truncated = false;
            loop {
                match resp.chunk().await {
                    Ok(Some(chunk)) => {
                        let room = HTTP_FETCH_MAX_BYTES.saturating_sub(body.len());
                        if chunk.len() > room {
                            body.extend_from_slice(&chunk[..room]);
                            truncated = true;
                            break;
                        }
                        body.extend_from_slice(&chunk);
                    }
                    Ok(None) => break,
                    Err(e) => return Err(format!("body read failed: {e}")),
                }
            }
            let body_str = String::from_utf8_lossy(&body).into_owned();
            Ok(serde_json::json!({
                "status": status,
                "headers": serde_json::Value::Object(headers),
                "body": body_str,
                "truncated": truncated,
                "final_url": final_url,
            }))
        })
    });
    match handle.join() {
        Ok(v) => v,
        Err(_) => Err("http thread panicked".into()),
    }
}

/// Parse + validate the URL shared by both outbound host functions: http/https
/// only, a host present, resolved via [`ToSocketAddrs`] and pinned. With
/// `require_public` the candidates are filtered through
/// [`is_blocked_fetch_ip`] (the `http_fetch` policy); without it the first
/// resolved address is taken as-is (the `http_request` policy).
fn validate_outbound_url(
    raw: &str,
    require_public: bool,
) -> Result<(reqwest::Url, String, SocketAddr), String> {
    let url = reqwest::Url::parse(raw.trim()).map_err(|e| format!("invalid url: {e}"))?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err("only http and https urls are permitted".into());
    }
    let host = url
        .host_str()
        .ok_or_else(|| "url has no host".to_string())?
        .to_string();
    let port = url.port_or_known_default().unwrap_or(0);
    let mut addrs = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|e| format!("dns resolution failed: {e}"))?;
    let pinned = if require_public {
        addrs
            .find(|a| !is_blocked_fetch_ip(&a.ip()))
            .ok_or_else(|| {
                "host does not resolve to a public address (private/loopback blocked)".to_string()
            })?
    } else {
        addrs
            .next()
            .ok_or_else(|| "host resolved to no addresses".to_string())?
    };
    Ok((url, host, pinned))
}

/// `peckboard_http_fetch` — fetch a public-web URL on the plugin's behalf.
/// Input: `{"url", "method"?: "GET"|"HEAD", "headers"?: {..}}`. Output:
/// `{"status", "headers": {..}, "body", "truncated", "final_url"}` or an
/// `{"error"}` envelope. SSRF-contained: private/loopback targets, non-http
/// schemes, and non-GET/HEAD methods are refused.
pub(crate) fn http_fetch_impl(input: &str) -> String {
    let req: HttpFetchRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };

    let method = req.method.as_deref().unwrap_or("GET").to_ascii_uppercase();
    if method != "GET" && method != "HEAD" {
        return error_json("only GET and HEAD are permitted");
    }
    let method = if method == "HEAD" {
        reqwest::Method::HEAD
    } else {
        reqwest::Method::GET
    };

    let (url, host, pinned) = match validate_outbound_url(&req.url, true) {
        Ok(v) => v,
        Err(e) => return error_json(e),
    };

    match perform_outbound_http(OutboundHttp {
        url,
        host,
        pinned,
        method,
        headers: req.headers.unwrap_or_default(),
        body: None,
        timeout_secs: HTTP_FETCH_TIMEOUT_SECS,
        user_agent: "Peckboard-common-tools/0.1",
    }) {
        Ok(v) => v.to_string(),
        Err(e) => error_json(e),
    }
}

// ── Outbound HTTP request (gated, full-method, LAN-capable) ───────────
//
// `peckboard_http_request` is `http_fetch`'s wider sibling for plugins that
// integrate self-hosted services (an nginx-proxy-manager MCP endpoint on the
// LAN, a homelab API): every standard method, a request body, and — the whole
// point — private/loopback targets are allowed. That is server-side request
// forgery by design, so it sits behind its own `http_request` permission the
// operator must approve at install instead of silently widening `http_fetch`.
// The rest of the fetch containment stays: http/https schemes only, the
// resolved address is pinned for the exchange, redirects are returned
// verbatim, and the body shares the 5 MiB cap.

const HTTP_REQUEST_DEFAULT_TIMEOUT_SECS: u64 = 30;
pub(in crate::plugin) const HTTP_REQUEST_MAX_TIMEOUT_SECS: u64 = 300;

#[derive(Deserialize)]
struct HttpRequestRequest {
    url: String,
    #[serde(default)]
    method: Option<String>,
    #[serde(default)]
    headers: Option<BTreeMap<String, String>>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    timeout_secs: Option<u64>,
}

/// `peckboard_http_request` — perform an HTTP request on the plugin's behalf,
/// private/loopback targets included. Input: `{"url", "method"?: "GET"|"HEAD"
/// |"POST"|"PUT"|"PATCH"|"DELETE", "headers"?: {..}, "body"?,
/// "timeout_secs"?: clamped to 1..=`max_timeout_secs` (default 30)}`.
/// Output: `{"status", "headers":
/// {..}, "body", "truncated", "final_url"}` or an `{"error"}` envelope.
pub(crate) fn http_request_impl(input: &str, max_timeout_secs: u64) -> String {
    let req: HttpRequestRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };

    let method = req.method.as_deref().unwrap_or("GET").to_ascii_uppercase();
    let method = match method.as_str() {
        "GET" => reqwest::Method::GET,
        "HEAD" => reqwest::Method::HEAD,
        "POST" => reqwest::Method::POST,
        "PUT" => reqwest::Method::PUT,
        "PATCH" => reqwest::Method::PATCH,
        "DELETE" => reqwest::Method::DELETE,
        other => return error_json(format!("method '{other}' is not permitted")),
    };

    let (url, host, pinned) = match validate_outbound_url(&req.url, false) {
        Ok(v) => v,
        Err(e) => return error_json(e),
    };

    let timeout_secs = req
        .timeout_secs
        .unwrap_or(HTTP_REQUEST_DEFAULT_TIMEOUT_SECS)
        .clamp(1, max_timeout_secs);

    match perform_outbound_http(OutboundHttp {
        url,
        host,
        pinned,
        method,
        headers: req.headers.unwrap_or_default(),
        body: req.body,
        timeout_secs,
        user_agent: "Peckboard-plugin/0.1",
    }) {
        Ok(v) => v.to_string(),
        Err(e) => error_json(e),
    }
}

/// `http-request` for a WebAssembly plugin: async and cancellable. The
/// capability guard has checked the URL against the plugin's network grant
/// and resolved it; `target` carries that URL and its checked addresses,
/// and the request connects **only** to them (no second DNS lookup). Like
/// [`http_request_impl`], redirects are returned verbatim: a plugin that
/// follows one makes a new `http-request`, which the guard checks again.
/// Every buffered body chunk is reserved on `permit` (the plugin's HTTP
/// broker budget) before it is kept. When `cancel` fires the request is
/// dropped, which aborts the connection; dropping the future does the same.
pub(crate) async fn http_request_plugin(
    input: &str,
    target: Option<&peckboard_plugin_runtime::network::Target>,
    permit: Option<&peckboard_plugin_runtime::broker::HttpPermit>,
    cancel: &peckboard_plugin_runtime::CancelToken,
) -> String {
    let Some(target) = target else {
        return error_json("no checked target for this request");
    };
    let req: HttpRequestRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    let method = req.method.as_deref().unwrap_or("GET").to_ascii_uppercase();
    let method = match method.as_str() {
        "GET" => reqwest::Method::GET,
        "HEAD" => reqwest::Method::HEAD,
        "POST" => reqwest::Method::POST,
        "PUT" => reqwest::Method::PUT,
        "PATCH" => reqwest::Method::PATCH,
        "DELETE" => reqwest::Method::DELETE,
        other => return error_json(format!("method '{other}' is not permitted")),
    };
    let timeout_secs = req
        .timeout_secs
        .unwrap_or(HTTP_REQUEST_DEFAULT_TIMEOUT_SECS)
        .clamp(1, HTTP_REQUEST_MAX_TIMEOUT_SECS);
    let exchange = async {
        // No system proxy (`HTTP(S)_PROXY` of the server's environment):
        // the guard checked these addresses, and a proxy would connect
        // elsewhere. The client resolves nothing itself: only the name the
        // guard checked (the canonical host of `target.url`) answers, with
        // the checked addresses.
        let client = pinned_client(
            target,
            reqwest::redirect::Policy::none(),
            Duration::from_secs(timeout_secs),
        )?;
        let mut rb = client.request(method, target.url.as_str());
        for (k, v) in req.headers.iter().flatten() {
            rb = rb.header(k.as_str(), v.as_str());
        }
        if let Some(b) = req.body {
            rb = rb.body(b);
        }
        let mut resp = rb
            .send()
            .await
            .map_err(|e| format!("request failed: {e}"))?;
        let status = resp.status().as_u16();
        let final_url = resp.url().to_string();
        let mut headers = serde_json::Map::new();
        for (k, v) in resp.headers().iter() {
            if let Ok(s) = v.to_str() {
                headers.insert(
                    k.as_str().to_string(),
                    serde_json::Value::String(s.to_string()),
                );
            }
        }
        let mut body: Vec<u8> = Vec::new();
        let mut truncated = false;
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| format!("body read failed: {e}"))?
        {
            let room = HTTP_FETCH_MAX_BYTES.saturating_sub(body.len());
            let keep = chunk.len().min(room);
            if let Some(p) = permit {
                p.reserve(keep).map_err(|e| e.to_string())?;
            }
            body.extend_from_slice(&chunk[..keep]);
            if keep < chunk.len() {
                truncated = true;
                break;
            }
        }
        Ok::<_, String>(serde_json::json!({
            "status": status,
            "headers": serde_json::Value::Object(headers),
            "body": String::from_utf8_lossy(&body),
            "truncated": truncated,
            "final_url": final_url,
        }))
    };
    tokio::select! {
        biased;
        _ = cancel.as_tokio().cancelled() => {
            error_json("cancelled: the plugin call ended; the request was aborted")
        }
        r = exchange => match r {
            Ok(v) => v.to_string(),
            Err(e) => error_json(e),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peckboard_plugin_runtime::CancelToken;
    use peckboard_plugin_runtime::manifest::manifest::NetworkRequest;
    use peckboard_plugin_runtime::network::{NetPolicy, StaticResolver, Target};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// An HTTP server on loopback answering every connection with
    /// `response`; returns its port.
    async fn serve(response: String) -> u16 {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let response = response.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let _ = s.read(&mut buf).await;
                    let _ = s.write_all(response.as_bytes()).await;
                    let _ = s.shutdown().await;
                });
            }
        });
        port
    }

    /// `pinned.invalid` exists only in the guard's (fixture) resolver: any
    /// lookup through the system resolver fails.
    async fn checked(url: &str) -> Target {
        let resolver =
            StaticResolver::default().with("pinned.invalid", &["127.0.0.1".parse().unwrap()]);
        let policy = NetPolicy::new(
            &NetworkRequest {
                hosts: vec!["pinned.invalid".into()],
                loopback: true,
                ..Default::default()
            },
            &[],
        );
        policy.check_url(url, &resolver).await.unwrap()
    }

    fn error_chain(e: &dyn std::error::Error) -> String {
        let mut out = e.to_string();
        let mut cur = e.source();
        while let Some(s) = cur {
            out.push_str(&format!(": {s}"));
            cur = s.source();
        }
        out
    }

    /// The request names the host the guard checked and connects to the
    /// checked address, even when the plugin wrote the host with a trailing
    /// dot (before, the dotted name missed the pin and went to system DNS).
    #[tokio::test]
    async fn a_trailing_dot_url_reaches_only_the_pinned_address() {
        let port =
            serve("HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\npinned".into())
                .await;
        let target = checked(&format!("http://pinned.invalid.:{port}/x?q=1")).await;
        assert_eq!(target.url.host_str(), Some("pinned.invalid"));
        let out =
            http_request_plugin(r#"{"url":"-"}"#, Some(&target), None, &CancelToken::new()).await;
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["status"], 200, "{out}");
        assert_eq!(v["body"], "pinned", "{out}");
    }

    /// The client resolves nothing but the pinned name: a URL spelled
    /// differently and a redirect to another name both fail at the pinned
    /// resolver, before any DNS lookup.
    #[tokio::test]
    async fn other_names_and_redirect_targets_are_never_resolved() {
        let port = serve(
            "HTTP/1.1 302 Found\r\nLocation: http://unpinned.invalid:9/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .into(),
        )
        .await;
        let target = checked(&format!("http://pinned.invalid:{port}/")).await;
        // A client that follows redirects: the hop's name is refused.
        let client = pinned_client(
            &target,
            reqwest::redirect::Policy::limited(3),
            Duration::from_secs(20),
        )
        .unwrap();
        let err = client.get(target.url.as_str()).send().await.unwrap_err();
        let chain = error_chain(&err);
        assert!(
            chain.contains("'unpinned.invalid' is not the name checked"),
            "{chain}"
        );
        // A URL whose host differs from the pinned one (a trailing dot).
        let dotted = format!("http://pinned.invalid.:{port}/");
        let client = pinned_client(
            &target,
            reqwest::redirect::Policy::none(),
            Duration::from_secs(20),
        )
        .unwrap();
        let err = client.get(&dotted).send().await.unwrap_err();
        let chain = error_chain(&err);
        assert!(
            chain.contains("'pinned.invalid.' is not the name checked"),
            "{chain}"
        );
    }
}
