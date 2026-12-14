//! The capability guard: every import a plugin calls passes through
//! [`Guard::call`], which checks the grant, records the audit line and only
//! then calls the [`HostApi`].
//!
//! Denials are collapsed and rate-limited per plugin load: within
//! [`DENIAL_WINDOW`] the first denial of each import and reason is recorded,
//! repeats are counted, at most [`DENIALS_PER_WINDOW`] distinct denials are
//! recorded, and when the window ends one record per repeated denial (with
//! its count) and one record of the suppressed rest (with the number and
//! names of the distinct imports suppressed) are written. Allowed
//! operations are recorded before they run, and refused when the record
//! cannot be queued within [`REQUIRED_AUDIT_WAIT`]. Every detail and
//! denial reason is capped at [`crate::audit::MAX_DETAIL_BYTES`] where it is created
//! ([`clean_detail`]): a reason can quote a plugin-controlled string of up
//! to the host-call input limit.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use peckboard_plugin_manifest::{Capability, Grant, HostPattern, Import, Manifest};
use serde_json::Value;

use crate::audit::{
    AuditEvent, AuditSink, Outcome, audit_url, cap_detail, clean_detail, input_summary,
};
use crate::broker::HttpBroker;
use crate::cancel::CancelToken;
use crate::host_api::{CallInfo, HostApi, HostCx, HostResult, dispatch};
use crate::network::{NetPolicy, Resolver};
use crate::paths::{self, Access, PathGrant};

/// Window over which denials are collapsed and counted.
pub const DENIAL_WINDOW: Duration = Duration::from_secs(1);
/// Distinct denials recorded per plugin load and window; the rest are
/// counted in one "suppressed" record.
pub const DENIALS_PER_WINDOW: usize = 20;
/// How long an allowed operation waits for its audit record to be queued
/// before the call is refused.
pub const REQUIRED_AUDIT_WAIT: Duration = Duration::from_secs(2);
/// The `import` of the audit record of a hook not delivered for a missing
/// grant.
pub const HOOK_DELIVERY_IMPORT: &str = "hook-delivery";

mod own_grant;

/// Per-load denial collapsing and rate limiting.
#[derive(Debug)]
struct DenialLimiter {
    window_start: Instant,
    /// Recorded in this window: (import, capability, reason) → repeats since.
    seen: HashMap<(Import, String), u64>,
    /// Denials beyond [`DENIALS_PER_WINDOW`] in this window (all counted).
    suppressed: u64,
    /// The distinct imports of the suppressed denials (named in the
    /// window's summary record).
    suppressed_imports: BTreeSet<String>,
}

impl DenialLimiter {
    fn new() -> Self {
        DenialLimiter {
            window_start: Instant::now(),
            seen: HashMap::new(),
            suppressed: 0,
            suppressed_imports: BTreeSet::new(),
        }
    }
}

/// What the limiter decided for one denial.
enum DenialAction {
    Record,
    Counted,
}

/// A summary record of a denial window: `event` (text form) stands for
/// `count` further occurrences of the denial whose detail is `base`.
struct Summary {
    event: AuditEvent,
    base: String,
    count: u64,
}

/// The base detail of the record counting denials beyond
/// [`DENIALS_PER_WINDOW`] in a window.
fn suppressed_base() -> String {
    format!(
        "further denials suppressed (more than {DENIALS_PER_WINDOW} distinct denials in one window)"
    )
}

/// The text of a window's suppressed-denials record: how many denials
/// beyond [`DENIALS_PER_WINDOW`] were counted, and how many distinct
/// imports they came from, by name (so a flood of one harmless denial
/// cannot hide which other imports were probed).
fn suppressed_detail(count: u64, secs: f64, imports: &BTreeSet<String>) -> String {
    let names: Vec<&str> = imports.iter().map(String::as_str).collect();
    cap_detail(&format!(
        "{count} further denial{} suppressed within {secs:.1} s (more than {DENIALS_PER_WINDOW} distinct denials), from {} distinct import{}: {}",
        if count == 1 { "" } else { "s" },
        names.len(),
        if names.len() == 1 { "" } else { "s" },
        names.join(", ")
    ))
}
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
    /// Directories no path or working directory may reach (resolved).
    protected: Vec<PathBuf>,
    limits: GuardLimits,
    denials: Mutex<DenialLimiter>,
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

/// Cap an audit detail at 200 bytes (on a character boundary).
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
/// Names of the in-memory files an exec request carries (`files` object:
/// name → content), sorted. Contents are never looked at here.
fn exec_file_names(v: &Value) -> Vec<String> {
    let mut names: Vec<String> = v
        .get("files")
        .and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    names.sort();
    names
}

/// The audit detail of an allowed exec: program name, argument count, for a
/// plugin granted `exec-network` whether this program may connect,
/// the working directory or Peckboard folder and the names of in-memory
/// files. Argument values and file contents are never recorded (they may
/// hold secrets).
fn exec_detail(v: &Value, folder: Option<&str>, network: Option<bool>) -> String {
    let command = str_field(v, "command").unwrap_or("");
    let argc = v.get("args").and_then(Value::as_array).map_or(0, Vec::len);
    let mut out = format!(
        "program '{command}', {argc} argument{}",
        if argc == 1 { "" } else { "s" }
    );
    match network {
        Some(true) => out.push_str(", network allowed"),
        Some(false) => out.push_str(", network closed"),
        None => {}
    }
    if let Some(cwd) = str_field(v, "cwd") {
        out.push_str(&format!(", working directory {cwd}"));
    }
    if let Some(folder) = folder {
        out.push_str(&format!(", in folder {folder}"));
    }
    let files = exec_file_names(v);
    if !files.is_empty() {
        out.push_str(&format!(", files: {}", files.join(", ")));
    }
    summary(&out)
}

fn requests_any_host(patterns: &[String]) -> bool {
    patterns.iter().any(|h| h.trim() == "*")
}
impl Guard {
    /// Build a guard for one loaded plugin. `protected` lists directories
    /// no granted path or program working directory may reach.
    ///
    /// # Panics
    ///
    /// When a protected directory is relative or cannot be resolved
    /// ([`paths::resolve_protected`]). [`crate::PluginHostBuilder::try_build`]
    /// refuses such a directory first, so a host never gets here with one.
    #[allow(clippy::too_many_arguments)]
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
        protected: &[PathBuf],
    ) -> Guard {
        let ssh_hosts = grant
            .ssh_hosts
            .iter()
            .filter_map(|h| HostPattern::parse(h).ok())
            .collect();
        let paths = paths::resolve_grants(&grant.paths);
        let protected = paths::resolve_protected(protected)
            .unwrap_or_else(|e| panic!("plugin guard for '{plugin_id}': {e}"));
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
            protected,
            limits,
            denials: Mutex::new(DenialLimiter::new()),
        }
    }

    /// The broker counting this plugin's HTTP requests.
    pub fn broker(&self) -> &Arc<HttpBroker> {
        &self.broker
    }

    fn event(
        &self,
        call: &CallInfo,
        import: Import,
        outcome: Outcome,
        detail: String,
    ) -> AuditEvent {
        AuditEvent {
            plugin_id: self.plugin_id.to_string(),
            call_id: call.call_id,
            hook: call.hook.clone(),
            import: import.to_string(),
            capability: import.capability().map(|c| c.as_str().to_string()),
            outcome,
            detail: clean_detail(&detail),
            at_ms: AuditEvent::now_ms(),
        }
    }

    /// Record an allowed operation before it runs. Waits up to
    /// [`REQUIRED_AUDIT_WAIT`] for queue space; when the record still
    /// cannot be queued (or the call ends meanwhile) the operation is
    /// refused: nothing runs unaudited.
    async fn record_required(
        &self,
        call: &CallInfo,
        cancel: &CancelToken,
        import: Import,
        detail: String,
    ) -> Result<(), String> {
        let mut event = self.event(call, import, Outcome::Allowed, detail);
        let until = Instant::now() + REQUIRED_AUDIT_WAIT;
        loop {
            match self.audit.try_record_required(event) {
                Ok(()) => return Ok(()),
                Err(back) => event = *back,
            }
            if Instant::now() >= until || cancel.as_tokio().is_cancelled() {
                tracing::warn!(
                    target: "peckboard::plugin::audit",
                    plugin = %self.plugin_id, import = %import,
                    "audit queue full: operation refused"
                );
                return Err(
                    "denied: the audit record could not be queued (audit queue full); the operation did not run"
                        .into(),
                );
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn deny(&self, call: &CallInfo, import: Import, reason: String) -> HostResult {
        // The record never holds a URL's query or user information, even
        // when a refusal reason quotes one, and is capped at
        // MAX_DETAIL_BYTES (the limiter key too); the plugin gets its own
        // text.
        let recorded = clean_detail(&reason);
        let action = {
            let mut l = self.denials.lock().unwrap_or_else(|e| e.into_inner());
            let summaries = self.roll_window(&mut l, false);
            let key = (import, recorded.clone());
            let action = if let Some(n) = l.seen.get_mut(&key) {
                *n += 1;
                DenialAction::Counted
            } else if l.seen.len() >= DENIALS_PER_WINDOW {
                l.suppressed += 1;
                l.suppressed_imports.insert(import.to_string());
                DenialAction::Counted
            } else {
                l.seen.insert(key, 0);
                DenialAction::Record
            };
            drop(l);
            self.write_summaries(summaries);
            action
        };
        if let DenialAction::Record = action {
            self.audit
                .record(self.event(call, import, Outcome::Denied, recorded));
        }
        Err(format!("denied: {reason}"))
    }

    fn write_summaries(&self, summaries: Vec<Summary>) {
        for s in summaries {
            self.audit.record_repeated(s.event, &s.base, s.count);
        }
    }

    /// End the denial window when it is over (or `force`): the summary
    /// records of repeated and suppressed denials, to be written by the
    /// caller after the lock is released.
    fn roll_window(&self, l: &mut DenialLimiter, force: bool) -> Vec<Summary> {
        let now = Instant::now();
        if !force && now.duration_since(l.window_start) < DENIAL_WINDOW {
            return Vec::new();
        }
        let secs = now.duration_since(l.window_start).as_secs_f64();
        let mut out = Vec::new();
        let mut seen: Vec<((Import, String), u64)> = l.seen.drain().collect();
        seen.sort_by(|a, b| a.0.1.cmp(&b.0.1));
        for ((import, reason), n) in seen {
            if n > 0 {
                out.push(Summary {
                    event: AuditEvent {
                        plugin_id: self.plugin_id.to_string(),
                        call_id: 0,
                        hook: String::new(),
                        import: import.to_string(),
                        capability: import.capability().map(|c| c.as_str().to_string()),
                        outcome: Outcome::Denied,
                        detail: cap_detail(&format!(
                            "{reason} (repeated {n} more time{} within {secs:.1} s)",
                            if n == 1 { "" } else { "s" }
                        )),
                        at_ms: AuditEvent::now_ms(),
                    },
                    base: reason,
                    count: n,
                });
            }
        }
        if l.suppressed > 0 {
            out.push(Summary {
                event: AuditEvent {
                    plugin_id: self.plugin_id.to_string(),
                    call_id: 0,
                    hook: String::new(),
                    import: "denials".into(),
                    capability: None,
                    outcome: Outcome::Denied,
                    detail: suppressed_detail(l.suppressed, secs, &l.suppressed_imports),
                    at_ms: AuditEvent::now_ms(),
                },
                base: suppressed_base(),
                count: l.suppressed,
            });
        }
        l.suppressed = 0;
        l.suppressed_imports.clear();
        l.window_start = now;
        out
    }

    /// Write the summary records of a denial window that is over. Called
    /// at the end of every plugin call and by the pool reaper.
    pub fn flush_audit(&self) {
        self.flush(false);
    }

    /// Write every pending denial summary now (at unload).
    pub fn flush_audit_now(&self) {
        self.flush(true);
    }

    fn flush(&self, force: bool) {
        let summaries = {
            let mut l = self.denials.lock().unwrap_or_else(|e| e.into_inner());
            self.roll_window(&mut l, force)
        };
        self.write_summaries(summaries);
    }

    /// Record that `hook` was not delivered because `cap` is not granted
    /// (once per load and hook; the plugin never sees the hook).
    pub(crate) fn record_hook_refusal(&self, hook: &str, cap: Capability) {
        self.audit.record(AuditEvent {
            plugin_id: self.plugin_id.to_string(),
            call_id: 0,
            hook: hook.to_string(),
            import: HOOK_DELIVERY_IMPORT.into(),
            capability: Some(cap.as_str().to_string()),
            outcome: Outcome::Denied,
            detail: clean_detail(&format!(
                "hook '{hook}' not delivered: its payload needs capability '{cap}', which is not granted (recorded once per load)"
            )),
            at_ms: AuditEvent::now_ms(),
        });
    }

    fn check_path(&self, path: &str, access: Access) -> Result<PathBuf, String> {
        let resolved = paths::check(path, &self.paths, access)?;
        paths::refuse_protected(&resolved, &self.protected)?;
        Ok(resolved)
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
        if let Some(cap) = import.capability()
            && self.manifest.is_hooks_only(cap)
        {
            return self.deny(
                call,
                import,
                format!(
                    "capability '{cap}' is marked hooks_only in the manifest: it only delivers hook payloads, its host functions cannot be called"
                ),
            );
        }
        // The plugin's own network grant: no capability, nothing to audit
        // (read-only, reveals only the caller's grant); answered here, not
        // by the host.
        if import == Import::GrantedNetwork {
            return Ok(own_grant::granted_network(
                &self.plugin_id,
                &self.manifest,
                &self.grant,
                self.api.as_ref(),
            )
            .await);
        }

        let mut allowed_detail: Option<String> = None;
        let mut http = None;
        let mut http_permit = None;
        match import {
            Import::GetPluginSetting => {
                let v = parse(&input);
                let key = str_field(&v, "key").unwrap_or("").trim();
                // Only keys the current manifest declares: a value stored
                // under a key an earlier version declared stays unreadable.
                match self.manifest.setting(key) {
                    None => {
                        return self.deny(call, import, format!("setting '{key}' is not declared"));
                    }
                    Some(def)
                        if def.secret
                            && !(self.grant.has(Capability::Secrets)
                                && self.grant.secrets.iter().any(|s| s == key)) =>
                    {
                        return self.deny(
                            call,
                            import,
                            format!("secret setting '{key}' is not granted"),
                        );
                    }
                    Some(_) => {}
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
                for key in &self.grant.network.origin_list_settings {
                    origins.extend(self.api.setting_list(&self.plugin_id, key).await);
                }
                let policy = NetPolicy::new(&self.grant.network, &origins);
                let target = match policy.check_url(&url, self.resolver.as_ref()).await {
                    Ok(t) => t,
                    Err(d) => {
                        let mut reason = d.0;
                        if reason.contains("is not in the network grant")
                            && requests_any_host(&self.manifest.network.hosts)
                            && !requests_any_host(&self.grant.network.hosts)
                        {
                            reason.push_str(
                                "; not granted: network host '*' (any host), which the plugin requested",
                            );
                        }
                        return self.deny(call, import, reason);
                    }
                };
                let permit = match self.broker.begin() {
                    Ok(p) => p,
                    Err(e) => return self.deny(call, import, e.to_string()),
                };
                let method = str_field(&v, "method")
                    .unwrap_or("GET")
                    .to_ascii_uppercase();
                allowed_detail = Some(format!("{method} {}", audit_url(&target.url)));
                http = Some(target);
                http_permit = Some(permit);
            }
            Import::Exec | Import::ExecAny => {
                let mut v = parse(&input);
                let command = str_field(&v, "command").unwrap_or("").to_string();
                if import == Import::Exec && !self.grant.exec_programs.contains(&command) {
                    return self.deny(call, import, format!("program '{command}' is not granted"));
                }
                let has_cwd = !matches!(v.get("cwd"), None | Some(Value::Null));
                // A Peckboard folder the call names: its directory becomes
                // the working directory and is readable (capability
                // `exec-folders`). The host resolves the id again.
                let mut folder = None;
                match v.get("folder_id") {
                    None | Some(Value::Null) => {}
                    Some(Value::String(id)) => {
                        if !self.grant.has(Capability::ExecFolders) {
                            return self.deny(
                                call,
                                import,
                                format!(
                                    "folder_id '{id}' needs capability 'exec-folders', which is not granted"
                                ),
                            );
                        }
                        if has_cwd {
                            return self.deny(
                                call,
                                import,
                                "pass either cwd or folder_id, not both".into(),
                            );
                        }
                        match self.api.folder_path(id).await {
                            Some(dir) => {
                                let inside = paths::resolve(std::path::Path::new(&dir))
                                    .map_err(|e| e.to_string())
                                    .and_then(|p| paths::refuse_protected(&p, &self.protected));
                                if let Err(e) = inside {
                                    return self.deny(call, import, format!("folder '{id}': {e}"));
                                }
                                folder = Some(format!("{dir} (id {id})"))
                            }
                            None => return Err(format!("unknown folder id '{id}'")),
                        }
                    }
                    Some(_) => {
                        return self.deny(call, import, "folder_id must be a string".into());
                    }
                }
                // A working directory other than the caller's folder must lie
                // inside a granted path (read or read-write); the host gets
                // the resolved path.
                match v.get("cwd") {
                    None | Some(Value::Null) => {}
                    Some(Value::String(dir)) => {
                        if !self.grant.has(Capability::Paths) {
                            return self.deny(
                                call,
                                import,
                                format!(
                                    "working directory '{dir}' needs a granted path (capability 'paths' is not granted)"
                                ),
                            );
                        }
                        let resolved = match self.check_path(dir, Access::Read) {
                            Ok(p) => p,
                            Err(e) => {
                                return self.deny(call, import, format!("working directory: {e}"));
                            }
                        };
                        v["cwd"] = Value::String(resolved.to_string_lossy().into_owned());
                        input = v.to_string();
                    }
                    Some(_) => {
                        return self.deny(call, import, "cwd must be a string".into());
                    }
                }
                // With `exec-network` granted, say whether this program
                // gets it (`exec.network_programs`); without, none does.
                let network = self.grant.has(Capability::ExecNetwork).then(|| {
                    self.grant
                        .program_network(&self.manifest.exec.network_programs, &command)
                });
                allowed_detail = Some(exec_detail(&v, folder.as_deref(), network));
            }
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
                    let mut reason =
                        format!("ssh host '{host}:{port}' is outside the granted host patterns");
                    if requests_any_host(&self.manifest.ssh.hosts)
                        && !requests_any_host(&self.grant.ssh_hosts)
                    {
                        reason.push_str(
                            "; not granted: SSH host '*' (any host), which the plugin requested",
                        );
                    }
                    return self.deny(call, import, reason);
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
                let resolved = match self.check_path(&path, access) {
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
                allowed_detail = Some(input_summary(&input));
            }
            _ => {}
        }
        if let Some(d) = allowed_detail {
            self.record_required(call, cancel, import, d).await?;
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
