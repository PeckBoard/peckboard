//! Manifest types and validation.

use std::collections::{BTreeSet, HashSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Capability;
use crate::hooks::{SCHEDULE_FIRE, hook_capabilities};
use crate::pattern::{HostPattern, Origin};

/// Largest instance pool a manifest may ask for.
pub const MAX_CONCURRENCY: u8 = 16;
/// Default instance pool size.
pub const DEFAULT_CONCURRENCY: u8 = 1;
/// Default memory budget per instance, MiB.
pub const DEFAULT_MEMORY_MIB: u32 = 128;
/// Smallest memory budget per instance, MiB.
pub const MIN_MEMORY_MIB: u32 = 16;
/// Largest memory budget per instance, MiB.
pub const MAX_MEMORY_MIB: u32 = 512;
/// Default per-call deadline, seconds.
pub const DEFAULT_DEADLINE_SECS: u32 = 15;
/// Largest per-call deadline, seconds.
pub const MAX_DEADLINE_SECS: u32 = 610;
/// Calls a plugin handles at once unless the operator set another number:
/// at least this many, whatever (smaller) number the manifest asks for.
/// Owner decision, 2026-12-14: with one instance, a single slow call made
/// every other call to the plugin wait behind it and time out.
pub const FLOOR_CONCURRENCY: u8 = 5;
/// Per-call deadline unless the operator set another: at least this long,
/// whatever (shorter) deadline the manifest asks for. Same decision.
pub const FLOOR_DEADLINE_SECS: u32 = 120;
/// Shortest schedule period, seconds.
pub const MIN_SCHEDULE_SECS: u32 = 5;

fn default_concurrency() -> u8 {
    DEFAULT_CONCURRENCY
}
fn default_memory_mib() -> u32 {
    DEFAULT_MEMORY_MIB
}
fn default_deadline_secs() -> u32 {
    DEFAULT_DEADLINE_SECS
}
fn default_setting_kind() -> String {
    "string".to_string()
}

/// The static description of a plugin, stored as JSON in the component's
/// `peckboard-manifest` custom section.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// Plugin id: lowercase letters, digits and `-`, at most 64 characters.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Semantic version (`1.2.3`, optional pre-release).
    pub version: String,
    /// One-line description.
    #[serde(default)]
    pub description: String,
    /// Instance pool size (1 to 16). Calls beyond it wait for a free instance.
    #[serde(default = "default_concurrency")]
    pub concurrency: u8,
    /// Memory budget per instance across all its memories, MiB (16 to 512).
    #[serde(default = "default_memory_mib")]
    pub memory_mib: u32,
    /// Default per-call deadline, seconds (1 to 610).
    #[serde(default = "default_deadline_secs")]
    pub deadline_secs: u32,
    /// Requested capabilities.
    #[serde(default)]
    pub capabilities: BTreeSet<Capability>,
    /// Requested capabilities used only to receive hook payloads: the
    /// plugin imports none of their host functions, and the guard refuses
    /// every call to one (for example `cards` for `card.step.after`, without
    /// `create-card` / `update-card`). Each must be in `capabilities` and
    /// needed by a subscribed hook.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub hooks_only: BTreeSet<Capability>,
    /// Hook subscriptions.
    #[serde(default)]
    pub hooks: Vec<String>,
    /// Background schedules, delivered as hook `schedule.fire`.
    #[serde(default)]
    pub schedules: Vec<Schedule>,
    /// Settings shown in the Settings form.
    #[serde(default)]
    pub settings: Vec<SettingDef>,
    /// Secret settings the plugin may read (needs capability `secrets`).
    #[serde(default)]
    pub secrets: Vec<String>,
    /// Network access requested with capability `http`.
    #[serde(default)]
    pub network: NetworkRequest,
    /// Programs requested with capability `exec`.
    #[serde(default)]
    pub exec: ExecRequest,
    /// Path prefixes requested with capability `paths`.
    #[serde(default)]
    pub paths: Vec<PathRequest>,
    /// SSH hosts requested with capability `ssh`.
    #[serde(default)]
    pub ssh: SshRequest,
    /// MCP tools the plugin serves through `mcp.tool.invoke`.
    #[serde(default)]
    pub mcp_tools: Vec<McpTool>,
    /// HTTP routes the plugin serves.
    #[serde(default)]
    pub routes: Routes,
    /// UI declarations.
    #[serde(default)]
    pub ui: Ui,
}

/// A background schedule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Schedule {
    /// Name passed in the `schedule.fire` payload.
    pub name: String,
    /// Period, seconds (at least 5).
    pub every_secs: u32,
}

/// One setting.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SettingDef {
    /// Setting id.
    pub id: String,
    /// Label in the Settings form.
    #[serde(default)]
    pub label: String,
    /// Help text.
    #[serde(default)]
    pub description: String,
    /// `string`, `text`, `number`, `boolean`, `url`, `select`,
    /// `string_list` (a list of strings) or `key_value_list` (a list of
    /// `{key, value}` pairs).
    #[serde(rename = "type", default = "default_setting_kind")]
    pub kind: String,
    /// Placeholder shown in an empty input.
    #[serde(default)]
    pub placeholder: String,
    /// Choices for `select`.
    #[serde(default)]
    pub options: Vec<String>,
    /// Default value.
    #[serde(default)]
    pub default: Option<Value>,
    /// A secret: written only through the admin settings API, readable by
    /// the plugin only when listed under `secrets` and granted.
    #[serde(default)]
    pub secret: bool,
    /// The plugin may write this setting itself.
    #[serde(default)]
    pub plugin_writable: bool,
    /// Not rendered in the Settings form (only with `plugin_writable`).
    #[serde(default)]
    pub hidden: bool,
}

/// Network access request.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NetworkRequest {
    /// Host patterns (`api.example.com`, `*.example.com`, `host:port`, `*`).
    #[serde(default)]
    pub hosts: Vec<String>,
    /// Settings whose value (a URL) names an allowed origin.
    #[serde(default)]
    pub origin_settings: Vec<String>,
    /// Settings whose value is a list of allowed origins the operator typed
    /// (for example printer addresses): a `string_list` setting (each entry
    /// a URL) or a `key_value_list` setting (each value a URL). Same rules
    /// as `origin_settings`: written only through the admin settings API,
    /// each entry checked after DNS resolution, loopback and LAN entries
    /// need `loopback` / `lan`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub origin_list_settings: Vec<String>,
    /// Allow loopback addresses.
    #[serde(default)]
    pub loopback: bool,
    /// Allow private, link-local and shared (CGNAT) addresses.
    #[serde(default)]
    pub lan: bool,
}

impl NetworkRequest {
    /// Nothing requested.
    pub fn is_empty(&self) -> bool {
        self.hosts.is_empty()
            && self.origin_settings.is_empty()
            && self.origin_list_settings.is_empty()
            && !self.loopback
            && !self.lan
    }
}

/// Program request.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExecRequest {
    /// Bare program names for capability `exec`.
    #[serde(default)]
    pub programs: Vec<String>,
    /// Environment variable names passed to programs.
    #[serde(default)]
    pub env: Vec<String>,
    /// Programs (from `programs`) that may open network connections when
    /// capability `exec-network` is granted. Empty: every program may.
    /// Other programs run with the network closed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub network_programs: Vec<String>,
}

/// Access mode of a path grant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum PathMode {
    /// `read-path`, `list-path`.
    Read,
    /// `write-path`.
    Write,
    /// All three.
    ReadWrite,
}

impl PathMode {
    /// Whether reads are allowed.
    pub fn can_read(self) -> bool {
        matches!(self, PathMode::Read | PathMode::ReadWrite)
    }
    /// Whether writes are allowed.
    pub fn can_write(self) -> bool {
        matches!(self, PathMode::Write | PathMode::ReadWrite)
    }
    /// Whether `self` allows nothing beyond `wider`.
    pub fn is_within(self, wider: PathMode) -> bool {
        (!self.can_read() || wider.can_read()) && (!self.can_write() || wider.can_write())
    }
}

/// A path prefix request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PathRequest {
    /// Absolute path prefix (`~/` allowed for the home directory).
    pub prefix: String,
    /// Access mode.
    pub mode: PathMode,
}

/// SSH request.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SshRequest {
    /// Host patterns; `*` means any host.
    #[serde(default)]
    pub hosts: Vec<String>,
}

/// An MCP tool declaration.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpTool {
    /// Tool name.
    pub name: String,
    /// Description shown to agents.
    #[serde(default)]
    pub description: String,
    /// JSON schema of the tool input.
    #[serde(default)]
    pub input_schema: Option<Value>,
}

/// A route declaration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RouteDecl {
    /// HTTP method, or `*`.
    pub method: String,
    /// Path below the plugin's route prefix.
    pub path: String,
}

/// Route declarations.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Routes {
    /// Routes served without login (`http.request.before`).
    #[serde(default)]
    pub public: Vec<RouteDecl>,
    /// Routes served to logged-in users (`http.request.authed`).
    #[serde(default)]
    pub authed: Vec<RouteDecl>,
}

/// UI declarations.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Ui {
    /// Sidebar items, pages and panels (shapes owned by the server).
    #[serde(default)]
    pub items: Vec<Value>,
    /// Origins plugin pages may connect to (`connect-src`).
    #[serde(default)]
    pub connect: Vec<String>,
    /// Plugin pages may open popups.
    #[serde(default)]
    pub popups: bool,
}

/// A manifest that failed to parse or validate.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ManifestError {
    /// Not valid manifest JSON.
    #[error("manifest is not valid JSON: {0}")]
    Json(String),
    /// Valid JSON that breaks the rules; one message per problem.
    #[error("manifest is invalid: {}", .0.join("; "))]
    Invalid(Vec<String>),
}

const SETTING_KINDS: &[&str] = &[
    "string",
    "text",
    "number",
    "boolean",
    "url",
    "select",
    "string_list",
    "key_value_list",
];

/// Setting kinds an `origin_list_settings` entry may name.
const LIST_KINDS: &[&str] = &["string_list", "key_value_list"];

fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn valid_version(s: &str) -> bool {
    let core = s.split(['-', '+']).next().unwrap_or("");
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
        && !s.ends_with(['-', '+'])
}

fn valid_program(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && !s.starts_with('.')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+'))
}

fn valid_env_name(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with(|c: char| c.is_ascii_digit())
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Whether a path prefix is acceptable: absolute (`/…`, `C:\…`) or `~/…`,
/// with no `.` or `..` components.
pub fn valid_path_prefix(s: &str) -> bool {
    let absolute = s.starts_with('/')
        || s.starts_with("~/")
        || s == "~"
        || (s.len() >= 3
            && s.as_bytes()[0].is_ascii_alphabetic()
            && &s[1..2] == ":"
            && matches!(&s[2..3], "\\" | "/"));
    absolute && !s.contains('\0') && s.split(['/', '\\']).all(|c| c != "." && c != "..")
}

impl Manifest {
    /// Parse and validate manifest JSON.
    pub fn from_json(bytes: &[u8]) -> Result<Manifest, ManifestError> {
        let m: Manifest =
            serde_json::from_slice(bytes).map_err(|e| ManifestError::Json(e.to_string()))?;
        m.validate()?;
        Ok(m)
    }

    /// Serialize to compact JSON.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("manifest serializes")
    }

    /// Whether a capability is requested.
    pub fn requests(&self, cap: Capability) -> bool {
        self.capabilities.contains(&cap)
    }

    /// The setting with this id.
    pub fn setting(&self, id: &str) -> Option<&SettingDef> {
        self.settings.iter().find(|s| s.id == id)
    }

    /// Whether a setting names one or more origins the network grant may use
    /// (`origin_settings` or `origin_list_settings`).
    pub fn is_origin_setting(&self, id: &str) -> bool {
        self.network.origin_settings.iter().any(|s| s == id)
            || self.network.origin_list_settings.iter().any(|s| s == id)
    }

    /// Whether a capability is marked `hooks_only` (no host function of it
    /// may be imported or called).
    pub fn is_hooks_only(&self, cap: Capability) -> bool {
        self.hooks_only.contains(&cap)
    }

    /// Check every rule; all problems are reported together.
    pub fn validate(&self) -> Result<(), ManifestError> {
        let mut e: Vec<String> = Vec::new();
        let caps = &self.capabilities;

        if !valid_id(&self.id) {
            e.push(format!(
                "id '{}' must be 1-64 lowercase letters, digits or '-'",
                self.id
            ));
        }
        if self.name.trim().is_empty() {
            e.push("name is empty".into());
        }
        if !valid_version(&self.version) {
            e.push(format!(
                "version '{}' is not a semantic version",
                self.version
            ));
        }
        if !(1..=MAX_CONCURRENCY).contains(&self.concurrency) {
            e.push(format!(
                "concurrency {} is outside 1..={MAX_CONCURRENCY}",
                self.concurrency
            ));
        }
        if !(MIN_MEMORY_MIB..=MAX_MEMORY_MIB).contains(&self.memory_mib) {
            e.push(format!(
                "memory_mib {} is outside {MIN_MEMORY_MIB}..={MAX_MEMORY_MIB}",
                self.memory_mib
            ));
        }
        if !(1..=MAX_DEADLINE_SECS).contains(&self.deadline_secs) {
            e.push(format!(
                "deadline_secs {} is outside 1..={MAX_DEADLINE_SECS}",
                self.deadline_secs
            ));
        }

        for cap in caps {
            for alternatives in cap.requires() {
                if !alternatives.iter().any(|a| caps.contains(a)) {
                    let names: Vec<&str> = alternatives.iter().map(|a| a.as_str()).collect();
                    e.push(format!(
                        "capability '{cap}' needs one of: {}",
                        names.join(", ")
                    ));
                }
            }
        }

        // Hooks-only capabilities.
        for cap in &self.hooks_only {
            if !caps.contains(cap) {
                e.push(format!(
                    "hooks_only capability '{cap}' is not in capabilities"
                ));
                continue;
            }
            let needed = self
                .hooks
                .iter()
                .filter_map(|h| hook_capabilities(h))
                .any(|need| need.contains(cap));
            if !needed {
                e.push(format!(
                    "hooks_only capability '{cap}' is not needed by any subscribed hook"
                ));
            }
        }

        // Hooks.
        let mut seen = HashSet::new();
        for hook in &self.hooks {
            if !seen.insert(hook.as_str()) {
                e.push(format!("hook '{hook}' is listed twice"));
            }
            match hook_capabilities(hook) {
                None => e.push(format!("unknown hook '{hook}'")),
                Some(needed) => {
                    for cap in needed {
                        if !caps.contains(cap) {
                            e.push(format!(
                                "hook '{hook}' needs capability '{cap}', which is not requested"
                            ));
                        }
                    }
                }
            }
        }
        let fires = self.hooks.iter().any(|h| h == SCHEDULE_FIRE);
        if fires && self.schedules.is_empty() {
            e.push("hook 'schedule.fire' without schedules".into());
        }
        if !fires && !self.schedules.is_empty() {
            e.push("schedules need hook 'schedule.fire'".into());
        }

        // Schedules.
        let mut names = HashSet::new();
        for s in &self.schedules {
            if s.name.trim().is_empty() {
                e.push("schedule with an empty name".into());
            }
            if !names.insert(s.name.as_str()) {
                e.push(format!("schedule '{}' is listed twice", s.name));
            }
            if s.every_secs < MIN_SCHEDULE_SECS {
                e.push(format!(
                    "schedule '{}' every_secs {} is below {MIN_SCHEDULE_SECS}",
                    s.name, s.every_secs
                ));
            }
        }

        // Settings.
        let mut ids = HashSet::new();
        for s in &self.settings {
            if s.id.trim().is_empty() || s.id.len() > 128 {
                e.push("setting id must be 1-128 characters".into());
            }
            if !ids.insert(s.id.as_str()) {
                e.push(format!("setting '{}' is listed twice", s.id));
            }
            if !SETTING_KINDS.contains(&s.kind.as_str()) {
                e.push(format!("setting '{}' has unknown type '{}'", s.id, s.kind));
            }
            if s.kind == "select" && s.options.is_empty() {
                e.push(format!("select setting '{}' has no options", s.id));
            }
            if s.secret && s.plugin_writable {
                e.push(format!(
                    "secret setting '{}' cannot be plugin_writable",
                    s.id
                ));
            }
            if s.hidden && !s.plugin_writable {
                e.push(format!(
                    "setting '{}' is hidden but not plugin_writable",
                    s.id
                ));
            }
            if self.is_origin_setting(&s.id) && s.plugin_writable {
                e.push(format!(
                    "setting '{}' names a network origin and cannot be plugin_writable",
                    s.id
                ));
            }
        }
        if !self.settings.is_empty() && !caps.contains(&Capability::Settings) {
            e.push("settings are declared but capability 'settings' is not requested".into());
        }

        // Secrets.
        if !self.secrets.is_empty() && !caps.contains(&Capability::Secrets) {
            e.push("secrets are listed but capability 'secrets' is not requested".into());
        }
        if caps.contains(&Capability::Secrets) && self.secrets.is_empty() {
            e.push("capability 'secrets' requested but no secret is listed".into());
        }
        for id in &self.secrets {
            match self.setting(id) {
                Some(s) if s.secret => {}
                _ => e.push(format!("secret '{id}' is not a declared secret setting")),
            }
        }

        // Network.
        let http = caps.contains(&Capability::Http);
        if http && self.network.is_empty() {
            e.push(
                "capability 'http' requested without hosts, origin settings, loopback or lan"
                    .into(),
            );
        }
        if !http && !self.network.is_empty() {
            e.push("network access is declared but capability 'http' is not requested".into());
        }
        for h in &self.network.hosts {
            if HostPattern::parse(h).is_err() {
                e.push(format!("network host '{h}' is not a valid host pattern"));
            }
        }
        for id in &self.network.origin_settings {
            match self.setting(id) {
                Some(s) if !s.secret => {}
                Some(_) => e.push(format!("origin setting '{id}' cannot be secret")),
                None => e.push(format!("origin setting '{id}' is not a declared setting")),
            }
        }
        for id in &self.network.origin_list_settings {
            if self.network.origin_settings.contains(id) {
                e.push(format!(
                    "setting '{id}' is listed in both origin_settings and origin_list_settings"
                ));
            }
            match self.setting(id) {
                Some(s) if s.secret => {
                    e.push(format!("origin list setting '{id}' cannot be secret"))
                }
                Some(s) if !LIST_KINDS.contains(&s.kind.as_str()) => e.push(format!(
                    "origin list setting '{id}' must be of type string_list or key_value_list, not '{}'",
                    s.kind
                )),
                Some(_) => {}
                None => e.push(format!(
                    "origin list setting '{id}' is not a declared setting"
                )),
            }
        }

        // Exec.
        let exec = caps.contains(&Capability::Exec);
        if exec && self.exec.programs.is_empty() {
            e.push("capability 'exec' requested without programs".into());
        }
        if !exec && !self.exec.programs.is_empty() {
            e.push("programs are listed but capability 'exec' is not requested".into());
        }
        for p in &self.exec.programs {
            if !valid_program(p) {
                e.push(format!("program '{p}' must be a bare program name"));
            }
        }
        if !self.exec.env.is_empty()
            && !caps.contains(&Capability::Exec)
            && !caps.contains(&Capability::ExecAny)
        {
            e.push("exec.env is listed but no exec capability is requested".into());
        }
        let mut net_seen = HashSet::new();
        if !self.exec.network_programs.is_empty() && !caps.contains(&Capability::ExecNetwork) {
            e.push(
                "exec.network_programs is listed but capability 'exec-network' is not requested"
                    .into(),
            );
        }
        for p in &self.exec.network_programs {
            if !net_seen.insert(p.as_str()) {
                e.push(format!("network program '{p}' is listed twice"));
            }
            if !self.exec.programs.contains(p) {
                e.push(format!("network program '{p}' is not in exec.programs"));
            }
        }
        for v in &self.exec.env {
            if !valid_env_name(v) {
                e.push(format!("environment variable name '{v}' is invalid"));
            }
        }

        // Paths.
        let paths = caps.contains(&Capability::Paths);
        if paths && self.paths.is_empty() {
            e.push("capability 'paths' requested without path prefixes".into());
        }
        if !paths && !self.paths.is_empty() {
            e.push("path prefixes are listed but capability 'paths' is not requested".into());
        }
        for p in &self.paths {
            if !valid_path_prefix(&p.prefix) {
                e.push(format!(
                    "path prefix '{}' must be absolute without '.' or '..'",
                    p.prefix
                ));
            }
        }

        // SSH.
        let ssh = caps.contains(&Capability::Ssh);
        if ssh && self.ssh.hosts.is_empty() {
            e.push("capability 'ssh' requested without host patterns".into());
        }
        if !ssh && !self.ssh.hosts.is_empty() {
            e.push("ssh hosts are listed but capability 'ssh' is not requested".into());
        }
        for h in &self.ssh.hosts {
            if HostPattern::parse(h).is_err() {
                e.push(format!("ssh host '{h}' is not a valid host pattern"));
            }
        }

        // Tools and routes.
        let mut tools = HashSet::new();
        for t in &self.mcp_tools {
            if t.name.trim().is_empty() {
                e.push("MCP tool with an empty name".into());
            } else if !is_mcp_tool_name(&t.name) {
                // Peckboard drops any other name from its MCP catalog.
                e.push(format!(
                    "MCP tool name '{}' must be 1-64 characters of a-z, 0-9 and '_'",
                    t.name
                ));
            }
            if !tools.insert(t.name.as_str()) {
                e.push(format!("MCP tool '{}' is listed twice", t.name));
            }
        }
        if !self.mcp_tools.is_empty() && !self.hooks.iter().any(|h| h == "mcp.tool.invoke") {
            e.push("MCP tools need hook 'mcp.tool.invoke'".into());
        }
        if !self.routes.public.is_empty() && !self.hooks.iter().any(|h| h == "http.request.before")
        {
            e.push("public routes need hook 'http.request.before'".into());
        }
        if !self.routes.authed.is_empty() && !self.hooks.iter().any(|h| h == "http.request.authed")
        {
            e.push("authed routes need hook 'http.request.authed'".into());
        }
        if !self.routes.authed.is_empty() && !self.requests(Capability::UserAuthority) {
            // Peckboard serves authed routes only to a plugin granted
            // `user-authority` (they run with the calling user's scope).
            e.push("authed routes need capability 'user-authority'".into());
        }
        for r in self.routes.public.iter().chain(&self.routes.authed) {
            if !r.path.starts_with('/') {
                e.push(format!("route path '{}' must start with '/'", r.path));
            }
        }

        // UI.
        for o in &self.ui.connect {
            if Origin::parse(o, false).is_err() {
                e.push(format!("ui.connect entry '{o}' is not an http(s) origin"));
            }
        }

        if e.is_empty() {
            Ok(())
        } else {
            Err(ManifestError::Invalid(e))
        }
    }
}
/// Whether `name` is a name Peckboard lists as an MCP tool: 1-64
/// characters of `a-z`, `0-9` and `_`.
pub fn is_mcp_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// The JSON schema of the manifest.
pub fn json_schema() -> Value {
    serde_json::to_value(schemars::schema_for!(Manifest)).expect("schema serializes")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn base() -> Value {
        json!({ "id": "demo", "name": "Demo", "version": "1.0.0" })
    }

    fn with(extra: Value) -> Result<Manifest, ManifestError> {
        let mut v = base();
        for (k, val) in extra.as_object().unwrap() {
            v[k] = val.clone();
        }
        Manifest::from_json(v.to_string().as_bytes())
    }

    fn errors(extra: Value) -> String {
        match with(extra) {
            Err(e) => e.to_string(),
            Ok(_) => String::new(),
        }
    }
    #[test]
    fn tool_names_and_authed_routes_follow_the_server_rules() {
        let tools = |name: &str| {
            errors(json!({ "hooks": ["mcp.tool.invoke"], "mcp_tools": [{ "name": name }] }))
        };
        assert_eq!(tools("good_tool_2"), "");
        for bad in ["Bad", "has-dash", "dot.name", &"x".repeat(65)] {
            assert!(tools(bad).contains("must be 1-64 characters"), "{bad}");
        }
        let authed = |caps: Value| {
            errors(json!({
                "capabilities": caps,
                "hooks": ["http.request.authed"],
                "routes": { "authed": [{ "method": "GET", "path": "/x" }] }
            }))
        };
        assert!(authed(json!([])).contains("authed routes need capability 'user-authority'"));
        assert_eq!(authed(json!(["user-authority"])), "");
    }

    #[test]
    fn defaults() {
        let m = with(json!({})).unwrap();
        assert_eq!(m.concurrency, 1);
        assert_eq!(m.memory_mib, 128);
        assert_eq!(m.deadline_secs, 15);
    }

    #[test]
    fn hook_without_capability_is_refused() {
        let e = errors(json!({ "hooks": ["card.step.after"] }));
        assert!(e.contains("needs capability 'cards'"), "{e}");
        assert!(with(json!({ "hooks": ["card.step.after"], "capabilities": ["cards"] })).is_ok());
        assert!(errors(json!({ "hooks": ["card.create.before"] })).contains("unknown hook"));
    }

    #[test]
    fn concurrency_and_limits() {
        assert!(errors(json!({ "concurrency": 0 })).contains("concurrency"));
        assert!(errors(json!({ "concurrency": 17 })).contains("concurrency"));
        assert!(with(json!({ "concurrency": 16 })).is_ok());
        assert!(errors(json!({ "memory_mib": 513 })).contains("memory_mib"));
        assert!(errors(json!({ "deadline_secs": 611 })).contains("deadline_secs"));
        assert!(with(json!({ "deadline_secs": 610 })).is_ok());
    }

    #[test]
    fn schedules() {
        let ok =
            json!({ "hooks": ["schedule.fire"], "schedules": [{ "name": "a", "every_secs": 5 }] });
        assert!(with(ok).is_ok());
        let fast =
            json!({ "hooks": ["schedule.fire"], "schedules": [{ "name": "a", "every_secs": 4 }] });
        assert!(errors(fast).contains("below 5"));
        assert!(
            errors(json!({ "schedules": [{ "name": "a", "every_secs": 9 }] }))
                .contains("schedule.fire")
        );
    }

    #[test]
    fn settings_rules() {
        let secret_writable = json!({
            "capabilities": ["settings"],
            "settings": [{ "id": "k", "secret": true, "plugin_writable": true }]
        });
        assert!(errors(secret_writable).contains("cannot be plugin_writable"));
        let origin_writable = json!({
            "capabilities": ["settings", "http"],
            "settings": [{ "id": "base_url", "type": "url", "plugin_writable": true }],
            "network": { "origin_settings": ["base_url"] }
        });
        assert!(errors(origin_writable).contains("names a network origin"));
        let hidden = json!({
            "capabilities": ["settings"],
            "settings": [{ "id": "state", "hidden": true }]
        });
        assert!(errors(hidden).contains("hidden but not plugin_writable"));
        let secrets = json!({
            "capabilities": ["settings", "secrets"],
            "settings": [{ "id": "token", "secret": true }, { "id": "plain" }],
            "secrets": ["token", "plain"]
        });
        assert!(errors(secrets).contains("secret 'plain'"));
        let kinds = json!({
            "capabilities": ["settings"],
            "settings": [
                { "id": "events", "type": "string_list", "default": [] },
                { "id": "topic", "placeholder": "alerts" }
            ]
        });
        assert!(with(kinds).is_ok());
        let unknown = json!({
            "capabilities": ["settings"],
            "settings": [{ "id": "events", "type": "list" }]
        });
        assert!(errors(unknown).contains("unknown type 'list'"));
    }

    #[test]
    fn capability_declarations() {
        assert!(errors(json!({ "capabilities": ["http"] })).contains("without hosts"));
        assert!(errors(json!({ "network": { "hosts": ["x.com"] } })).contains("'http' is not"));
        assert!(errors(json!({ "capabilities": ["exec"] })).contains("without programs"));
        assert!(
            errors(json!({ "capabilities": ["exec"], "exec": { "programs": ["/bin/sh"] } }))
                .contains("bare program")
        );
        assert!(errors(json!({ "capabilities": ["ssh-keys"] })).contains("needs one of: ssh"));
        assert!(
            errors(
                json!({ "capabilities": ["paths"], "paths": [{ "prefix": "rel", "mode": "read" }] })
            )
            .contains("must be absolute")
        );
        assert!(
            errors(json!({ "capabilities": ["paths"], "paths": [{ "prefix": "/a/../b", "mode": "read" }] }))
                .contains("must be absolute")
        );
        assert!(errors(json!({ "unknown_field": 1 })).contains("not valid JSON"));
        assert!(errors(json!({ "capabilities": ["nope"] })).contains("not valid JSON"));
        assert!(
            errors(json!({ "ui": { "connect": ["https://x.com/path"] } })).contains("ui.connect")
        );
    }

    #[test]
    fn origin_list_settings() {
        let ok = json!({
            "capabilities": ["settings", "http"],
            "settings": [
                { "id": "printers", "type": "string_list" },
                { "id": "named", "type": "key_value_list" }
            ],
            "network": { "origin_list_settings": ["printers", "named"], "lan": true }
        });
        let m = with(ok).unwrap();
        assert!(m.is_origin_setting("printers"));
        assert!(m.is_origin_setting("named"));
        // `origin_list_settings` alone satisfies `http`.
        let alone = json!({
            "capabilities": ["settings", "http"],
            "settings": [{ "id": "printers", "type": "string_list" }],
            "network": { "origin_list_settings": ["printers"] }
        });
        assert!(with(alone).is_ok());
        let wrong_kind = json!({
            "capabilities": ["settings", "http"],
            "settings": [{ "id": "printers", "type": "url" }],
            "network": { "origin_list_settings": ["printers"] }
        });
        assert!(errors(wrong_kind).contains("must be of type string_list or key_value_list"));
        let writable = json!({
            "capabilities": ["settings", "http"],
            "settings": [{ "id": "printers", "type": "string_list", "plugin_writable": true }],
            "network": { "origin_list_settings": ["printers"] }
        });
        assert!(errors(writable).contains("names a network origin"));
        let secret = json!({
            "capabilities": ["settings", "http"],
            "settings": [{ "id": "printers", "type": "string_list", "secret": true }],
            "network": { "origin_list_settings": ["printers"] }
        });
        assert!(errors(secret).contains("cannot be secret"));
        let undeclared = json!({
            "capabilities": ["http"],
            "network": { "origin_list_settings": ["printers"] }
        });
        assert!(errors(undeclared).contains("is not a declared setting"));
        let both = json!({
            "capabilities": ["settings", "http"],
            "settings": [{ "id": "printers", "type": "string_list" }],
            "network": { "origin_settings": ["printers"], "origin_list_settings": ["printers"] }
        });
        assert!(errors(both).contains("listed in both"));
    }

    #[test]
    fn hooks_only_needs_a_requested_capability_and_a_hook() {
        let ok = json!({
            "capabilities": ["cards"],
            "hooks_only": ["cards"],
            "hooks": ["card.step.after"]
        });
        let m = with(ok).unwrap();
        assert!(m.is_hooks_only(Capability::Cards));
        assert!(!m.is_hooks_only(Capability::Store));
        assert!(
            errors(json!({ "hooks_only": ["cards"], "hooks": [] }))
                .contains("is not in capabilities")
        );
        assert!(
            errors(json!({ "capabilities": ["store"], "hooks_only": ["store"] }))
                .contains("not needed by any subscribed hook")
        );
        // Left out of the packed JSON when empty, so older readers see the
        // same manifest.
        assert!(!with(json!({})).unwrap().to_json().contains("hooks_only"));
    }

    #[test]
    fn exec_real_home_refines_exec() {
        assert!(
            errors(json!({ "capabilities": ["exec-real-home"] }))
                .contains("needs one of: exec, exec.any")
        );
        assert!(with(json!({ "capabilities": ["exec.any", "exec-real-home"] })).is_ok());
    }
    #[test]
    fn exec_folders_refines_exec() {
        assert!(
            errors(json!({ "capabilities": ["exec-folders"] }))
                .contains("needs one of: exec, exec.any")
        );
        assert!(
            with(json!({
                "capabilities": ["exec", "exec-folders"],
                "exec": { "programs": ["git"] }
            }))
            .is_ok()
        );
    }

    #[test]
    fn network_programs_are_requested_programs_with_exec_network() {
        let ok = with(json!({
            "capabilities": ["exec", "exec-network"],
            "exec": { "programs": ["curl", "orca"], "network_programs": ["curl"] }
        }))
        .unwrap();
        assert_eq!(ok.exec.network_programs, vec!["curl"]);
        assert!(ok.to_json().contains("network_programs"));

        let e = errors(json!({
            "capabilities": ["exec"],
            "exec": { "programs": ["curl"], "network_programs": ["curl", "wget", "curl"] }
        }));
        assert!(
            e.contains("capability 'exec-network' is not requested"),
            "{e}"
        );
        assert!(
            e.contains("network program 'wget' is not in exec.programs"),
            "{e}"
        );
        assert!(e.contains("network program 'curl' is listed twice"), "{e}");

        // Empty list: omitted from the packed JSON (every program, as before).
        let m = with(json!({
            "capabilities": ["exec", "exec-network"],
            "exec": { "programs": ["curl"] }
        }))
        .unwrap();
        assert!(!m.to_json().contains("network_programs"));
    }

    /// `manifest.schema.json` matches the types (compared as JSON values, so
    /// prettier's layout of the file does not matter).
    #[test]
    fn committed_schema_is_current() {
        let generated = json_schema();
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/manifest.schema.json");
        if std::env::var_os("PECK_UPDATE_SCHEMA").is_some() {
            let text = serde_json::to_string_pretty(&generated).unwrap() + "\n";
            std::fs::write(path, text).unwrap();
        }
        let committed: Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap_or_default())
                .unwrap_or(Value::Null);
        assert_eq!(
            committed, generated,
            "manifest.schema.json is stale; rerun with PECK_UPDATE_SCHEMA=1, then prettier"
        );
    }
}
