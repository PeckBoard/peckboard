//! Audit records written by the capability guard.
//!
//! The guard records every denial (collapsed and rate-limited per plugin,
//! see `Guard`) and every allowed network, program, SSH, path and
//! session-control call. [`AuditSink::record`] is called on the plugin
//! call's path, so a sink must only enqueue (the server batches the writes
//! to `plugin_audit` off the call path). An allowed operation is recorded
//! through [`AuditSink::try_record_required`] **before** it runs; when the
//! record cannot be queued the guard refuses the call (fail closed).
//!
//! Audit detail never holds request contents: [`audit_url`] keeps only
//! `scheme://host:port/path` of a URL, with every path segment longer than
//! [`MAX_URL_SEGMENT`] characters replaced by `…` (webhook and bot tokens
//! travel in paths), and [`input_summary`] only a target id and the
//! input's length. [`scrub_detail`] reduces any URL left in a detail (a
//! refusal reason, a server-side record) to that form; the guard,
//! [`LogAudit`] and the server's writer apply it to every detail. Every
//! detail is also capped at [`MAX_DETAIL_BYTES`] ([`cap_detail`], applied
//! by [`clean_detail`]): a plugin-controlled string in a refusal reason can
//! be megabytes long.

use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use url::Url;

/// Whether the guard let a call through.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    /// The host operation was called.
    Allowed,
    /// Refused before the host operation.
    Denied,
}

/// One audit record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AuditEvent {
    /// Plugin id.
    pub plugin_id: String,
    /// Runtime call id (unique per plugin load).
    pub call_id: u64,
    /// Hook the call was delivering.
    pub hook: String,
    /// Import, as `interface#function`.
    pub import: String,
    /// Capability the import needs, if any.
    pub capability: Option<String>,
    /// Allowed or denied.
    pub outcome: Outcome,
    /// What was asked for (allowed) or why it was refused (denied).
    pub detail: String,
    /// Milliseconds since the Unix epoch.
    pub at_ms: u64,
}

impl AuditEvent {
    pub(crate) fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }
}

/// Receives audit records. Must not block.
pub trait AuditSink: Send + Sync + 'static {
    /// Record one event (best effort: a full queue may drop it).
    fn record(&self, event: AuditEvent);

    /// Queue a record that must exist before the operation it describes
    /// runs (an allowed program run, SSH operation, HTTP request, path or
    /// session-control call). Returns the event when it cannot be queued
    /// right now; the guard waits briefly, retries, and then refuses the
    /// call. Never blocks. The default queues through [`Self::record`].
    fn try_record_required(&self, event: AuditEvent) -> Result<(), Box<AuditEvent>> {
        self.record(event);
        Ok(())
    }

    /// Record a summary of denials the guard collapsed: `event` (its detail
    /// says how often, for sinks that keep text only) stands for `count`
    /// further occurrences of the denial whose own detail is `base_detail`.
    /// A sink that stores counts (the server's audit writer) folds them into
    /// that denial's record. Never blocks. The default records `event`.
    fn record_repeated(&self, event: AuditEvent, base_detail: &str, count: u64) {
        let _ = (base_detail, count);
        self.record(event);
    }
}

/// Longest URL path segment an audit record keeps; a longer one (a token)
/// is replaced by `…`.
pub const MAX_URL_SEGMENT: usize = 20;

/// Largest audit detail (and denial reason) recorded, in bytes.
pub const MAX_DETAIL_BYTES: usize = 512;

/// The audit form of a request URL: `scheme://host:port/path`, every path
/// segment longer than [`MAX_URL_SEGMENT`] characters replaced by `…`. User
/// information, query string and fragment (API keys, tokens, signed-URL
/// signatures) are never recorded, and neither are tokens carried in the
/// path (`/bot<TOKEN>/sendMessage`, `/api/webhooks/<id>/<token>`).
pub fn audit_url(url: &Url) -> String {
    let host = match url.host() {
        Some(url::Host::Ipv6(ip)) => format!("[{ip}]"),
        Some(h) => h.to_string(),
        None => String::new(),
    };
    let port = url
        .port_or_known_default()
        .map(|p| format!(":{p}"))
        .unwrap_or_default();
    format!("{}://{host}{port}{}", url.scheme(), redact_path(url.path()))
}

/// `path` with every segment longer than [`MAX_URL_SEGMENT`] characters
/// replaced by `…`.
fn redact_path(path: &str) -> String {
    path.split('/')
        .map(|seg| {
            if seg.chars().count() > MAX_URL_SEGMENT {
                "…"
            } else {
                seg
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// `detail` cut to at most [`MAX_DETAIL_BYTES`] bytes on a character
/// boundary, ending in a marker that says how long it was.
pub fn cap_detail(detail: &str) -> String {
    cut_with_marker(detail, detail.len())
}

/// `text` cut so that it plus the marker naming `total` bytes fits
/// [`MAX_DETAIL_BYTES`] (unchanged when `text` is `total` bytes and fits).
fn cut_with_marker(text: &str, total: usize) -> String {
    if total <= MAX_DETAIL_BYTES && text.len() == total {
        return text.to_string();
    }
    let marker = format!("… [truncated, {total} bytes]");
    let mut end = MAX_DETAIL_BYTES
        .saturating_sub(marker.len())
        .min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{marker}", &text[..end])
}

/// A detail as it is recorded and logged: URLs scrubbed ([`scrub_detail`])
/// and the result capped ([`cap_detail`]). Only the first `8 ×`
/// [`MAX_DETAIL_BYTES`] bytes are scanned for URLs, so a huge detail costs
/// no more than a small one; the rest would be cut anyway.
pub fn clean_detail(detail: &str) -> String {
    if detail.len() <= 8 * MAX_DETAIL_BYTES {
        return cap_detail(&scrub_detail(detail));
    }
    let mut end = 8 * MAX_DETAIL_BYTES;
    while !detail.is_char_boundary(end) {
        end -= 1;
    }
    cut_with_marker(&scrub_detail(&detail[..end]), detail.len())
}

/// `detail` with every URL in it (`scheme://`, up to the next whitespace,
/// quote or angle bracket) reduced to its [`audit_url`] form, or to
/// `scheme://path` without a host. A URL that does not parse becomes
/// `scheme://[unparsed URL]`. User information, query strings and fragments
/// therefore never reach an audit record or the log, whoever wrote the
/// detail.
pub fn scrub_detail(detail: &str) -> String {
    if !detail.contains("://") {
        return detail.to_string();
    }
    let mut out = String::with_capacity(detail.len());
    let mut rest = detail;
    while let Some(pos) = rest.find("://") {
        let head = &rest[..pos];
        // The scheme: the run of scheme characters before `://`, starting
        // at a letter.
        let mut start = head
            .char_indices()
            .rev()
            .take_while(|(_, c)| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
            .last()
            .map_or(pos, |(i, _)| i);
        while start < pos && !head.as_bytes()[start].is_ascii_alphabetic() {
            start += 1;
        }
        let scheme = &head[start..];
        let after = &rest[pos + 3..];
        let end = after
            .find(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | '<' | '>' | '`'))
            .unwrap_or(after.len());
        out.push_str(&head[..start]);
        match Url::parse(&rest[start..pos + 3 + end]) {
            Ok(u) if !scheme.is_empty() && u.host().is_some() => out.push_str(&audit_url(&u)),
            Ok(u) if !scheme.is_empty() => {
                out.push_str(&format!("{}://{}", u.scheme(), u.path()));
            }
            _ => {
                out.push_str(scheme);
                out.push_str("://[unparsed URL]");
            }
        }
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

/// The audit form of a host-call input: the target id (`session_id`) when
/// there is one, and the input's length. The input's text (a message, a
/// prompt) is never recorded.
pub fn input_summary(input: &str) -> String {
    let v: serde_json::Value = serde_json::from_str(input).unwrap_or(serde_json::Value::Null);
    let target = v
        .get("session_id")
        .and_then(serde_json::Value::as_str)
        .filter(|s| {
            s.len() <= 64
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        });
    match target {
        Some(id) => format!("session {id}, input of {} bytes", input.len()),
        None => format!("input of {} bytes", input.len()),
    }
}

/// Keeps every event in memory (tests, the `load` example).
#[derive(Debug, Default)]
pub struct MemoryAudit(Mutex<Vec<AuditEvent>>);

impl MemoryAudit {
    /// An empty sink.
    pub fn new() -> Self {
        Self::default()
    }

    /// All events so far.
    pub fn events(&self) -> Vec<AuditEvent> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Denied events so far.
    pub fn denials(&self) -> Vec<AuditEvent> {
        self.events()
            .into_iter()
            .filter(|e| e.outcome == Outcome::Denied)
            .collect()
    }
}
impl AuditSink for MemoryAudit {
    fn record(&self, event: AuditEvent) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).push(event);
    }
}

/// A sink whose queue is full: required records are refused (tests of the
/// fail-closed path). Best-effort records are kept like [`MemoryAudit`].
#[derive(Debug, Default)]
pub struct FullAudit(pub MemoryAudit);

impl AuditSink for FullAudit {
    fn record(&self, event: AuditEvent) {
        self.0.record(event);
    }
    fn try_record_required(&self, event: AuditEvent) -> Result<(), Box<AuditEvent>> {
        Err(Box::new(event))
    }
}

/// Writes events to the `tracing` log.
#[derive(Debug, Default)]
pub struct LogAudit;

impl AuditSink for LogAudit {
    fn record(&self, e: AuditEvent) {
        let detail = clean_detail(&e.detail);
        match e.outcome {
            Outcome::Allowed => tracing::info!(
                target: "peckboard::plugin::audit",
                plugin = %e.plugin_id, import = %e.import, detail = %detail, "allowed"
            ),
            Outcome::Denied => tracing::warn!(
                target: "peckboard::plugin::audit",
                plugin = %e.plugin_id, import = %e.import, detail = %detail, "denied"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audit_forms_hold_no_secrets() {
        let u =
            Url::parse("https://u:p@api.example.com/v1/x?key=SECRET&access_token=T#frag").unwrap();
        assert_eq!(audit_url(&u), "https://api.example.com:443/v1/x");
        let u = Url::parse("http://[::1]:8080/a?b").unwrap();
        assert_eq!(audit_url(&u), "http://[::1]:8080/a");
        let input = r#"{"session_id":"abc-1","text":"my password is hunter2"}"#;
        let s = input_summary(input);
        assert_eq!(s, format!("session abc-1, input of {} bytes", input.len()));
        assert!(!s.contains("hunter2"));
        let s = input_summary(r#"{"session_id":"a b\"; x","text":"t"}"#);
        assert!(s.starts_with("input of"), "{s}");
        assert_eq!(input_summary("not json"), "input of 8 bytes");
    }

    /// M3 (branch review 2): whatever wrote a detail, no URL in it keeps
    /// user information, a query string or a fragment.
    #[test]
    fn scrub_detail_strips_query_and_userinfo_from_every_url() {
        assert_eq!(
            scrub_detail(
                "origin setting 'base' set to https://u:p@h.example:8443/x?key=S#f by operator a"
            ),
            "origin setting 'base' set to https://h.example:8443/x by operator a"
        );
        assert_eq!(
            scrub_detail("redirect to 'http://a.example/?t=S' and ssh://root:pw@[::1]:2222/x?y=S"),
            "redirect to 'http://a.example:80/' and ssh://[::1]:2222/x"
        );
        assert_eq!(
            scrub_detail("(see:https://h.example/a,b?token=S)"),
            "(see:https://h.example:443/a,b"
        );
        // Already in audit form: unchanged.
        let clean = "POST https://api.example.com:443/v1/x";
        assert_eq!(scrub_detail(clean), clean);
        assert_eq!(
            scrub_detail("program 'git', 3 arguments"),
            "program 'git', 3 arguments"
        );
        // Unparseable or scheme-less: the rest of the token is dropped.
        assert_eq!(
            scrub_detail("x http://[bad?key=S y"),
            "x http://[unparsed URL] y"
        );
        assert_eq!(
            scrub_detail("at ://h?key=S end"),
            "at ://[unparsed URL] end"
        );
        assert_eq!(scrub_detail("file:///etc/x?q=S"), "file:///etc/x");
        for s in [
            "https://u:p@h.example/x?key=S",
            "a ws://h.example/?key=S b",
            "9https://h.example/?key=S",
        ] {
            assert!(!scrub_detail(s).contains('S'), "{s} -> {}", scrub_detail(s));
        }
    }

    /// A13 follow-up, Low 1: tokens carried in URL paths (Telegram bot,
    /// Slack and Discord webhooks) are not recorded; scheme, host, port and
    /// short segments stay.
    #[test]
    fn long_path_segments_are_redacted() {
        let cases = [
            (
                "https://api.telegram.org/bot123456789:AAHdqTcvCH1vGWJxfSeofSAs0K5PALDsaw/sendMessage",
                "https://api.telegram.org:443/…/sendMessage",
            ),
            (
                "https://hooks.example.com/services/T00000000/B00000000/XXXXXXXXXXXXXXXXXXXXXXXX",
                "https://hooks.example.com:443/services/T00000000/B00000000/…",
            ),
            (
                "https://discord.com/api/webhooks/123456789012345678/abcdefghijklmnopqrstuvwxyz0123456789",
                "https://discord.com:443/api/webhooks/123456789012345678/…",
            ),
            (
                "http://127.0.0.1:7781/api/v1/printers",
                "http://127.0.0.1:7781/api/v1/printers",
            ),
        ];
        for (raw, want) in cases {
            assert_eq!(audit_url(&Url::parse(raw).unwrap()), want, "{raw}");
            assert_eq!(scrub_detail(&format!("POST {raw}")), format!("POST {want}"));
        }
    }

    /// A13 follow-up, Medium 3: a 4 MiB plugin-controlled reason becomes at
    /// most 512 bytes, cut on a character boundary, with a marker.
    #[test]
    fn details_are_capped_at_512_bytes() {
        let huge = format!("setting '{}' is not declared", "é".repeat(2 * 1024 * 1024));
        assert!(huge.len() > 4 * 1024 * 1024);
        for capped in [cap_detail(&huge), clean_detail(&huge)] {
            assert!(capped.len() <= MAX_DETAIL_BYTES, "{}", capped.len());
            assert!(capped.starts_with("setting 'éé"), "{capped}");
            assert!(
                capped.ends_with(&format!("… [truncated, {} bytes]", huge.len())),
                "{capped}"
            );
        }
        assert_eq!(cap_detail("short"), "short");
        assert_eq!(
            clean_detail("see https://h.example/x?k=S"),
            "see https://h.example:443/x"
        );
    }
}
