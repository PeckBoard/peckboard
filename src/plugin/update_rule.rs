//! The update rule: what an upgrade asks for beyond the request the
//! operator last decided on.
//!
//! An update **asks for more** when its request adds anything compared with
//! the previous request, item by item: a capability, a network host or
//! origin setting, the `lan` / `loopback` flags, a program, a per-program
//! network entry, an environment name, a path prefix or a wider mode, an
//! SSH host pattern, a secret, a public or authed route, a hook, a schedule
//! (or a shorter interval), a `ui.connect` origin, popups, a higher
//! `concurrency`, `deadline_secs` or `memory_mib`. Dropping a per-program
//! restriction so that the effective access widens (for example
//! `exec.network_programs` removed while `exec-network` stays requested) is
//! an addition too. Removing or narrowing anything else never needs
//! consent: the stored grant is narrowed to the new request
//! ([`narrow_to`]).
//!
//! The comparison is request against request, never request against
//! grant: something the previous version already asked for and the
//! operator left unticked is not \"new\", and it stays unticked
//! (`consentDefaults` / `grantDifference` in
//! `web/src/utils/pluginCapabilities.ts` mirror this).

use peckboard_plugin_runtime::manifest::{Capability, Grant, HostPattern, Manifest, PathRequest};

/// Each item `new` requests beyond `prev`, in plain words (empty: the
/// update asks for nothing new).
pub(crate) fn request_additions(prev: &Manifest, new: &Manifest) -> Vec<String> {
    let mut out = Vec::new();
    let names = |new: &[String], prev: &[String]| -> Vec<String> {
        new.iter().filter(|n| !prev.contains(n)).cloned().collect()
    };

    for c in &new.capabilities {
        if !prev.capabilities.contains(c) {
            out.push(format!("capability {}", c.as_str()));
        } else if prev.hooks_only.contains(c) && !new.hooks_only.contains(c) {
            // Requested before only to receive hook payloads: now its
            // functions may be called.
            out.push(format!(
                "capability {} (no longer only for hooks)",
                c.as_str()
            ));
        }
    }

    // Network.
    for h in &new.network.hosts {
        if !pattern_within_any(h, &prev.network.hosts) {
            out.push(format!("network host {h}"));
        }
    }
    for s in names(&new.network.origin_settings, &prev.network.origin_settings) {
        out.push(format!("origin setting {s}"));
    }
    for s in names(
        &new.network.origin_list_settings,
        &prev.network.origin_list_settings,
    ) {
        out.push(format!("origin list setting {s}"));
    }
    if new.network.loopback && !prev.network.loopback {
        out.push("network loopback".into());
    }
    if new.network.lan && !prev.network.lan {
        out.push("network lan".into());
    }

    // Programs.
    for p in names(&new.exec.programs, &prev.exec.programs) {
        out.push(format!("program {p}"));
    }
    for e in names(&new.exec.env, &prev.exec.env) {
        out.push(format!("environment variable {e}"));
    }
    if new.requests(Capability::ExecNetwork) {
        let (n, p) = (&new.exec.network_programs, &prev.exec.network_programs);
        if n.is_empty() && !p.is_empty() && prev.requests(Capability::ExecNetwork) {
            // The restriction is gone: every program may now connect.
            out.push("network for every program (exec.network_programs removed)".into());
        } else if !n.is_empty() && !p.is_empty() {
            for x in names(n, p) {
                out.push(format!("network program {x}"));
            }
        } else if !n.is_empty() && !prev.requests(Capability::ExecNetwork) {
            // `exec-network` itself is new (listed above); its programs too.
            for x in n {
                out.push(format!("network program {x}"));
            }
        }
    }

    // Paths, SSH, secrets.
    for p in &new.paths {
        if !path_within_any(p, &prev.paths) {
            out.push(format!("path {} ({:?})", p.prefix, p.mode));
        }
    }
    for h in &new.ssh.hosts {
        if !pattern_within_any(h, &prev.ssh.hosts) {
            out.push(format!("SSH host {h}"));
        }
    }
    for s in names(&new.secrets, &prev.secrets) {
        out.push(format!("secret {s}"));
    }

    // Declarations.
    let route = |r: &peckboard_plugin_runtime::manifest::manifest::RouteDecl| {
        format!("{} {}", r.method, r.path)
    };
    let covered =
        |r: &peckboard_plugin_runtime::manifest::manifest::RouteDecl,
         old: &[peckboard_plugin_runtime::manifest::manifest::RouteDecl]| {
            old.iter()
                .any(|o| o.path == r.path && (o.method == r.method || o.method == "*"))
        };
    for r in &new.routes.public {
        if !covered(r, &prev.routes.public) {
            out.push(format!("public route {}", route(r)));
        }
    }
    for r in &new.routes.authed {
        if !covered(r, &prev.routes.authed) {
            out.push(format!("signed-in route {}", route(r)));
        }
    }
    for h in names(&new.hooks, &prev.hooks) {
        out.push(format!("hook {h}"));
    }
    for s in &new.schedules {
        match prev.schedules.iter().find(|o| o.name == s.name) {
            None => out.push(format!("schedule {} every {} s", s.name, s.every_secs)),
            Some(o) if s.every_secs < o.every_secs => out.push(format!(
                "schedule {} more often ({} s, was {} s)",
                s.name, s.every_secs, o.every_secs
            )),
            Some(_) => {}
        }
    }
    for o in names(&new.ui.connect, &prev.ui.connect) {
        out.push(format!("page connection to {o}"));
    }
    if new.ui.popups && !prev.ui.popups {
        out.push("pages may open new windows".into());
    }
    if new.concurrency > prev.concurrency {
        out.push(format!(
            "calls at once {} (was {})",
            new.concurrency, prev.concurrency
        ));
    }
    if new.deadline_secs > prev.deadline_secs {
        out.push(format!(
            "call deadline {} s (was {} s)",
            new.deadline_secs, prev.deadline_secs
        ));
    }
    if new.memory_mib > prev.memory_mib {
        out.push(format!(
            "memory {} MiB (was {} MiB)",
            new.memory_mib, prev.memory_mib
        ));
    }
    out
}

/// Whether host pattern `h` is covered by one of `old` (an unparsable
/// pattern counts as new).
fn pattern_within_any(h: &str, old: &[String]) -> bool {
    let Ok(p) = HostPattern::parse(h) else {
        return false;
    };
    old.iter()
        .filter_map(|o| HostPattern::parse(o).ok())
        .any(|o| p.is_within(&o))
}

/// `narrow` lies at or below `wide` (same rule as the grant check).
fn prefix_within(narrow: &str, wide: &str) -> bool {
    let n = narrow.trim_end_matches(['/', '\\']);
    let w = wide.trim_end_matches(['/', '\\']);
    n == w || n.starts_with(&format!("{w}/")) || n.starts_with(&format!("{w}\\")) || w.is_empty()
}

fn path_within_any(p: &PathRequest, old: &[PathRequest]) -> bool {
    old.iter()
        .any(|o| prefix_within(&p.prefix, &o.prefix) && p.mode.is_within(o.mode))
}

/// `grant` cut down to what `m` requests: whatever the new request no
/// longer asks for is dropped, the rest stays exactly as the operator
/// decided (an unticked item stays unticked). The result passes
/// [`Grant::check_within`] for `m`.
pub(crate) fn narrow_to(grant: &Grant, m: &Manifest) -> Grant {
    let keep = |list: &[String], req: &[String]| -> Vec<String> {
        list.iter().filter(|x| req.contains(x)).cloned().collect()
    };
    let hosts_within = |list: &[String], req: &[String]| -> Vec<String> {
        list.iter()
            .filter(|h| pattern_within_any(h, req))
            .cloned()
            .collect()
    };
    let capabilities = grant
        .capabilities
        .iter()
        .copied()
        .filter(|c| m.requests(*c))
        .collect();
    let mut network = grant.network.clone();
    network.hosts = hosts_within(&grant.network.hosts, &m.network.hosts);
    network.origin_settings = keep(&grant.network.origin_settings, &m.network.origin_settings);
    network.origin_list_settings = keep(
        &grant.network.origin_list_settings,
        &m.network.origin_list_settings,
    );
    network.loopback &= m.network.loopback;
    network.lan &= m.network.lan;
    Grant {
        capabilities,
        network,
        exec_programs: keep(&grant.exec_programs, &m.exec.programs),
        exec_network_programs: keep(&grant.exec_network_programs, &m.exec.network_programs),
        paths: grant
            .paths
            .iter()
            .filter(|p| path_within_any(p, &m.paths))
            .cloned()
            .collect(),
        ssh_hosts: hosts_within(&grant.ssh_hosts, &m.ssh.hosts),
        secrets: keep(&grant.secrets, &m.secrets),
        // The operator's two limits are kept as set, across updates.
        concurrency: grant.concurrency,
        deadline_secs: grant.deadline_secs,
        allow_unsandboxed: grant.allow_unsandboxed
            && (m.requests(Capability::Exec) || m.requests(Capability::ExecAny)),
    }
}

/// Second-level labels that, under a two-letter country code, form a
/// public suffix (`co.uk`, `com.au`, `ac.jp`, …). A heuristic stand-in for
/// the public suffix list, kept equal to `PUBLIC_SECOND_LEVEL` in
/// `web/src/utils/pluginCapabilities.ts`.
const PUBLIC_SECOND_LEVEL: &[&str] = &[
    "ac", "co", "com", "edu", "go", "gob", "gov", "gv", "ltd", "mil", "ne", "net", "nic", "or",
    "org", "plc", "sch",
];

/// Whether a host pattern covers a whole top-level domain or public suffix:
/// `*`, `*.com`, `*.co.uk` (any port). Consent treats such a pattern as
/// broad (it starts unticked), like the bare `*`.
pub(crate) fn is_broad_host(pattern: &str) -> bool {
    let p = pattern.trim();
    if p == "*" {
        return true;
    }
    let Some(rest) = p.strip_prefix("*.") else {
        return false;
    };
    let host = match rest.rsplit_once(':') {
        Some((h, port)) if port.chars().all(|c| c.is_ascii_digit()) => h,
        _ => rest,
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let labels: Vec<&str> = host.split('.').collect();
    match labels.as_slice() {
        [_] => true,
        [second, cc] => cc.len() == 2 && PUBLIC_SECOND_LEVEL.contains(second),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn m(v: serde_json::Value) -> Manifest {
        let mut base = json!({ "id": "demo", "name": "Demo", "version": "1.0.0" });
        for (k, x) in v.as_object().unwrap() {
            base[k] = x.clone();
        }
        Manifest::from_json(base.to_string().as_bytes()).unwrap()
    }

    #[test]
    fn identical_requests_add_nothing() {
        let a = m(json!({
            "capabilities": ["http", "exec", "exec-network", "paths", "ssh", "settings", "secrets"],
            "network": { "hosts": ["*.example.com"], "lan": true },
            "exec": { "programs": ["git", "curl"], "network_programs": ["curl"], "env": ["TERM"] },
            "paths": [{ "prefix": "/srv/data", "mode": "read-write" }],
            "ssh": { "hosts": ["*.lan"] },
            "settings": [{ "id": "k", "secret": true }],
            "secrets": ["k"],
            "hooks": ["schedule.fire"],
            "schedules": [{ "name": "tick", "every_secs": 60 }]
        }));
        assert!(request_additions(&a, &a).is_empty());
    }

    /// Every kind of addition the coordinator's rule names is reported.
    #[test]
    fn every_parameter_addition_is_reported() {
        let prev = m(json!({
            "capabilities": ["http", "exec", "paths", "ssh", "settings", "secrets"],
            "network": { "hosts": ["api.example.com"] },
            "exec": { "programs": ["git"] },
            "paths": [{ "prefix": "/srv/data", "mode": "read" }],
            "ssh": { "hosts": ["a.lan"] },
            "settings": [{ "id": "k", "secret": true }, { "id": "j", "secret": true }, { "id": "u", "type": "url" }],
            "secrets": ["k"],
            "concurrency": 2, "memory_mib": 64, "deadline_secs": 10
        }));
        let new = m(json!({
            "capabilities": ["http", "exec", "paths", "ssh", "settings", "secrets", "store"],
            "network": { "hosts": ["api.example.com", "*.example.org"], "origin_settings": ["u"], "loopback": true, "lan": true },
            "exec": { "programs": ["git", "curl"], "env": ["HOME_X"] },
            "paths": [{ "prefix": "/srv/data", "mode": "read-write" }, { "prefix": "/srv/other", "mode": "read" }],
            "ssh": { "hosts": ["a.lan", "*.lan"] },
            "settings": [{ "id": "k", "secret": true }, { "id": "j", "secret": true }, { "id": "u", "type": "url" }],
            "secrets": ["k", "j"],
            "hooks": ["timer.tick"]
        }));
        let adds = request_additions(&prev, &new).join("\n");
        for want in [
            "capability store",
            "network host *.example.org",
            "origin setting u",
            "network loopback",
            "network lan",
            "program curl",
            "environment variable HOME_X",
            "path /srv/data (ReadWrite)",
            "path /srv/other (Read)",
            "SSH host *.lan",
            "secret j",
            "hook timer.tick",
        ] {
            assert!(adds.contains(want), "missing {want:?} in\n{adds}");
        }
        // Narrower or equal items are not additions.
        assert!(!adds.contains("api.example.com"), "{adds}");
        assert!(!adds.contains("SSH host a.lan"), "{adds}");
    }

    #[test]
    fn declarations_and_limits_are_additions() {
        let prev = m(json!({
            "hooks": ["http.request.before", "schedule.fire"],
            "routes": { "public": [{ "method": "GET", "path": "/a" }] },
            "schedules": [{ "name": "tick", "every_secs": 60 }],
            "ui": { "connect": ["https://a.example.com"] },
            "concurrency": 2, "memory_mib": 64, "deadline_secs": 10
        }));
        let new = m(json!({
            "capabilities": ["user-authority"],
            "hooks": ["http.request.before", "http.request.authed", "schedule.fire"],
            "routes": {
                "public": [{ "method": "GET", "path": "/a" }, { "method": "POST", "path": "/b" }],
                "authed": [{ "method": "GET", "path": "/c" }]
            },
            "schedules": [{ "name": "tick", "every_secs": 30 }, { "name": "tock", "every_secs": 600 }],
            "ui": { "connect": ["https://a.example.com", "https://b.example.com"], "popups": true },
            "concurrency": 4, "memory_mib": 128, "deadline_secs": 20
        }));
        let adds = request_additions(&prev, &new).join("\n");
        for want in [
            "public route POST /b",
            "signed-in route GET /c",
            "schedule tick more often (30 s, was 60 s)",
            "schedule tock every 600 s",
            "page connection to https://b.example.com",
            "pages may open new windows",
            "calls at once 4 (was 2)",
            "call deadline 20 s (was 10 s)",
            "memory 128 MiB (was 64 MiB)",
        ] {
            assert!(adds.contains(want), "missing {want:?} in\n{adds}");
        }
        assert!(!adds.contains("GET /a"), "{adds}");
        // The other direction narrows only.
        assert!(request_additions(&new, &prev).is_empty());
    }

    /// Dropping `exec.network_programs` while `exec-network` stays
    /// requested lets every program connect: an addition.
    #[test]
    fn dropping_the_network_program_list_is_an_addition() {
        let prev = m(json!({
            "capabilities": ["exec", "exec-network"],
            "exec": { "programs": ["git", "curl"], "network_programs": ["curl"] }
        }));
        let new = m(json!({
            "capabilities": ["exec", "exec-network"],
            "exec": { "programs": ["git", "curl"] }
        }));
        let adds = request_additions(&prev, &new);
        assert_eq!(adds.len(), 1, "{adds:?}");
        assert!(adds[0].contains("every program"), "{adds:?}");
        // Adding the list back narrows.
        assert!(request_additions(&new, &prev).is_empty());
        // A list that gains a program: that program is new.
        let wider = m(json!({
            "capabilities": ["exec", "exec-network"],
            "exec": { "programs": ["git", "curl"], "network_programs": ["curl", "git"] }
        }));
        assert_eq!(
            request_additions(&prev, &wider),
            vec!["network program git".to_string()]
        );
    }

    #[test]
    fn a_hooks_only_capability_becoming_callable_is_an_addition() {
        let prev = m(json!({
            "capabilities": ["cards"], "hooks_only": ["cards"], "hooks": ["card.step.after"]
        }));
        let new = m(json!({ "capabilities": ["cards"], "hooks": ["card.step.after"] }));
        assert_eq!(request_additions(&prev, &new).len(), 1);
        assert!(request_additions(&new, &prev).is_empty());
    }

    /// Narrowing keeps the operator's choices and drops what is no longer
    /// requested; the result is within the new request.
    #[test]
    fn narrow_to_keeps_the_operators_choices() {
        let prev = m(json!({
            "capabilities": ["http", "exec", "store", "sessions-control"],
            "network": { "hosts": ["a.example.com", "b.example.com"], "lan": true },
            "exec": { "programs": ["git", "curl"] },
            "concurrency": 4
        }));
        let new = m(json!({
            "capabilities": ["http", "exec", "sessions-control"],
            "network": { "hosts": ["a.example.com", "b.example.com"] },
            "exec": { "programs": ["git", "curl"] },
            "concurrency": 2
        }));
        // The operator unticked sessions-control, b.example.com and curl.
        let mut g = Grant::full(&prev);
        g.capabilities.remove(&Capability::SessionsControl);
        g.network.hosts.retain(|h| h != "b.example.com");
        g.exec_programs.retain(|p| p != "curl");
        g.concurrency = Some(3);
        let n = narrow_to(&g, &new);
        n.check_within(&new).unwrap();
        assert!(
            !n.has(Capability::SessionsControl),
            "an unticked item stays unticked"
        );
        assert!(!n.has(Capability::Store), "no longer requested");
        assert_eq!(n.network.hosts, vec!["a.example.com".to_string()]);
        assert!(!n.network.lan);
        assert_eq!(n.exec_programs, vec!["git".to_string()]);
        assert_eq!(n.concurrency, Some(3), "the operator's number is kept");
    }

    #[test]
    fn tld_and_public_suffix_patterns_are_broad() {
        for p in ["*", "*.com", "*.co.uk", "*.com.au", "*.de:443", "*.ac.jp"] {
            assert!(is_broad_host(p), "{p}");
        }
        for p in [
            "*.example.com",
            "api.example.com",
            "*.example.co.uk",
            "com",
            "10.0.0.5",
        ] {
            assert!(!is_broad_host(p), "{p}");
        }
    }
}
