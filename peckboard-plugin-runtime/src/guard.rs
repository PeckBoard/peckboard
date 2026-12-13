//! The capability guard: every import a plugin calls passes through
//! [`Guard::call`], which checks the grant, records the audit line and only
//! then calls the [`HostApi`].

use std::sync::Arc;

use peckboard_plugin_manifest::{Capability, Grant, HostPattern, Import, Manifest};
use serde_json::Value;

use crate::audit::{AuditEvent, AuditSink, Outcome};
use crate::broker::HttpBroker;
use crate::cancel::CancelToken;
use crate::host_api::{CallInfo, HostApi, HostCx, HostResult, dispatch};
use crate::network::{NetPolicy, Resolver};
use crate::paths::{self, Access, PathGrant};

/// Size limits on data crossing the host-call boundary.
#[derive(Clone, Copy, Debug)]
pub struct GuardLimits {
    /// Largest input a plugin may pass to one host call.
    pub max_input_bytes: usize,
    /// Largest result a host call may hand back to the plugin.
    pub max_output_bytes: usize,
}

impl Default for GuardLimits {
    fn default() -> Self {
        GuardLimits {
            max_input_bytes: 4 * 1024 * 1024,
            max_output_bytes: 16 * 1024 * 1024,
        }
    }
}

/// Checks every import against the plugin's grant.
pub struct Guard {
    plugin_id: Arc<str>,
    manifest: Arc<Manifest>,
    grant: Arc<Grant>,
    api: Arc<dyn HostApi>,
    audit: Arc<dyn AuditSink>,
    resolver: Arc<dyn Resolver>,
    broker: Arc<HttpBroker>,
    ssh_hosts: Vec<HostPattern>,
    paths: Vec<PathGrant>,
    limits: GuardLimits,
}

impl std::fmt::Debug for Guard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Guard")
            .field("plugin_id", &self.plugin_id)
            .finish_non_exhaustive()
    }
}

fn parse(input: &str) -> Value {
    serde_json::from_str(input).unwrap_or(Value::Null)
}

fn str_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

fn summary(input: &str) -> String {
    const MAX: usize = 200;
    if input.len() <= MAX {
        input.to_string()
    } else {
        let mut end = MAX;
        while !input.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}…", &input[..end])
    }
}

impl Guard {
    /// Build a guard for one loaded plugin.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        plugin_id: Arc<str>,
        manifest: Arc<Manifest>,
        grant: Arc<Grant>,
        api: Arc<dyn HostApi>,
        audit: Arc<dyn AuditSink>,
        resolver: Arc<dyn Resolver>,
        broker: Arc<HttpBroker>,
        limits: GuardLimits,
    ) -> Guard {
        let ssh_hosts = grant
            .ssh_hosts
            .iter()
            .filter_map(|h| HostPattern::parse(h).ok())
            .collect();
        let paths = paths::resolve_grants(&grant.paths);
        Guard {
            plugin_id,
            manifest,
            grant,
            api,
            audit,
            resolver,
            broker,
            ssh_hosts,
            paths,
            limits,
        }
    }

    /// The broker counting this plugin's HTTP requests.
    pub fn broker(&self) -> &Arc<HttpBroker> {
        &self.broker
    }

    fn record(&self, call: &CallInfo, import: Import, outcome: Outcome, detail: String) {
        self.audit.record(AuditEvent {
            plugin_id: self.plugin_id.to_string(),
            call_id: call.call_id,
            hook: call.hook.clone(),
            import: import.to_string(),
            capability: import.capability().map(|c| c.as_str().to_string()),
            outcome,
            detail,
            at_ms: AuditEvent::now_ms(),
        });
    }

    fn deny(&self, call: &CallInfo, import: Import, reason: String) -> HostResult {
        self.record(call, import, Outcome::Denied, reason.clone());
        Err(format!("denied: {reason}"))
    }

    /// Check one import call and, when allowed, run it.
    pub async fn call(
        &self,
        call: &Arc<CallInfo>,
        cancel: &CancelToken,
        import: Import,
        mut input: String,
    ) -> HostResult {
        if input.len() > self.limits.max_input_bytes {
            return self.deny(
                call,
                import,
                format!(
                    "input of {} bytes exceeds the {}-byte host-call limit",
                    input.len(),
                    self.limits.max_input_bytes
                ),
            );
        }
        if let Some(cap) = import.capability()
            && !self.grant.has(cap)
        {
            return self.deny(call, import, format!("capability '{cap}' is not granted"));
        }

        let mut allowed_detail: Option<String> = None;
        let mut http = None;
        let mut http_permit = None;
        match import {
            Import::GetPluginSetting => {
                let v = parse(&input);
                let key = str_field(&v, "key").unwrap_or("").trim();
                if let Some(def) = self.manifest.setting(key)
                    && def.secret
                    && !(self.grant.has(Capability::Secrets)
                        && self.grant.secrets.iter().any(|s| s == key))
                {
                    return self.deny(
                        call,
                        import,
                        format!("secret setting '{key}' is not granted"),
                    );
                }
            }
            Import::SetPluginSetting => {
                let v = parse(&input);
                let key = str_field(&v, "key").unwrap_or("").trim();
                let reason = match self.manifest.setting(key) {
                    None => Some(format!("setting '{key}' is not declared")),
                    Some(d) if d.secret => Some(format!(
                        "setting '{key}' is secret; it is written only through the admin settings API"
                    )),
                    Some(_) if self.manifest.is_origin_setting(key) => Some(format!(
                        "setting '{key}' names a network origin; it is written only through the admin settings API"
                    )),
                    Some(d) if !d.plugin_writable => {
                        Some(format!("setting '{key}' is not plugin_writable"))
                    }
                    Some(_) => None,
                };
                if let Some(r) = reason {
                    return self.deny(call, import, r);
                }
            }
            Import::HttpRequest => {
                let v = parse(&input);
                let url = str_field(&v, "url").unwrap_or("").to_string();
                let mut origins = Vec::new();
                for key in &self.grant.network.origin_settings {
                    if let Some(val) = self.api.setting_value(&self.plugin_id, key).await {
                        origins.push(val);
                    }
                }
                let policy = NetPolicy::new(&self.grant.network, &origins);
                let target = match policy.check_url(&url, self.resolver.as_ref()).await {
                    Ok(t) => t,
                    Err(d) => return self.deny(call, import, d.0),
                };
                let permit = match self.broker.begin() {
                    Ok(p) => p,
                    Err(e) => return self.deny(call, import, e.to_string()),
                };
                let method = str_field(&v, "method")
                    .unwrap_or("GET")
                    .to_ascii_uppercase();
                allowed_detail = Some(format!("{method} {}", target.url));
                http = Some(target);
                http_permit = Some(permit);
            }
            Import::Exec => {
                let v = parse(&input);
                let command = str_field(&v, "command").unwrap_or("");
                if !self.grant.exec_programs.iter().any(|p| p == command) {
                    return self.deny(call, import, format!("program '{command}' is not granted"));
                }
                allowed_detail = Some(summary(&input));
            }
            Import::ExecAny => allowed_detail = Some(summary(&input)),
            Import::SshProbe | Import::SshExec | Import::SshReadFile | Import::SshWriteFile => {
                let v = parse(&input);
                let host = str_field(&v, "host").unwrap_or("");
                // A `port` that is present but not a valid port number is
                // refused: checking it as 22 could approve a different port
                // than the host operation later parses.
                let port = match v.get("port") {
                    None | Some(Value::Null) => 22,
                    Some(p) => match p.as_u64().and_then(|p| u16::try_from(p).ok()) {
                        Some(p) if p != 0 => p,
                        _ => {
                            return self.deny(
                                call,
                                import,
                                format!("ssh port {p} is not a valid port number"),
                            );
                        }
                    },
                };
                if host.is_empty() || !self.ssh_hosts.iter().any(|p| p.matches(host, port)) {
                    return self.deny(
                        call,
                        import,
                        format!("ssh host '{host}:{port}' is outside the granted host patterns"),
                    );
                }
                let uses_vault_key = v.pointer("/auth/key_id").is_some();
                if uses_vault_key && !self.grant.has(Capability::SshKeys) {
                    return self.deny(
                        call,
                        import,
                        "using a vault key needs capability 'ssh-keys'".into(),
                    );
                }
                allowed_detail = Some(format!("{host}:{port}"));
            }
            Import::ReadPath | Import::ListPath | Import::WritePath => {
                let mut v = parse(&input);
                let path = str_field(&v, "path").unwrap_or("").to_string();
                let access = if import == Import::WritePath {
                    Access::Write
                } else {
                    Access::Read
                };
                let resolved = match paths::check(&path, &self.paths, access) {
                    Ok(p) => p,
                    Err(e) => return self.deny(call, import, e),
                };
                let shown = resolved.to_string_lossy().into_owned();
                v["path"] = Value::String(shown.clone());
                input = v.to_string();
                allowed_detail = Some(shown);
            }
            i if matches!(
                i.capability(),
                Some(Capability::SessionsControl) | Some(Capability::SessionsOrchestrate)
            ) =>
            {
                allowed_detail = Some(summary(&input));
            }
            _ => {}
        }
        if let Some(d) = allowed_detail {
            self.record(call, import, Outcome::Allowed, d);
        }

        let cx = HostCx {
            call: call.clone(),
            cancel: cancel.clone(),
            import,
            http,
            http_permit,
        };
        let result = tokio::select! {
            biased;
            _ = cancel.as_tokio().cancelled() => Err("cancelled: the plugin call ended".to_string()),
            r = dispatch(self.api.as_ref(), &cx, input) => r,
        };
        let out = result?;
        if out.len() > self.limits.max_output_bytes {
            return Err(format!(
                "host result of {} bytes exceeds the {}-byte limit",
                out.len(),
                self.limits.max_output_bytes
            ));
        }
        if let Some(p) = &cx.http_permit {
            p.ensure(out.len()).map_err(|e| e.to_string())?;
        }
        Ok(out)
    }
}
