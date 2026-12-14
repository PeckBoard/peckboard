//! What the operator granted: a subset of what the manifest requests.

use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::Capability;
use crate::manifest::{
    FLOOR_CONCURRENCY, FLOOR_DEADLINE_SECS, MAX_CONCURRENCY, MAX_DEADLINE_SECS, Manifest,
    NetworkRequest, PathRequest, valid_path_prefix,
};
use crate::pattern::HostPattern;

/// An operator grant, stored with the component's SHA-256.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Grant {
    /// Granted capabilities.
    #[serde(default)]
    pub capabilities: BTreeSet<Capability>,
    /// Granted network access.
    #[serde(default)]
    pub network: NetworkRequest,
    /// Granted programs (capability `exec`).
    #[serde(default)]
    pub exec_programs: Vec<String>,
    /// Programs that may open network connections under `exec-network`
    /// (a subset of the manifest's `exec.network_programs`). Used only when
    /// that list is non-empty; an empty request list means every program.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exec_network_programs: Vec<String>,
    /// Granted path prefixes.
    #[serde(default)]
    pub paths: Vec<PathRequest>,
    /// Granted SSH host patterns.
    #[serde(default)]
    pub ssh_hosts: Vec<String>,
    /// Secret settings the plugin may read.
    #[serde(default)]
    pub secrets: Vec<String>,
    /// Calls at once set by the operator (1..=[`MAX_CONCURRENCY`], above or
    /// below what the manifest asks for). `None`: the default of
    /// [`Grant::calls_at_once`].
    #[serde(default)]
    pub concurrency: Option<u8>,
    /// Per-call deadline in seconds set by the operator
    /// (1..=[`MAX_DEADLINE_SECS`]). `None`: the default of
    /// [`Grant::call_deadline_secs`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_secs: Option<u32>,
    /// Programs may run without an OS sandbox ("full access").
    #[serde(default)]
    pub allow_unsandboxed: bool,
}

/// A grant that exceeds the manifest's request.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("grant exceeds the request: {}", .0.join("; "))]
pub struct GrantError(pub Vec<String>);

/// Whether a hook may be delivered to a plugin under its grant
/// ([`Grant::hook_delivery`]). The runtime (`Plugin::call`) and the
/// server's hook routing both ask this one function.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookDelivery {
    /// Subscribed, and every capability the payload exposes is granted.
    Deliver,
    /// The manifest does not subscribe to the hook (or the hook is unknown).
    NotSubscribed,
    /// Subscribed, but a capability the payload exposes is not granted
    /// (also when the capability is marked `hooks_only`: it carries hook
    /// payloads, so the operator unticking it stops the hook).
    NotGranted(Capability),
}
fn prefix_within(narrow: &str, wide: &str) -> bool {
    let n = narrow.trim_end_matches(['/', '\\']);
    let w = wide.trim_end_matches(['/', '\\']);
    n == w || n.starts_with(&format!("{w}/")) || n.starts_with(&format!("{w}\\")) || w.is_empty()
}

impl Grant {
    /// Everything the manifest requests.
    pub fn full(m: &Manifest) -> Grant {
        Grant {
            capabilities: m.capabilities.clone(),
            network: m.network.clone(),
            exec_programs: m.exec.programs.clone(),
            exec_network_programs: m.exec.network_programs.clone(),
            paths: m.paths.clone(),
            ssh_hosts: m.ssh.hosts.clone(),
            secrets: m.secrets.clone(),
            concurrency: None,
            deadline_secs: None,
            allow_unsandboxed: false,
        }
    }

    /// How many calls the plugin handles at once under this grant: the
    /// operator's number when set, else the manifest's, raised to
    /// [`FLOOR_CONCURRENCY`].
    pub fn calls_at_once(&self, m: &Manifest) -> u8 {
        self.concurrency
            .unwrap_or(m.concurrency.max(FLOOR_CONCURRENCY))
            .clamp(1, MAX_CONCURRENCY)
    }

    /// How long one call may run under this grant, in seconds: the
    /// operator's limit when set, else the manifest's, raised to
    /// [`FLOOR_DEADLINE_SECS`].
    pub fn call_deadline_secs(&self, m: &Manifest) -> u32 {
        self.deadline_secs
            .unwrap_or(m.deadline_secs.max(FLOOR_DEADLINE_SECS))
            .clamp(1, MAX_DEADLINE_SECS)
    }

    /// Whether a capability is granted.
    pub fn has(&self, cap: Capability) -> bool {
        self.capabilities.contains(&cap)
    }

    /// Whether `program` may open network connections: `exec-network` is
    /// granted and the manifest's `exec.network_programs` (`requested`) is
    /// empty, or the grant keeps this program in its subset.
    pub fn program_network(&self, requested: &[String], program: &str) -> bool {
        self.has(Capability::ExecNetwork)
            && (requested.is_empty() || self.exec_network_programs.iter().any(|p| p == program))
    }
    /// Whether `hook` may be delivered: the manifest subscribes to it and
    /// this grant holds every capability its payload exposes
    /// ([`crate::hooks::hook_capabilities`]). Requested is not enough: the
    /// operator may narrow a grant below the request.
    pub fn hook_delivery(&self, m: &Manifest, hook: &str) -> HookDelivery {
        if !m.hooks.iter().any(|h| h == hook) {
            return HookDelivery::NotSubscribed;
        }
        let Some(caps) = crate::hooks::hook_capabilities(hook) else {
            return HookDelivery::NotSubscribed;
        };
        match caps.iter().find(|c| !self.has(**c)) {
            Some(c) => HookDelivery::NotGranted(*c),
            None => HookDelivery::Deliver,
        }
    }

    /// Check that this grant is within what `m` requests.
    pub fn check_within(&self, m: &Manifest) -> Result<(), GrantError> {
        let mut e = Vec::new();
        for c in &self.capabilities {
            if !m.requests(*c) {
                e.push(format!("capability '{c}' is not requested"));
            }
        }
        let requested_hosts: Vec<HostPattern> = m
            .network
            .hosts
            .iter()
            .filter_map(|h| HostPattern::parse(h).ok())
            .collect();
        for h in &self.network.hosts {
            match HostPattern::parse(h) {
                Ok(p) if requested_hosts.iter().any(|r| p.is_within(r)) => {}
                Ok(_) => e.push(format!("network host '{h}' is not requested")),
                Err(err) => e.push(err.to_string()),
            }
        }
        for s in &self.network.origin_settings {
            if !m.network.origin_settings.contains(s) {
                e.push(format!("origin setting '{s}' is not requested"));
            }
        }
        for s in &self.network.origin_list_settings {
            if !m.network.origin_list_settings.contains(s) {
                e.push(format!("origin list setting '{s}' is not requested"));
            }
        }
        if self.network.loopback && !m.network.loopback {
            e.push("loopback is not requested".into());
        }
        if self.network.lan && !m.network.lan {
            e.push("lan is not requested".into());
        }
        for p in &self.exec_programs {
            if !m.exec.programs.contains(p) {
                e.push(format!("program '{p}' is not requested"));
            }
        }
        for p in &self.exec_network_programs {
            if !m.exec.network_programs.contains(p) {
                e.push(format!("network program '{p}' is not requested"));
            }
        }
        for p in &self.paths {
            if !valid_path_prefix(&p.prefix) {
                e.push(format!("path prefix '{}' is invalid", p.prefix));
                continue;
            }
            let covered = m
                .paths
                .iter()
                .any(|r| prefix_within(&p.prefix, &r.prefix) && p.mode.is_within(r.mode));
            if !covered {
                e.push(format!(
                    "path '{}' ({:?}) is not requested",
                    p.prefix, p.mode
                ));
            }
        }
        let requested_ssh: Vec<HostPattern> = m
            .ssh
            .hosts
            .iter()
            .filter_map(|h| HostPattern::parse(h).ok())
            .collect();
        for h in &self.ssh_hosts {
            match HostPattern::parse(h) {
                Ok(p) if requested_ssh.iter().any(|r| p.is_within(r)) => {}
                Ok(_) => e.push(format!("ssh host '{h}' is not requested")),
                Err(err) => e.push(err.to_string()),
            }
        }
        for s in &self.secrets {
            if !m.secrets.contains(s) {
                e.push(format!("secret '{s}' is not requested"));
            }
        }
        // The two limits are the operator's to set either way; they are not
        // bounded by the manifest, only by the runtime's own range.
        if let Some(c) = self.concurrency
            && !(1..=MAX_CONCURRENCY).contains(&c)
        {
            e.push(format!("concurrency {c} is outside 1..={MAX_CONCURRENCY}"));
        }
        if let Some(d) = self.deadline_secs
            && !(1..=MAX_DEADLINE_SECS).contains(&d)
        {
            e.push(format!(
                "deadline_secs {d} is outside 1..={MAX_DEADLINE_SECS}"
            ));
        }
        if e.is_empty() {
            Ok(())
        } else {
            Err(GrantError(e))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::PathMode;
    use serde_json::json;

    fn manifest() -> Manifest {
        Manifest::from_json(
            json!({
                "id": "demo", "name": "Demo", "version": "1.0.0", "concurrency": 4,
                "capabilities": ["http", "paths", "ssh"],
                "network": { "hosts": ["*.example.com"] },
                "paths": [{ "prefix": "/srv/data", "mode": "read" }],
                "ssh": { "hosts": ["*.lan"] }
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap()
    }

    #[test]
    fn full_grant_is_within() {
        let m = manifest();
        Grant::full(&m).check_within(&m).unwrap();
    }

    #[test]
    fn hooks_follow_the_grant_not_the_request() {
        let m = Manifest::from_json(
            json!({
                "id": "demo", "name": "Demo", "version": "1.0.0",
                "capabilities": ["sessions-read", "cards"],
                "hooks_only": ["sessions-read"],
                "hooks": ["session.message.before", "card.step.after", "mcp.tool.invoke"]
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        let full = Grant::full(&m);
        for hook in [
            "session.message.before",
            "card.step.after",
            "mcp.tool.invoke",
        ] {
            assert_eq!(
                full.hook_delivery(&m, hook),
                HookDelivery::Deliver,
                "{hook}"
            );
        }
        assert_eq!(
            full.hook_delivery(&m, "question.pending"),
            HookDelivery::NotSubscribed
        );
        // The operator unticks both: the grant is accepted, and neither
        // payload is delivered (a hooks_only capability included).
        let mut narrow = full.clone();
        narrow.capabilities.remove(&Capability::SessionsRead);
        narrow.capabilities.remove(&Capability::Cards);
        narrow.check_within(&m).unwrap();
        assert_eq!(
            narrow.hook_delivery(&m, "session.message.before"),
            HookDelivery::NotGranted(Capability::SessionsRead)
        );
        assert_eq!(
            narrow.hook_delivery(&m, "card.step.after"),
            HookDelivery::NotGranted(Capability::Cards)
        );
        assert_eq!(
            narrow.hook_delivery(&m, "mcp.tool.invoke"),
            HookDelivery::Deliver
        );
    }

    #[test]
    fn narrower_ok_wider_refused() {
        let m = manifest();
        let mut g = Grant::full(&m);
        g.network.hosts = vec!["api.example.com".into()];
        g.paths = vec![PathRequest {
            prefix: "/srv/data/sub".into(),
            mode: PathMode::Read,
        }];
        g.ssh_hosts = vec!["box.lan".into()];
        g.concurrency = Some(2);
        g.check_within(&m).unwrap();

        let mut g = Grant::full(&m);
        g.capabilities.insert(Capability::Cards);
        g.network.hosts = vec!["*".into()];
        g.network.loopback = true;
        g.paths = vec![PathRequest {
            prefix: "/srv/database".into(),
            mode: PathMode::Read,
        }];
        g.ssh_hosts = vec!["box.wan".into()];
        g.concurrency = Some(17);
        g.deadline_secs = Some(611);
        let err = g.check_within(&m).unwrap_err();
        assert_eq!(err.0.len(), 7, "{err}");

        // The operator may set both limits above what the manifest asks for.
        let mut g = Grant::full(&m);
        g.concurrency = Some(16);
        g.deadline_secs = Some(600);
        g.check_within(&m).unwrap();
        assert_eq!(g.calls_at_once(&m), 16);
        assert_eq!(g.call_deadline_secs(&m), 600);
        g.concurrency = Some(1);
        g.deadline_secs = Some(5);
        g.check_within(&m).unwrap();
        assert_eq!((g.calls_at_once(&m), g.call_deadline_secs(&m)), (1, 5));
        // Unset: the manifest's numbers, raised to the floors.
        let g = Grant::full(&m);
        assert_eq!(g.calls_at_once(&m), m.concurrency.max(FLOOR_CONCURRENCY));
        assert_eq!(
            g.call_deadline_secs(&m),
            m.deadline_secs.max(FLOOR_DEADLINE_SECS)
        );
    }

    #[cfg(test)]
    mod origin_list_tests {
        use super::*;
        use serde_json::json;

        #[test]
        fn origin_list_settings_are_granted_only_when_requested() {
            let m = Manifest::from_json(
                json!({
                    "id": "demo", "name": "Demo", "version": "1.0.0",
                    "capabilities": ["settings", "http"],
                    "settings": [{ "id": "printers", "type": "string_list" }],
                    "network": { "origin_list_settings": ["printers"], "lan": true }
                })
                .to_string()
                .as_bytes(),
            )
            .unwrap();
            let full = Grant::full(&m);
            assert_eq!(full.network.origin_list_settings, vec!["printers"]);
            full.check_within(&m).unwrap();
            let mut g = Grant::full(&m);
            g.network.origin_list_settings.push("other".into());
            let err = g.check_within(&m).unwrap_err();
            assert!(
                err.to_string().contains("origin list setting 'other'"),
                "{err}"
            );
        }
    }

    #[test]
    fn network_programs_narrow_at_consent() {
        let m = Manifest::from_json(
            json!({
                "id": "demo", "name": "Demo", "version": "1.0.0",
                "capabilities": ["exec", "exec-network"],
                "exec": { "programs": ["curl", "wget", "orca"], "network_programs": ["curl", "wget"] }
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        let full = Grant::full(&m);
        assert_eq!(full.exec_network_programs, vec!["curl", "wget"]);
        full.check_within(&m).unwrap();
        let req = &m.exec.network_programs;
        assert!(full.program_network(req, "curl"));
        assert!(!full.program_network(req, "orca"));

        // Narrowed: only curl keeps the network.
        let mut g = full.clone();
        g.exec_network_programs = vec!["curl".into()];
        g.check_within(&m).unwrap();
        assert!(g.program_network(req, "curl"));
        assert!(!g.program_network(req, "wget"));
        // Without exec-network nothing connects.
        g.capabilities.remove(&Capability::ExecNetwork);
        assert!(!g.program_network(req, "curl"));
        // Wider than the request.
        let mut g = full.clone();
        g.exec_network_programs.push("orca".into());
        let err = g.check_within(&m).unwrap_err();
        assert!(err.to_string().contains("network program 'orca'"), "{err}");

        // A request without a list: every program (as before), and the
        // grant cannot name programs.
        let open = Manifest::from_json(
            json!({
                "id": "demo", "name": "Demo", "version": "1.0.0",
                "capabilities": ["exec", "exec-network"],
                "exec": { "programs": ["curl", "orca"] }
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        let g = Grant::full(&open);
        assert!(g.program_network(&open.exec.network_programs, "orca"));
        assert!(
            !serde_json::to_string(&g)
                .unwrap()
                .contains("exec_network_programs")
        );
        let mut g = g;
        g.exec_network_programs = vec!["curl".into()];
        assert!(g.check_within(&open).is_err());
    }
}
