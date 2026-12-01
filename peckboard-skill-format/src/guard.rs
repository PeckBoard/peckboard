//! Proprietary-content guard: refuses skill / team-memory text that would
//! leak a credential or an internal detail into a shared repo.
//!
//! Applied by PeckBoard to public publishes, team publishes and team-memory
//! writes, and by the public skills hub to every publish. The credential
//! shapes are the ones PeckBoard's `service::redact` masks in mirrored chat
//! (known token prefixes, PEM private keys, `secret=…` assignments,
//! high-entropy runs — copied in [`crate::patterns`]) plus, when the caller
//! supplies them, the values of every configured instance secret
//! ([`SecretValues`]). On top: emails, private / internal IPs and
//! hostnames, and absolute home-directory paths, which identify a person or
//! a network.
//!
//! A best-effort denylist: a reviewer still reads what goes public.
//! Findings never echo the matched value — the excerpt redacts it.

use std::net::Ipv4Addr;
use std::sync::OnceLock;

use regex::Regex;

use crate::format::{DepSource, PresetDependency, SkillDoc};
use crate::patterns;

/// One reason the text was refused. `line` is 1-based (0 = frontmatter
/// metadata, see [`scan_document`]).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Finding {
    pub line: usize,
    pub kind: String,
    pub excerpt: String,
}

/// The configured secret values of an instance (PeckBoard: every env-var
/// value from every scope, sensitive host env, the server's own keys).
pub trait SecretValues {
    /// No values configured: the secret pass is skipped.
    fn is_empty(&self) -> bool;
    /// `line` with every configured secret value masked, plus the byte
    /// offset of the first mask (the excerpt is centred on it); `None` when
    /// the line holds no secret.
    fn mask_line(&self, line: &str) -> Option<(String, usize)>;
}

/// No instance secrets (the public hub, which holds none of the user's).
pub struct NoSecrets;

impl SecretValues for NoSecrets {
    fn is_empty(&self) -> bool {
        true
    }
    fn mask_line(&self, _line: &str) -> Option<(String, usize)> {
        None
    }
}

pub const REDACTED: &str = "[REDACTED]";
const EXCERPT_MAX: usize = 120;

fn email_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\b[A-Za-z0-9._%+-]+@((?:[A-Za-z0-9-]+\.)+[A-Za-z]{2,})\b").expect("email")
    })
}

fn ipv4_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\b(?:\d{1,3}\.){3}\d{1,3}\b").expect("ipv4"))
}

fn internal_host_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)\b(?:[a-z0-9](?:[a-z0-9-]*[a-z0-9])?\.)+(?:internal|local|corp|lan|intranet|home\.arpa)\b",
        )
        .expect("host")
    })
}

fn home_path_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?:/home/|/Users/|(?i:[A-Z]:\\+Users\\+))([A-Za-z0-9._-]+)").expect("home")
    })
}

/// Domains reserved for documentation (RFC 2606 / 6761) — an address there
/// is an example, not a person.
fn is_example_domain(domain: &str) -> bool {
    let d = domain.to_ascii_lowercase();
    ["example.com", "example.org", "example.net"]
        .iter()
        .any(|e| d == *e || d.ends_with(&format!(".{e}")))
        || [".example", ".test", ".invalid", ".localhost"]
            .iter()
            .any(|t| d.ends_with(t))
}

/// Placeholder user names in documentation paths (`/home/user/...`).
fn is_placeholder_user(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "user"
            | "username"
            | "you"
            | "yourname"
            | "your-name"
            | "me"
            | "name"
            | "example"
            | "runner"
            | "ubuntu"
            | "linuxbrew"
    )
}

/// A `secret=value` whose value is a placeholder, not a credential.
fn is_placeholder_value(v: &str) -> bool {
    let v = v.trim_matches(['"', '\'']);
    let lower = v.to_ascii_lowercase();
    v.len() < 8
        || v.contains(['<', '>', '$', '{', '}', '*', '%'])
        || [
            "xxx",
            "your",
            "example",
            "changeme",
            "placeholder",
            "redacted",
            "...",
            "dummy",
        ]
        .iter()
        .any(|p| lower.contains(p))
        || !(v.bytes().any(|b| b.is_ascii_digit()) && v.bytes().any(|b| b.is_ascii_alphabetic()))
}

fn ip_is_internal(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    ip.is_private()
        || ip.is_link_local()
        // Carrier-grade NAT / Tailscale tailnet addresses.
        || (o[0] == 100 && (64..=127).contains(&o[1]))
}

fn token_kind(m: &str) -> &'static str {
    if m.starts_with("gh") || m.starts_with("github_pat_") {
        "github_token"
    } else if m.starts_with("sk-ant-") {
        "anthropic_key"
    } else if m.starts_with("sk-") {
        "openai_key"
    } else if m.starts_with("xox") {
        "slack_token"
    } else if m.starts_with("AKIA") {
        "aws_access_key"
    } else {
        "api_token"
    }
}

/// The line with byte range `[start, end)` replaced, cut to a readable
/// window around it.
fn excerpt(line: &str, start: usize, end: usize) -> String {
    let red = format!("{}{REDACTED}{}", &line[..start], &line[end..]);
    window(&red, start)
}

fn window(text: &str, focus: usize) -> String {
    let text = text.trim_end();
    if text.chars().count() <= EXCERPT_MAX {
        return text.trim().to_string();
    }
    let mut from = focus.saturating_sub(EXCERPT_MAX / 2).min(text.len());
    while from > 0 && !text.is_char_boundary(from) {
        from -= 1;
    }
    let tail: String = text[from..].chars().take(EXCERPT_MAX).collect();
    format!("{}{}", if from > 0 { "…" } else { "" }, tail.trim())
}

/// The byte range of the team id in a preset's `requires:` line
/// (`- skill <name> <version> team:<id>`). A team id is a public identifier
/// that looks like a key; it is exempt only on a line that is exactly a
/// dependency.
fn dependency_team_id(line: &str) -> Option<(usize, usize)> {
    let item = line.trim().strip_prefix("- ")?;
    let item = item.trim().trim_matches(['"', '\'']);
    let DepSource::Team(id) = PresetDependency::parse(item).ok()?.source else {
        return None;
    };
    let start = line.rfind(&id)?;
    Some((start, start + id.len()))
}

/// Scan `text`. `secrets` holds the instance's configured secret values;
/// pass [`NoSecrets`] to skip that pass.
pub fn scan<S: SecretValues + ?Sized>(text: &str, secrets: &S) -> Vec<Finding> {
    let mut findings: Vec<Finding> = Vec::new();

    // Multi-line: PEM private keys.
    for m in patterns::pem_re().find_iter(text) {
        let line = text[..m.start()].matches('\n').count() + 1;
        findings.push(Finding {
            line,
            kind: "private_key".into(),
            excerpt: "-----BEGIN … PRIVATE KEY----- [REDACTED]".into(),
        });
    }

    for (idx, line) in text.lines().enumerate() {
        let n = idx + 1;
        // Ranges already reported on this line, so one value isn't counted
        // twice (a GitHub token is also a high-entropy run).
        let mut taken: Vec<(usize, usize)> = Vec::new();
        let overlaps = |taken: &[(usize, usize)], s: usize, e: usize| {
            taken.iter().any(|&(a, b)| s < b && a < e)
        };
        let mut push = |taken: &mut Vec<(usize, usize)>, kind: &str, s: usize, e: usize| {
            taken.push((s, e));
            findings.push(Finding {
                line: n,
                kind: kind.to_string(),
                excerpt: excerpt(line, s, e),
            });
        };

        if line.contains("PRIVATE KEY-----") {
            taken.push((0, line.len()));
        }
        // A dependency's team id: not reported, and not looked at again.
        taken.extend(dependency_team_id(line));
        for m in patterns::token_re().find_iter(line) {
            if !overlaps(&taken, m.start(), m.end()) {
                push(&mut taken, token_kind(m.as_str()), m.start(), m.end());
            }
        }
        for m in patterns::jwt_re().find_iter(line) {
            if !overlaps(&taken, m.start(), m.end()) {
                push(&mut taken, "jwt", m.start(), m.end());
            }
        }
        for c in patterns::assignment_re().captures_iter(line) {
            let v = c.get(3).expect("value group");
            if !overlaps(&taken, v.start(), v.end()) && !is_placeholder_value(v.as_str()) {
                push(&mut taken, "secret_assignment", v.start(), v.end());
            }
        }
        for m in patterns::long_run_re().find_iter(line) {
            if !overlaps(&taken, m.start(), m.end()) && patterns::looks_random(m.as_str()) {
                push(&mut taken, "high_entropy", m.start(), m.end());
            }
        }
        for c in email_re().captures_iter(line) {
            let m = c.get(0).expect("match");
            let domain = c.get(1).map(|d| d.as_str()).unwrap_or("");
            let local = &m.as_str()[..m.as_str().find('@').unwrap_or(0)];
            if overlaps(&taken, m.start(), m.end())
                || is_example_domain(domain)
                || matches!(local, "git" | "noreply" | "no-reply")
            {
                continue;
            }
            push(&mut taken, "email", m.start(), m.end());
        }
        for m in ipv4_re().find_iter(line) {
            if overlaps(&taken, m.start(), m.end()) {
                continue;
            }
            if let Ok(ip) = m.as_str().parse::<Ipv4Addr>()
                && ip_is_internal(ip)
            {
                push(&mut taken, "private_ip", m.start(), m.end());
            }
        }
        for m in internal_host_re().find_iter(line) {
            let host = m.as_str().to_ascii_lowercase();
            if overlaps(&taken, m.start(), m.end()) || host == "host.docker.internal" {
                continue;
            }
            push(&mut taken, "internal_host", m.start(), m.end());
        }
        for c in home_path_re().captures_iter(line) {
            let m = c.get(0).expect("match");
            let user = c.get(1).map(|u| u.as_str()).unwrap_or("");
            if overlaps(&taken, m.start(), m.end()) || is_placeholder_user(user) {
                continue;
            }
            push(&mut taken, "home_path", m.start(), m.end());
        }
        if !secrets.is_empty()
            && let Some((masked, focus)) = secrets.mask_line(line)
        {
            findings.push(Finding {
                line: n,
                kind: "configured_secret".into(),
                excerpt: window(&masked, focus),
            });
        }
    }
    findings.sort_by_key(|f| f.line);
    findings
}

/// [`scan`] for a document whose `body` the user wrote and whose metadata
/// (name, description, tags, title — `meta`) rides in frontmatter. Body
/// findings keep the body's own 1-based line numbers (what the user sees in
/// the editor); metadata findings are reported as line 0.
pub fn scan_document<S: SecretValues + ?Sized>(
    meta: &str,
    body: &str,
    secrets: &S,
) -> Vec<Finding> {
    let mut out: Vec<Finding> = scan(meta, secrets)
        .into_iter()
        .map(|f| Finding { line: 0, ..f })
        .collect();
    out.extend(scan(body, secrets));
    out
}

/// The metadata text of a skill as [`scan_document`] screens it: name,
/// description, tags and groups, one per line.
pub fn skill_meta(doc: &SkillDoc) -> String {
    format!(
        "{}\n{}\n{}\n{}",
        doc.name,
        doc.description,
        doc.tags.join(" "),
        doc.groups.join(" ")
    )
}

/// [`scan_document`] over a parsed skill (metadata as line 0, body lines
/// as in [`SkillDoc::body`]).
pub fn check_skill<S: SecretValues + ?Sized>(doc: &SkillDoc, secrets: &S) -> Vec<Finding> {
    scan_document(&skill_meta(doc), &doc.body, secrets)
}

/// What a memory item must pass before it is published: [`check_skill`]
/// plus the personal-detail scan a server runs on every note (phone numbers,
/// passwords in words, street addresses). Findings keep body line numbers.
pub fn check_memory_item<S: SecretValues + ?Sized>(doc: &SkillDoc, secrets: &S) -> Vec<Finding> {
    let mut out = check_skill(doc, secrets);
    out.extend(scan_personal(&doc.body));
    out.sort_by_key(|f| f.line);
    out
}

fn phone_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?:\+|\b)\(?\d[\d \t().-]{6,}\d\b").expect("phone"))
}

fn date_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\d{4}-\d{1,2}-\d{1,2}").expect("date"))
}

fn password_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"(?i)\b(?:password|passwd|passphrase|passcode|pin(?:\s+code)?|wi-?fi\s+key|(?:door|alarm|gate|safe|lock)\s+code)\b[^.\n]{0,40}?(?:\bis\b|\bwas\b|=|:)\s*["'“‘]?([^\s"'”’]+)"#,
        )
        .expect("password")
    })
}

fn street_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"\b\d{1,5}[A-Za-z]?\s+(?:[A-Z][\w'.-]*\s+){1,4}(?i:street|st|road|rd|avenue|ave|lane|ln|drive|dr|boulevard|blvd|way|court|ct|place|pl|close|crescent|terrace|square)\b|\b[A-ZÄÖÜ][\wäöüß-]*(?:straße|strasse|weg|gasse|platz|allee)\s+\d{1,4}[a-z]?\b",
        )
        .expect("street")
    })
}

/// Words that follow "password is" without being one.
fn is_not_a_password(v: &str) -> bool {
    matches!(
        v.to_lowercase().as_str(),
        "the"
            | "a"
            | "an"
            | "in"
            | "on"
            | "at"
            | "stored"
            | "saved"
            | "kept"
            | "written"
            | "set"
            | "not"
            | "no"
            | "changed"
            | "required"
            | "needed"
            | "same"
            | "unknown"
            | "secret"
            | "private"
            | "hidden"
            | "empty"
    )
}

/// Personal details that the credential scan does not look for: phone
/// numbers, a password or PIN said in words ("the wifi password is …"),
/// and street addresses. Used on memory notes, where people write such
/// things down; a finding there unticks the note rather than refusing it.
/// Kinds: `phone`, `password`, `street_address`.
pub fn scan_personal(text: &str) -> Vec<Finding> {
    let mut findings = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let n = idx + 1;
        let mut taken: Vec<(usize, usize)> = Vec::new();
        let mut push = |taken: &mut Vec<(usize, usize)>, kind: &str, s: usize, e: usize| {
            if taken.iter().any(|&(a, b)| s < b && a < e) {
                return;
            }
            taken.push((s, e));
            findings.push(Finding {
                line: n,
                kind: kind.to_string(),
                excerpt: excerpt(line, s, e),
            });
        };
        for c in password_re().captures_iter(line) {
            let v = c.get(1).expect("value group");
            let value = v.as_str().trim_end_matches(['.', ',', ';', '!', '?', ')']);
            if value.is_empty() || is_not_a_password(value) {
                continue;
            }
            push(&mut taken, "password", v.start(), v.start() + value.len());
        }
        for m in phone_re().find_iter(line) {
            let s = m.as_str();
            let digits = s.bytes().filter(u8::is_ascii_digit).count();
            // Versions, IPs and dates are digits with dots or dashes too.
            if !(9..=15).contains(&digits)
                || (s.contains('.') && !s.starts_with('+'))
                || date_re().is_match(s.trim_start_matches('('))
            {
                continue;
            }
            push(&mut taken, "phone", m.start(), m.end());
        }
        for m in street_re().find_iter(line) {
            push(&mut taken, "street_address", m.start(), m.end());
        }
    }
    findings
}

/// Everything a memory note is screened for: [`scan`] plus
/// [`scan_personal`], by line.
pub fn scan_note<S: SecretValues + ?Sized>(text: &str, secrets: &S) -> Vec<Finding> {
    let mut out = scan(text, secrets);
    out.extend(scan_personal(text));
    out.sort_by_key(|f| f.line);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(text: &str) -> Vec<String> {
        scan(text, &NoSecrets).into_iter().map(|f| f.kind).collect()
    }

    /// A toy masker: replaces each listed value verbatim.
    struct Values(Vec<&'static str>);
    impl SecretValues for Values {
        fn is_empty(&self) -> bool {
            self.0.is_empty()
        }
        fn mask_line(&self, line: &str) -> Option<(String, usize)> {
            let mut out = line.to_string();
            for v in &self.0 {
                out = out.replace(v, "********");
            }
            (out != line).then(|| {
                let focus = out.find("********").unwrap_or(0);
                (out, focus)
            })
        }
    }

    #[test]
    fn flags_credentials_and_internal_details() {
        let cases = [
            (
                "token ghp_abcdefghijklmnopqrstuvwxyz0123456789",
                "github_token",
            ),
            (
                "ANTHROPIC=sk-ant-api03-abcdefghijklmnop1234",
                "anthropic_key",
            ),
            ("key sk-proj-abcdefghijklmnop12345678", "openai_key"),
            ("slack xoxb-1234567890-abcdefghij", "slack_token"),
            ("aws AKIAABCDEFGHIJKLMNOP here", "aws_access_key"),
            (
                "aws_secret_access_key = wJalrXUtnFEMI7K7MDENGbPxRfiCY1",
                "secret_assignment",
            ),
            (
                "blob 9f8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c3d2e1f0a9b8c7d6e",
                "high_entropy",
            ),
            ("mail jane.doe@acme-corp.com for access", "email"),
            ("ssh into 10.20.30.40 first", "private_ip"),
            ("tailnet 100.101.102.103", "private_ip"),
            ("db at pg01.prod.internal:5432", "internal_host"),
            ("printer.lan is down", "internal_host"),
            ("open /home/alice/projects/x", "home_path"),
            ("open /Users/bob/src", "home_path"),
            (r"C:\Users\carol\repo", "home_path"),
        ];
        for (text, kind) in cases {
            let k = kinds(text);
            assert!(
                k.contains(&kind.to_string()),
                "{text:?} → {k:?}, want {kind}"
            );
        }
        let pem = "intro\n-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAA\n-----END OPENSSH PRIVATE KEY-----\n";
        let f = scan(pem, &NoSecrets);
        assert_eq!(f[0].kind, "private_key");
        assert_eq!(f[0].line, 2);
    }

    #[test]
    fn spares_ordinary_documentation() {
        let ok = "# Review checklist\n\
                  Run `cargo test` in /home/user/project or ~/src.\n\
                  Email support@example.com, clone git@github.com:org/repo.git.\n\
                  Serve on 127.0.0.1:8080 or 0.0.0.0; public DNS is 8.8.8.8.\n\
                  Set API_KEY=<your-api-key> and token: $GITHUB_TOKEN.\n\
                  Commit 3f2c1a0 and uuid 123e4567-e89b-12d3-a456-426614174000.\n\
                  host.docker.internal works inside containers.\n";
        assert_eq!(kinds(ok), Vec::<String>::new());
    }

    #[test]
    fn a_dependency_team_id_is_not_a_secret_but_the_same_run_elsewhere_is() {
        let id = "3f9a1c7e5b2d8046a1e9c3f7b5d2086e";
        assert!(kinds(&format!("  - memory home-notes 1.0.0 team:{id}\n")).is_empty());
        assert!(kinds(&format!("  - \"skill home-scenes 1.0.2 team:{id}\"\n")).is_empty());
        assert_eq!(kinds(&format!("the key is {id}")), ["high_entropy"]);
    }

    #[test]
    fn configured_secret_values_are_flagged_without_echoing_them() {
        let f = scan(
            "password is hunter2-very-secret ok",
            &Values(vec!["hunter2-very-secret"]),
        );
        let hit = f.iter().find(|f| f.kind == "configured_secret").unwrap();
        assert!(!hit.excerpt.contains("hunter2"));
        // Excerpts of pattern findings redact the value too.
        let f = scan("ghp_abcdefghijklmnopqrstuvwxyz0123456789", &NoSecrets);
        assert!(!f[0].excerpt.contains("ghp_abc"));
        assert!(f[0].excerpt.contains(REDACTED));
    }

    #[test]
    fn skill_findings_use_body_line_numbers_and_meta_is_line_zero() {
        let doc = SkillDoc {
            name: "notes".into(),
            description: "mail ops@acme-corp.com".into(),
            version: "1.0.0".into(),
            tags: vec![],
            groups: vec![],
            kind: Default::default(),
            body: "How we deploy:\nssh into pg01.prod.internal first\nthen export AWS_KEY=AKIAABCDEFGHIJKLMNOP\n".into(),
            ..Default::default()
        };
        let f = check_skill(&doc, &NoSecrets);
        let lines: Vec<(usize, &str)> = f.iter().map(|x| (x.line, x.kind.as_str())).collect();
        assert!(lines.contains(&(0, "email")), "{lines:?}");
        assert!(lines.contains(&(2, "internal_host")), "{lines:?}");
        assert!(lines.contains(&(3, "aws_access_key")), "{lines:?}");
    }

    #[test]
    fn personal_details_in_notes_are_flagged_and_plain_notes_are_not() {
        let flagged = |t: &str| -> Vec<String> {
            scan_note(t, &NoSecrets)
                .into_iter()
                .map(|f| f.kind)
                .collect()
        };
        assert_eq!(
            flagged("The wifi password is tangerine-42-otter."),
            ["password"]
        );
        assert_eq!(flagged("Alarm code: 4711"), ["password"]);
        assert_eq!(flagged("Dana's phone is +44 7700 900123."), ["phone"]);
        assert_eq!(flagged("Call (020) 7946 0958 for the plumber"), ["phone"]);
        assert_eq!(
            flagged("We live at 221B Baker Street now"),
            ["street_address"]
        );
        assert_eq!(
            flagged("Office: Hauptstraße 12, 2nd floor"),
            ["street_address"]
        );
        assert_eq!(flagged("Mail dana@acme-corp.com"), ["email"]);
        for plain in [
            "Living room lights are three Hue bulbs called sofa, window, shelf.",
            "Reminders are read out at 08:00 and 18:00 unless asked otherwise.",
            "Released 1.2.3 on 2026-12-01; the password is stored in the vault.",
            "Movie scene: window off, others 20 %, warm white.",
        ] {
            assert!(flagged(plain).is_empty(), "{plain}: {:?}", flagged(plain));
        }
        // The value is never echoed.
        let f = scan_note("The wifi password is tangerine-42-otter.", &NoSecrets);
        assert!(!f[0].excerpt.contains("tangerine"), "{}", f[0].excerpt);
    }
}
