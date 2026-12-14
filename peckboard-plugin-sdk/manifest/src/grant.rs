//! What the operator granted: a subset of what the manifest requests.

use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::Capability;
use crate::manifest::{Manifest, NetworkRequest, PathRequest, valid_path_prefix};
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
    /// Granted path prefixes.
    #[serde(default)]
    pub paths: Vec<PathRequest>,
    /// Granted SSH host patterns.
    #[serde(default)]
    pub ssh_hosts: Vec<String>,
    /// Secret settings the plugin may read.
    #[serde(default)]
    pub secrets: Vec<String>,
    /// Operator-lowered pool size.
    #[serde(default)]
    pub concurrency: Option<u8>,
    /// Programs may run without an OS sandbox ("full access").
    #[serde(default)]
    pub allow_unsandboxed: bool,
}

/// A grant that exceeds the manifest's request.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("grant exceeds the request: {}", .0.join("; "))]
pub struct GrantError(pub Vec<String>);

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
            paths: m.paths.clone(),
            ssh_hosts: m.ssh.hosts.clone(),
            secrets: m.secrets.clone(),
            concurrency: None,
            allow_unsandboxed: false,
        }
    }

    /// Whether a capability is granted.
    pub fn has(&self, cap: Capability) -> bool {
        self.capabilities.contains(&cap)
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
        if let Some(c) = self.concurrency
            && (c == 0 || c > m.concurrency)
        {
            e.push(format!("concurrency {c} is outside 1..={}", m.concurrency));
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
        g.concurrency = Some(5);
        let err = g.check_within(&m).unwrap_err();
        assert_eq!(err.0.len(), 6, "{err}");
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
}
