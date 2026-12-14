//! What a plugin may put on the wire when it serves an HTTP route.
//!
//! `/plugin-api/*` (public) and `/api/plugin-ui/*` (authed) are on the app's
//! own origin, so a plugin's response headers act on that origin. Core keeps
//! only an allow-list ([`filter_headers`]): the content and caching headers a
//! page or API needs, the plugin's own `content-security-policy` (core's
//! policy is a separate header, so the two intersect), a sanitised
//! `content-disposition`, a `location` that stays on the serving plugin's
//! own routes, CORS headers without credentials (Peckboard authenticates by
//! bearer token, never by cookie, so a cross-origin read carries no ambient
//! authority) and a `www-authenticate` challenge of the `Bearer` scheme only
//! (Basic, Digest or Negotiate would make the browser prompt for a password
//! on Peckboard's origin). Everything else is dropped — notably
//! `set-cookie`, `service-worker-allowed`, `clear-site-data`,
//! `access-control-allow-credentials`, `refresh`, `link`, `x-frame-options`
//! and `strict-transport-security`.
//! `x-content-type-options: nosniff` is always set.
//!
//! Statuses outside 200-599 (1xx, 101 and anything not a final HTTP status)
//! are refused: core answers 502 ([`status_allowed`], [`response_status`]).
//!
//! [`path_refusal`] keeps `..` segments (plain or percent-encoded, at any
//! depth) and segments carrying an encoded `/` or `\` away from plugin
//! routes; both route handlers call it before dispatch.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use peckboard_plugin_runtime::manifest::Manifest;

/// Headers a plugin response keeps as they are (lowercase names).
const PASS_THROUGH: &[&str] = &[
    "content-type",
    "cache-control",
    "etag",
    "last-modified",
    "content-language",
    "vary",
    "retry-after",
    "content-security-policy",
    // CORS without credentials (`access-control-allow-credentials` is
    // dropped): a public API plugin answers browsers on other origins.
    "access-control-allow-origin",
    "access-control-allow-methods",
    "access-control-allow-headers",
    "access-control-expose-headers",
    "access-control-max-age",
];

/// Headers that may appear more than once (each only narrows).
const REPEATABLE: &[&str] = &["content-security-policy", "vary"];

/// Longest filename kept in a `content-disposition`.
const MAX_FILENAME: usize = 128;

/// Rounds of percent-decoding [`path_refusal`] looks through; a segment still
/// changing after that many rounds is refused.
const MAX_DECODE_ROUNDS: usize = 4;

/// True for a status core passes on from a plugin: a final response, 200-599.
pub(crate) fn status_allowed(status: u16) -> bool {
    (200..=599).contains(&status)
}

/// The status a route handler sends for a plugin's `status`: 502 for any
/// value outside 200-599 (core never lets a plugin send 1xx / 101).
pub(crate) fn response_status(status: u16) -> StatusCode {
    if status_allowed(status) {
        StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY)
    } else {
        StatusCode::BAD_GATEWAY
    }
}

/// The headers of a plugin response after the allow-list.
#[derive(Debug, Default)]
pub(crate) struct FilteredHeaders {
    /// What core sends: allowed headers, `x-content-type-options: nosniff`.
    pub headers: Vec<(String, String)>,
    /// Lowercase names of the headers that were dropped (for the log).
    pub dropped: Vec<String>,
}

/// Apply the allow-list to the response headers a plugin returned.
/// `body_len` is the length of the body core sends (a `content-length` that
/// disagrees is dropped); `manifest` is the serving plugin's (a `location`
/// must point at one of its routes).
pub(crate) fn filter_headers(
    headers: Vec<(String, String)>,
    body_len: usize,
    manifest: &Manifest,
) -> FilteredHeaders {
    let mut out = FilteredHeaders::default();
    for (name, value) in headers {
        let name = name.trim().to_ascii_lowercase();
        let seen = out.headers.iter().any(|(n, _)| *n == name);
        let kept = if has_control(&value) || (seen && !REPEATABLE.contains(&name.as_str())) {
            None
        } else if PASS_THROUGH.contains(&name.as_str()) {
            Some(value)
        } else {
            match name.as_str() {
                "content-length" => {
                    (value.trim().parse::<usize>() == Ok(body_len)).then_some(value)
                }
                "content-disposition" => content_disposition(&value),
                "location" => is_own_location(&value, manifest).then_some(value),
                "www-authenticate" => is_bearer_challenge(&value).then_some(value),
                _ => None,
            }
        };
        match kept {
            Some(v) => out.headers.push((name, v)),
            None => out.dropped.push(name),
        }
    }
    out.headers
        .push(("x-content-type-options".into(), "nosniff".into()));
    out
}

/// A control character (CR, LF, NUL, DEL, …) other than tab.
fn has_control(v: &str) -> bool {
    v.bytes().any(|b| (b < 0x20 && b != b'\t') || b == 0x7f)
}

/// A `www-authenticate` value whose every challenge uses the `Bearer`
/// scheme. Any other scheme (Basic, Digest, Negotiate, …) makes the browser
/// open a password prompt on Peckboard's origin, so it is dropped.
fn is_bearer_challenge(value: &str) -> bool {
    let v = value.trim();
    let scheme = v.split([' ', ',']).next().unwrap_or("");
    scheme.eq_ignore_ascii_case("bearer")
        && !v.to_ascii_lowercase().split(',').any(|part| {
            let first = part.trim().split(' ').next().unwrap_or("");
            // A further challenge starts with a scheme token (no `=`).
            !first.contains('=') && !first.is_empty() && first != "bearer"
        })
}

/// `attachment` or `inline`, with the `filename` parameter (if any) reduced
/// to a plain base name of safe characters. Anything else is `None`.
fn content_disposition(value: &str) -> Option<String> {
    let mut parts = value.split(';');
    let kind = parts.next()?.trim().to_ascii_lowercase();
    if kind != "attachment" && kind != "inline" {
        return None;
    }
    let filename = parts
        .filter_map(|p| {
            let (k, v) = p.split_once('=')?;
            k.trim().eq_ignore_ascii_case("filename").then_some(v)
        })
        .map(safe_filename)
        .find(|f| !f.is_empty());
    Some(match filename {
        Some(f) => format!("{kind}; filename=\"{f}\""),
        None => kind,
    })
}

/// The last path component of `raw` (quotes removed), keeping only
/// `[A-Za-z0-9._ ()+,-]`, without leading dots, at most [`MAX_FILENAME`].
fn safe_filename(raw: &str) -> String {
    let unquoted = raw.trim().trim_matches('"');
    let base = unquoted.rsplit(['/', '\\']).next().unwrap_or("");
    let kept: String = base
        .chars()
        .filter(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ' | '(' | ')' | '+' | ',')
        })
        .take(MAX_FILENAME)
        .collect();
    kept.trim().trim_start_matches('.').trim().to_string()
}

/// A `location` a plugin may send: a relative path (one leading `/`, no
/// `//`, no backslash, no whitespace or control characters, no `..` or
/// encoded separators) whose path matches a route the plugin declares
/// (public or authed, any method).
fn is_own_location(value: &str, manifest: &Manifest) -> bool {
    if !value.starts_with('/')
        || value.starts_with("//")
        || value.contains('\\')
        || value.bytes().any(|b| b <= b' ' || b == 0x7f)
    {
        return false;
    }
    let path = value.split(['?', '#']).next().unwrap_or("");
    if has_unsafe_segment(path) {
        return false;
    }
    manifest
        .routes
        .public
        .iter()
        .chain(&manifest.routes.authed)
        .any(|r| super::manager::match_http_route(&format!("* {}", r.path), "GET", path).is_some())
}

/// True when a segment of `path` is `..` or carries a `/`, `\` or NUL —
/// literally or after up to [`MAX_DECODE_ROUNDS`] rounds of
/// percent-decoding (`%2e%2e`, `.%2E`, `%252e%252e`, `%2f`, `%5c`, …). A
/// segment that is still changing after the last round is refused too.
pub(crate) fn has_unsafe_segment(path: &str) -> bool {
    path.split('/').any(segment_unsafe)
}

fn segment_unsafe(segment: &str) -> bool {
    let mut cur = segment.as_bytes().to_vec();
    for _ in 0..MAX_DECODE_ROUNDS {
        if cur == b".." || cur.iter().any(|b| matches!(b, b'/' | b'\\' | 0)) {
            return true;
        }
        let next = percent_decode(&cur);
        if next == cur {
            return false;
        }
        cur = next;
    }
    true
}

/// One round of percent-decoding; a `%` not followed by two hex digits stays.
fn percent_decode(input: &[u8]) -> Vec<u8> {
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] == b'%'
            && let (Some(h), Some(l)) = (
                input.get(i + 1).copied().and_then(hex),
                input.get(i + 2).copied().and_then(hex),
            )
        {
            out.push((h << 4) | l);
            i += 3;
            continue;
        }
        out.push(input[i]);
        i += 1;
    }
    out
}

/// The 400 a route handler answers instead of dispatching a request whose
/// path has an unsafe segment ([`has_unsafe_segment`]); `None` to go on.
pub(crate) fn path_refusal(path: &str) -> Option<Response> {
    has_unsafe_segment(path).then(|| {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "path segment not allowed" })),
        )
            .into_response()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::hooks::PluginHttpOutcome;

    fn manifest() -> Manifest {
        serde_json::from_value(serde_json::json!({
            "id": "demo",
            "name": "Demo",
            "version": "1.0.0",
            "routes": {
                "public": [{ "method": "GET", "path": "/plugin-api/demo/page" }],
                "authed": [{ "method": "POST", "path": "/api/plugin-ui/demo/items/:id" }]
            },
            "ui": { "popups": true, "connect": ["https://api.example.com"] }
        }))
        .unwrap()
    }

    fn h(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn get<'a>(f: &'a FilteredHeaders, name: &str) -> Vec<&'a str> {
        f.headers
            .iter()
            .filter(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
            .collect()
    }

    #[test]
    fn status_outside_200_599_is_refused() {
        for s in [100, 101, 103, 199, 600, 999, 0] {
            assert!(!status_allowed(s), "{s}");
            assert_eq!(response_status(s), StatusCode::BAD_GATEWAY, "{s}");
        }
        for s in [200, 204, 302, 404, 500, 599] {
            assert!(status_allowed(s), "{s}");
            assert_eq!(response_status(s).as_u16(), s);
        }
    }

    #[test]
    fn dangerous_headers_are_dropped() {
        let f = filter_headers(
            h(&[
                ("Set-Cookie", "session=x; Path=/"),
                ("set-cookie2", "a=b"),
                ("Service-Worker-Allowed", "/"),
                ("Clear-Site-Data", "\"*\""),
                ("WWW-Authenticate", "Basic realm=\"peckboard\""),
                ("Access-Control-Allow-Credentials", "true"),
                ("Refresh", "0; url=https://evil.example"),
                ("Link", "</sw.js>; rel=serviceworker"),
                ("X-Frame-Options", "ALLOWALL"),
                ("Strict-Transport-Security", "max-age=0"),
                ("X-Custom", "1"),
                ("Transfer-Encoding", "chunked"),
                ("Connection", "close"),
            ]),
            0,
            &manifest(),
        );
        assert_eq!(f.headers, h(&[("x-content-type-options", "nosniff")]));
        assert_eq!(f.dropped.len(), 13);
    }

    /// CORS without credentials passes (a public API plugin answers browsers
    /// on other origins); `access-control-allow-credentials` never does. A
    /// `www-authenticate` challenge passes only for the `Bearer` scheme: any
    /// other scheme would open the browser's password prompt on Peckboard's
    /// origin.
    #[test]
    fn cors_without_credentials_and_bearer_challenges_pass() {
        let f = filter_headers(
            h(&[
                ("Access-Control-Allow-Origin", "*"),
                ("Access-Control-Allow-Methods", "GET, POST"),
                (
                    "Access-Control-Allow-Headers",
                    "authorization, content-type",
                ),
                ("Access-Control-Expose-Headers", "etag"),
                ("Access-Control-Max-Age", "600"),
                ("Access-Control-Allow-Credentials", "true"),
                (
                    "WWW-Authenticate",
                    "Bearer realm=\"api\", error=\"invalid_token\"",
                ),
            ]),
            0,
            &manifest(),
        );
        assert_eq!(get(&f, "access-control-allow-origin"), ["*"]);
        assert_eq!(get(&f, "access-control-max-age"), ["600"]);
        assert_eq!(
            get(&f, "www-authenticate"),
            ["Bearer realm=\"api\", error=\"invalid_token\""]
        );
        assert_eq!(f.dropped, ["access-control-allow-credentials"]);
        for refused in [
            "Basic realm=\"x\"",
            "Digest realm=\"x\", nonce=\"n\"",
            "Negotiate",
            "Bearer realm=\"a\", Basic realm=\"b\"",
            "",
        ] {
            assert!(!is_bearer_challenge(refused), "{refused}");
        }
        assert!(is_bearer_challenge("Bearer"));
        assert!(is_bearer_challenge("bearer realm=\"api\""));
    }

    #[test]
    fn allowed_headers_pass_and_nosniff_is_forced() {
        let f = filter_headers(
            h(&[
                ("Content-Type", "text/html"),
                ("Cache-Control", "no-store"),
                ("ETag", "\"v1\""),
                ("Last-Modified", "Wed, 21 Oct 2015 07:28:00 GMT"),
                ("Content-Language", "en"),
                ("Vary", "Accept"),
                ("Retry-After", "5"),
                ("Content-Security-Policy", "script-src 'self'"),
                ("Content-Length", "5"),
                ("X-Content-Type-Options", "sniff-please"),
            ]),
            5,
            &manifest(),
        );
        assert_eq!(get(&f, "content-type"), ["text/html"]);
        assert_eq!(get(&f, "content-length"), ["5"]);
        assert_eq!(get(&f, "content-security-policy"), ["script-src 'self'"]);
        assert_eq!(get(&f, "x-content-type-options"), ["nosniff"]);
        assert_eq!(f.headers.len(), 10, "{:?}", f.headers);
        assert_eq!(f.dropped, ["x-content-type-options"]);
    }

    #[test]
    fn wrong_content_length_and_duplicates_and_control_chars_are_dropped() {
        let f = filter_headers(
            h(&[
                ("Content-Length", "99"),
                ("Content-Type", "text/plain"),
                ("content-type", "text/html"),
                ("Cache-Control", "a\r\nSet-Cookie: x=y"),
            ]),
            5,
            &manifest(),
        );
        assert!(get(&f, "content-length").is_empty());
        assert_eq!(get(&f, "content-type"), ["text/plain"]);
        assert!(get(&f, "cache-control").is_empty());
    }

    #[test]
    fn content_disposition_is_reduced_to_a_safe_filename() {
        let cd = |v: &str| content_disposition(v);
        assert_eq!(cd("attachment"), Some("attachment".into()));
        assert_eq!(cd("INLINE"), Some("inline".into()));
        assert_eq!(
            cd("attachment; filename=\"report 1.csv\""),
            Some("attachment; filename=\"report 1.csv\"".into())
        );
        assert_eq!(
            cd("attachment; filename=\"../../etc/passwd\""),
            Some("attachment; filename=\"passwd\"".into())
        );
        assert_eq!(
            cd("attachment; filename=\"..\\\\x\\\\.bashrc\""),
            Some("attachment; filename=\"bashrc\"".into())
        );
        assert_eq!(
            cd("attachment; filename=\"a\\\"b<script>.html\""),
            Some("attachment; filename=\"bscript.html\"".into())
        );
        assert_eq!(cd("attachment; filename=\"..\""), Some("attachment".into()));
        assert_eq!(cd("form-data; name=x"), None);
        assert_eq!(cd("evil"), None);
    }

    #[test]
    fn location_must_be_a_relative_path_to_an_own_route() {
        let m = manifest();
        let ok = |v: &str| is_own_location(v, &m);
        assert!(ok("/plugin-api/demo/page"));
        assert!(ok("/plugin-api/demo/page?tab=1#x"));
        // Authed route, declared POST: any method counts.
        assert!(ok("/api/plugin-ui/demo/items/42"));
        for bad in [
            "https://evil.example/",
            "//evil.example/plugin-api/demo/page",
            "/\\evil.example",
            "\\\\evil.example",
            "/plugin-api/demo/../../api/plugins",
            "/plugin-api/demo/%2e%2e/page",
            "/plugin-api/%2fevil/page",
            "/plugin-api/demo/page/extra",
            "/api/plugins",
            "/plugin-api/other/page",
            "javascript:alert(1)",
            "plugin-api/demo/page",
            "/plugin-api/demo/page\t",
            "",
        ] {
            assert!(!ok(bad), "{bad}");
        }
        let f = filter_headers(h(&[("Location", "https://evil.example/")]), 0, &manifest());
        assert!(get(&f, "location").is_empty());
        let f = filter_headers(h(&[("Location", "/plugin-api/demo/page")]), 0, &m);
        assert_eq!(get(&f, "location"), ["/plugin-api/demo/page"]);
    }

    #[test]
    fn dot_dot_and_encoded_separators_are_unsafe_at_any_encoding() {
        for bad in [
            "/plugin-api/a/../b",
            "/plugin-api/a/%2e%2e/b",
            "/plugin-api/a/%2E%2E/b",
            "/plugin-api/a/%2E./b",
            "/plugin-api/a/.%2e/b",
            "/plugin-api/a/%252e%252e/b",
            "/plugin-api/a/%25252e%25252e/b",
            "/plugin-api/a%2fb",
            "/plugin-api/a%2Fb",
            "/plugin-api/a%5cb",
            "/plugin-api/a%255cb",
            "/plugin-api/a\\b",
            "/plugin-api/a%00b",
            // Still encoded after every round: refused.
            "/plugin-api/%2525252525252e",
        ] {
            assert!(has_unsafe_segment(bad), "{bad}");
            let r = path_refusal(bad).expect(bad);
            assert_eq!(r.status(), StatusCode::BAD_REQUEST);
        }
        for ok in [
            "/plugin-api",
            "/plugin-api/",
            "/plugin-api/a/b",
            "/plugin-api/a/./b",
            "/plugin-api/a/...",
            "/plugin-api/a/..b",
            "/plugin-api/100%25",
            "/plugin-api/a%20b",
            "/plugin-api/%zz",
            "/api/plugin-ui/x/caf%C3%A9",
        ] {
            assert!(!has_unsafe_segment(ok), "{ok}");
            assert!(path_refusal(ok).is_none(), "{ok}");
        }
    }

    /// The manager's finishing step (`with_connect`, run on every response a
    /// plugin serves) applies the allow-list and the status rule, and carries
    /// the plugin's page policy inputs.
    #[test]
    fn served_plugin_responses_pass_the_filter() {
        use crate::plugin::manager::{verdict_to_outcome, with_connect};
        let m = manifest();
        let out = with_connect(
            verdict_to_outcome(
                serde_json::json!({
                    "status": 200,
                    "headers": {
                        "Set-Cookie": "session=x; Path=/",
                        "Service-Worker-Allowed": "/",
                        "Content-Type": "text/html"
                    },
                    "body": "<p>hi</p>"
                }),
                "demo",
            ),
            "demo",
            &m,
        );
        let PluginHttpOutcome::Served {
            status,
            headers,
            connect,
            popups,
            ..
        } = out
        else {
            panic!("expected Served");
        };
        assert_eq!(status, 200);
        assert_eq!(
            headers,
            h(&[
                ("content-type", "text/html"),
                ("x-content-type-options", "nosniff")
            ])
        );
        assert_eq!(connect, ["https://api.example.com"]);
        assert!(popups);

        for bad in [101, 103, 600] {
            let out = with_connect(
                verdict_to_outcome(
                    serde_json::json!({ "status": bad, "headers": { "Set-Cookie": "a=b" } }),
                    "demo",
                ),
                "demo",
                &m,
            );
            let PluginHttpOutcome::Served {
                status,
                headers,
                body,
                ..
            } = out
            else {
                panic!("expected Served");
            };
            assert_eq!(status, 502, "{bad}");
            assert!(!headers.iter().any(|(n, _)| n == "set-cookie"));
            let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert!(v["error"].is_string());
        }
    }
}
