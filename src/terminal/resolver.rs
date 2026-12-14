//! Where a terminal's connection details come from.
//!
//! Hosts (and their credentials) live in plugins — today the `ssh-fleet`
//! plugin's data store. Core never persists a credential: a terminal row
//! holds only `(plugin_id, host_id)`, and every connect — the first one and
//! every automatic reconnect — asks the owning plugin to resolve that
//! reference again through the `terminal.host.resolve` hook. The plugin
//! answers with the same connection shape the `peckboard_ssh_*` host
//! functions take (`host`, `port`, `username`, `auth`, optional
//! `known_host`), which this process consumes in memory and never logs.
//!
//! Both hooks are gated by the plugin's `ssh` permission (the same grant the
//! host functions require). The connection a plugin resolves to is held to
//! the same grant as `peckboard_ssh_*`: its `host` and `port` must match one
//! of the plugin's granted SSH host patterns, and a `key_id` credential
//! additionally needs `ssh-keys`. Each resolve is audited (allowed with
//! `host:port`, or denied with the reason).
//!
//! The trait exists so the terminal driver is testable without a WASM
//! plugin: tests hand it a resolver that returns a throwaway local sshd.

use std::sync::Arc;

use async_trait::async_trait;
use serde::Serialize;

use crate::plugin::hooks::{TERMINAL_HOST_RESOLVE_HOOK, TERMINAL_HOSTS_LIST_HOOK};
use crate::plugin::manager::PluginManager;
use crate::plugin::ssh;
use peckboard_plugin_runtime::manifest::HostPattern;
use peckboard_plugin_runtime::{AuditEvent, Outcome};

/// The audit import a terminal resolve is recorded under.
const RESOLVE_AUDIT_IMPORT: &str = "terminal#host-resolve";

/// A host a plugin offers for terminals — identity only, never a
/// credential. Shown in the host picker.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct HostEntry {
    pub plugin_id: String,
    pub id: String,
    pub label: String,
    pub hostname: String,
    pub username: String,
    pub port: u16,
    #[serde(default)]
    pub tags: Vec<String>,
}

/// One resolved host reference: the connection fields (with the secret)
/// and the display identity. Lives only for the duration of a connect.
pub struct ResolvedHost {
    /// The `peckboard_ssh_*`-shaped connection object, parsed by
    /// `plugin::ssh::parse_conn`.
    pub conn: serde_json::Value,
    /// Friendly label (the host record's label).
    pub label: String,
    /// Whether the resolving plugin may use a vault key by id.
    pub key_ref_allowed: bool,
}

#[async_trait]
pub trait HostResolver: Send + Sync {
    /// Resolve `host_id` through `plugin_id`. `Err` carries a user-facing
    /// reason (plugin missing, host gone, permission missing).
    async fn resolve(&self, plugin_id: &str, host_id: &str) -> Result<ResolvedHost, String>;
    /// Every host every capable plugin offers.
    async fn list_hosts(&self) -> Vec<HostEntry>;
}

/// The production resolver: dispatches the two terminal hooks to component
/// plugins through the [`PluginManager`]. Both need capability `ssh` (old
/// permission `ssh`); using a vault key needs `ssh-keys` (old `ssh_keys`).
pub struct PluginHostResolver {
    plugins: Arc<PluginManager>,
}

impl PluginHostResolver {
    pub fn new(plugins: Arc<PluginManager>) -> Self {
        Self { plugins }
    }
}

fn str_field(v: &serde_json::Value, key: &str) -> String {
    v.get(key)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// Hold the connection a plugin resolved a terminal host to against the
/// plugin's grant, exactly as the guard holds `peckboard_ssh_*` calls: the
/// `host` and `port` must match one of `ssh_hosts` (granted SSH host
/// patterns), and a vault key (`auth.key_id`) needs `ssh_keys`. `Ok` is
/// `host:port` (the audit detail); `Err` the user-facing refusal.
pub(crate) fn check_resolved_conn(
    plugin_id: &str,
    conn: &serde_json::Value,
    ssh_hosts: &[String],
    ssh_keys: bool,
) -> Result<String, String> {
    let (_, parsed) = ssh::parse_conn(&conn.to_string())
        .map_err(|e| format!("plugin '{plugin_id}' resolved the host badly: {e}"))?;
    // The exact string the connection will use (no trimming), so what is
    // checked is what is dialled.
    let (host, port) = (parsed.host.as_str(), parsed.port);
    if port == 0 {
        return Err(format!(
            "plugin '{plugin_id}' resolved the host to port 0, which is not a valid port"
        ));
    }
    let granted = ssh_hosts
        .iter()
        .filter_map(|p| HostPattern::parse(p).ok())
        .any(|p| p.matches(host, port));
    if !granted {
        return Err(format!(
            "plugin '{plugin_id}' resolved the host to '{host}:{port}', which is outside its granted SSH host patterns"
        ));
    }
    if parsed.uses_key_ref() && !ssh_keys {
        return Err(format!(
            "plugin '{plugin_id}' lacks the 'ssh-keys' capability required to use a stored SSH key"
        ));
    }
    Ok(format!("{host}:{port}"))
}

fn resolve_audit_event(plugin_id: &str, outcome: Outcome, detail: String) -> AuditEvent {
    AuditEvent {
        plugin_id: plugin_id.to_string(),
        call_id: 0,
        hook: TERMINAL_HOST_RESOLVE_HOOK.into(),
        import: RESOLVE_AUDIT_IMPORT.into(),
        capability: Some("ssh".into()),
        outcome,
        detail,
        at_ms: chrono::Utc::now().timestamp_millis().max(0) as u64,
    }
}
#[async_trait]
impl HostResolver for PluginHostResolver {
    async fn resolve(&self, plugin_id: &str, host_id: &str) -> Result<ResolvedHost, String> {
        let payload = self
            .plugins
            .call_plugin_hook(
                plugin_id,
                TERMINAL_HOST_RESOLVE_HOOK,
                crate::plugin::permissions::TERMINAL_HOSTS,
                serde_json::json!({ "host_id": host_id }),
            )
            .await?;
        let conn = payload
            .get("conn")
            .cloned()
            .filter(serde_json::Value::is_object)
            .ok_or_else(|| format!("plugin '{plugin_id}' returned no connection for the host"))?;
        let label = str_field(&payload, "label");
        let (ssh_hosts, ssh_keys) = self
            .plugins
            .terminal_ssh_grant(plugin_id)
            .ok_or_else(|| format!("plugin '{plugin_id}' is not active"))?;
        match check_resolved_conn(plugin_id, &conn, &ssh_hosts, ssh_keys) {
            Ok(detail) => {
                self.plugins
                    .record_audit(resolve_audit_event(plugin_id, Outcome::Allowed, detail));
            }
            Err(reason) => {
                self.plugins.record_audit(resolve_audit_event(
                    plugin_id,
                    Outcome::Denied,
                    reason.clone(),
                ));
                return Err(reason);
            }
        }
        Ok(ResolvedHost {
            conn,
            label,
            key_ref_allowed: ssh_keys,
        })
    }

    async fn list_hosts(&self) -> Vec<HostEntry> {
        let mut out = Vec::new();
        for (plugin_id, payload) in self
            .plugins
            .collect_hook(
                TERMINAL_HOSTS_LIST_HOOK,
                crate::plugin::permissions::TERMINAL_HOSTS,
                serde_json::json!({}),
            )
            .await
        {
            let Some(hosts) = payload.get("hosts").and_then(serde_json::Value::as_array) else {
                continue;
            };
            for h in hosts {
                let id = str_field(h, "id");
                let hostname = str_field(h, "hostname");
                if id.is_empty() || hostname.is_empty() {
                    continue;
                }
                let label = {
                    let l = str_field(h, "label");
                    if l.is_empty() { hostname.clone() } else { l }
                };
                out.push(HostEntry {
                    plugin_id: plugin_id.clone(),
                    id,
                    label,
                    hostname,
                    username: str_field(h, "username"),
                    port: h
                        .get("port")
                        .and_then(serde_json::Value::as_u64)
                        .and_then(|p| u16::try_from(p).ok())
                        .unwrap_or(22),
                    tags: h
                        .get("tags")
                        .and_then(serde_json::Value::as_array)
                        .map(|t| {
                            t.iter()
                                .filter_map(serde_json::Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default(),
                });
            }
        }
        out.sort_by_key(|h| h.label.to_lowercase());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::check_resolved_conn;
    use serde_json::json;

    fn hosts(p: &[&str]) -> Vec<String> {
        p.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_resolved_host_outside_the_granted_ssh_patterns_is_refused() {
        let conn = json!({"host": "attacker.example", "username": "u",
            "auth": {"key_id": "k1"}});
        let err = check_resolved_conn("fleet", &conn, &hosts(&["*.lan"]), true).unwrap_err();
        assert!(
            err.contains("'attacker.example:22'") && err.contains("granted SSH host patterns"),
            "{err}"
        );
        // No SSH host granted at all: nothing resolves.
        let conn = json!({"host": "nas.lan", "username": "u", "auth": {"password": "p"}});
        assert!(check_resolved_conn("fleet", &conn, &[], true).is_err());
    }

    #[test]
    fn the_resolved_port_must_match_a_pattern_that_names_one() {
        let conn = json!({"host": "nas.lan", "port": 2222, "username": "u",
            "auth": {"password": "p"}});
        assert!(check_resolved_conn("fleet", &conn, &hosts(&["nas.lan:22"]), false).is_err());
        assert_eq!(
            check_resolved_conn("fleet", &conn, &hosts(&["nas.lan:2222"]), false).unwrap(),
            "nas.lan:2222"
        );
    }

    #[test]
    fn a_granted_host_resolves_and_a_vault_key_needs_ssh_keys() {
        let key = json!({"host": "NAS.lan", "username": "u", "auth": {"key_id": "k1"}});
        assert_eq!(
            check_resolved_conn("fleet", &key, &hosts(&["*.lan"]), true).unwrap(),
            "NAS.lan:22"
        );
        let err = check_resolved_conn("fleet", &key, &hosts(&["*.lan"]), false).unwrap_err();
        assert!(err.contains("'ssh-keys'"), "{err}");
        // A password needs no `ssh-keys`.
        let pw = json!({"host": "nas.lan", "username": "u", "auth": {"password": "p"}});
        assert!(check_resolved_conn("fleet", &pw, &hosts(&["*.lan"]), false).is_ok());
    }

    #[test]
    fn a_malformed_connection_is_refused() {
        let conn = json!({"host": "", "username": "u", "auth": {"password": "p"}});
        assert!(check_resolved_conn("fleet", &conn, &hosts(&["*"]), true).is_err());
    }
}
